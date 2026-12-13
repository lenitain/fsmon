use std::fs;
use std::path::{Path, PathBuf};

use crate::debug_log;
use fanotify_fid::consts::{FAN_MOVED_FROM, FAN_MOVED_TO, FAN_Q_OVERFLOW, FAN_RENAME};
use jiff::Timestamp;

use crate::common::fid_parser::{DecodedEvent, mask_to_event_types};
#[cfg(test)]
use crate::common::filters;
use crate::common::filters::PathOptions;
use crate::common::monitored::PathEntry;
use crate::common::utils::{format_size, get_proc_info};
use crate::common::{EventType, FileEvent};

use super::Monitor;

/// Pending event ready for broadcast, held back to allow late proc event drain.
pub(crate) struct PendingEvent {
    pub event: FileEvent,
    pub pid: u32,
    /// Whether to build and rebuild this record's ancestry chain.
    pub chain_enabled: bool,
    /// The process generation the batch-time chain was built from. A `None`
    /// key means the process was not in the tracker yet; a rebuild after the
    /// second drain may then pick up a late fork. A key that no longer matches
    /// `current(tgid)` means the process exited or the pid was reused, so the
    /// batch-time chain must be kept.
    pub chain_key: Option<proc_tree::ProcessKey>,
    /// `CLOCK_MONOTONIC` when the reader took the event off the queue.
    /// Zero for synthetic events in tests.
    pub read_at_ns: u64,
}

/// Split each `FAN_RENAME` into the two moves it describes.
///
/// The kernel reports a rename as one event whose payload lives in two info
/// records: the old parent directory handle + old name, and the new parent
/// handle + new name.  Downstream code is single-path by construction, so the
/// fused event is turned into a `MOVED_FROM` for the old location and a
/// `MOVED_TO` for the new one — exactly as if the kernel had sent the two halves.
///
/// Both paths were resolved by the **reader**, while it still had the handles and
/// the cache in hand; nothing here touches a handle.  A side whose parent
/// directory the cache did not know arrives as `None` and is skipped, and an
/// event with neither side is reported as unresolved so the caller can tell "no
/// rename" apart from "rename we could not place".
///
/// `FAN_RENAME` is **removed** from each half's mask: the flag describes the fused
/// event, and leaving it on would make every derived half also report itself as
/// `RENAME` — an event type fsmon has no output for, whose path means "the old
/// location" on one half and "the new one" on the other.
fn expand_renames(events: DecodedEventBatch) -> (Vec<DecodedEvent>, usize) {
    let mut out: Vec<DecodedEvent> = Vec::with_capacity(events.len());
    let mut unresolved = 0usize;

    for ev in events {
        let Some((source, target)) = ev.rename else {
            out.push(ev);
            continue;
        };

        let mut sides = 0usize;
        for (path, bit) in [(source, FAN_MOVED_FROM), (target, FAN_MOVED_TO)] {
            let Some(path) = path else { continue };
            out.push(DecodedEvent {
                mask: (ev.mask & !FAN_RENAME) | bit,
                pid: ev.pid,
                path,
                // A half is not a rename: the pair has been spent.
                rename: None,
                fs_error: None,
                unparsed: 0,
                read_at_ns: ev.read_at_ns,
            });
            sides += 1;
        }

        // Nothing placeable: no half was resolved, so there is no path to match
        // and no event to report.  The count is the only trace, and it is what
        // tells "no rename" apart from "rename we could not place".
        if sides == 0 {
            unresolved += 1;
            continue;
        }
    }

    (out, unresolved)
}

/// The batch the reader hands over.
pub(crate) type DecodedEventBatch = Vec<DecodedEvent>;

impl Monitor {
    /// Process a batch of fanotify events: match paths, filter, build FileEvents.
    /// Events are NOT sent to broadcast here — they are returned as PendingEvents
    /// so the caller can drain proc events and resolve "unknown" fields before
    /// publishing. Metrics are still incremented immediately.
    pub(crate) fn process_event_batch(&mut self, events: DecodedEventBatch) -> Vec<PendingEvent> {
        let mut pending: Vec<PendingEvent> = Vec::new();

        // A `FAN_RENAME` carries both locations in one event.  Split it before
        // the per-event logic below, which is single-path by construction: the
        // old side becomes MOVED_FROM and the new side MOVED_TO, exactly as if
        // the kernel had sent the two halves.  That keeps every downstream rule
        // — new-subdirectory marking, canonical-root cleanup, path matching —
        // working unchanged.
        let (expanded, unresolved) = expand_renames(events);
        if unresolved > 0 {
            debug_log!(
                self.debug,
                "{} rename(s) dropped: neither parent directory handle was in the cache",
                unresolved
            );
            self.metrics.inc_events_unresolved_rename(unresolved as u64);
        }

        for raw in &expanded {
            // The reader resolved it; a decoded event always has one.
            let event_path: &Path = &raw.path;

            if raw.mask & FAN_Q_OVERFLOW != 0 {
                eprintln!("[WARNING] fanotify queue overflow - some events may have been lost");
                continue;
            }

            // The library preserves info records it has no typed field for
            // (RANGE, MNT, future kernel additions) instead of dropping them.
            // fsmon reads none of those, so the reader counts them and they are
            // reported here — otherwise the preservation stays invisible.
            if raw.unparsed > 0 {
                debug_log!(
                    self.debug,
                    "event on {} carries {} unparsed info record(s)",
                    event_path.display(),
                    raw.unparsed
                );
                self.metrics.inc_unparsed_info_records(raw.unparsed as u64);
            }

            let event_types = mask_to_event_types(raw.mask);

            // Detect a canonical root that is gone (deleted, or renamed away) —
            // it needs cleanup after recording.
            //
            // This cannot go through `matching_path`: that maps an event path to
            // the *watched* path enclosing it, and a root renamed out of the
            // watched tree has no watched path that is its prefix.  So it must
            // be decided from the event's own path, which is exactly the path
            // the cleanup removes.
            let is_delete_self = event_types.contains(&EventType::DeleteSelf)
                || event_types.contains(&EventType::MovedFrom)
                || event_types.contains(&EventType::Delete);
            // The *canonical* path, not the event's path: the entry to remove
            // from `monitored_entries` is the root as configured, while the
            // event may name the root at a new location.
            let gone_root: Option<PathBuf> = if is_delete_self {
                self.canonical_paths
                    .iter()
                    .find(|cp| Self::is_canonical_root_path(cp, event_path))
                    .cloned()
            } else {
                None
            };

            let event_pid = raw.pid.unsigned_abs();

            // Exclude fsmon daemon's own events to prevent self-triggering.
            // This is the safety net that also covers the runtime files (the
            // lock file, daemon.sock): their creation/removal produce
            // FAN_CREATE/FAN_DELETE,
            // but those events carry daemon_pid and are skipped here.  See
            // also the comment in add.rs explaining why sockets don't need
            // a dedicated path guard.
            if event_pid == self.daemon_pid {
                debug_log!(self.debug, "skip daemon self-event (pid={})", event_pid);
                continue;
            }

            // Also filter events from fsmon's log directory to prevent
            // feedback loops when cmd=global is used.
            if event_path.starts_with("/var/log/fsmon") {
                debug_log!(self.debug, "skip fsmon log event: {}", event_path.display());
                continue;
            }

            // Match event against ALL cmd groups for this path.
            // Computed BEFORE canonical-root cleanup — DELETE_SELF must be
            // recorded before the path is removed from monitored_entries.
            let matching_entries = self.matching_opts_for_event(event_path);

            // Immediately add fanotify marks for newly created subdirectories
            // under recursively-monitored paths.  Waiting for inotify would
            // create a race window where events inside the new subdirectory
            // arrive before the mark is placed.
            let is_new_dir = event_types.contains(&EventType::Create)
                || event_types.contains(&EventType::MovedTo);
            if is_new_dir && event_path.is_dir() {
                for (monitored, opts) in &matching_entries {
                    if opts.recursive && event_path != *monitored {
                        self.on_new_subdirectory(event_path);
                        break;
                    }
                }
            }
            if matching_entries.is_empty() {
                debug_log!(
                    self.debug,
                    "event on {} (pid={}): no matching entries",
                    event_path.display(),
                    event_pid
                );
            }
            for (monitored_path, opts) in &matching_entries {
                // Check process tree filter
                if !self.matches_process_tree(opts.cmd.as_deref(), event_pid, raw.read_at_ns) {
                    continue;
                }

                let cmd_name = opts
                    .cmd
                    .as_deref()
                    .unwrap_or(crate::common::monitored::CMD_GLOBAL)
                    .to_string();
                let chain_enabled = opts.cmd.is_some() || self.chain_global;
                // One kernel event can map to several output types. Build the
                // chain once and clone it into each record. The key pins the
                // chain to one process generation, so a pid reused before the
                // second drain cannot change the attribution.
                let (batch_chain, chain_key) = if chain_enabled {
                    match self.proc.tracker.as_ref() {
                        Some(tracker) => {
                            let view = tracker.view();
                            let key = match crate::common::utils::generation_for_event(
                                &view,
                                event_pid,
                                raw.read_at_ns,
                            ) {
                                crate::common::utils::EventGeneration::Known(key) => Some(key),
                                _ => None,
                            };
                            let chain = crate::common::utils::build_chain(
                                tracker,
                                &self.proc.attribution,
                                event_pid,
                                raw.read_at_ns,
                            );
                            (chain, key)
                        }
                        None => (Vec::new(), None),
                    }
                } else {
                    (Vec::new(), None)
                };

                for event_type in &event_types {
                    let mut event = self.build_file_event_for_opts(raw, *event_type, &cmd_name);
                    event.chain = batch_chain.clone();

                    if !self.is_path_in_scope_for_entry(&event.path, monitored_path, opts) {
                        debug_log!(self.debug, "  -> out of scope for this entry");
                        continue;
                    }

                    if self.should_output_for_opts(&event, opts) {
                        debug_log!(self.debug, "  -> group {}", cmd_name);

                        pending.push(PendingEvent {
                            event,
                            pid: event_pid,
                            chain_enabled,
                            chain_key,
                            read_at_ns: raw.read_at_ns,
                        });
                    }
                }
            }

            // After recording: remove the gone canonical root from active
            // monitoring and move it to pending_paths so it can be re-monitored
            // if it is recreated.
            //
            // The event's own path is the one to remove — for `DELETE_SELF` it is
            // the root itself, and for a root renamed away it is the root's name
            // at its new location.  `matched_path` cannot be used here: it is the
            // *watched* path enclosing the event, which for a root moved out of
            // the tree does not exist at all, and removing it would delete the
            // wrong entry.
            if let Some(ref root) = gone_root {
                self.handle_canonical_root_deleted(root);
            }
        }

        pending
    }

    /// Does `event_path` denote the canonical root `canonical`?
    ///
    /// Two shapes have to be recognised, and they are the only two that mean
    /// "the root object itself is gone":
    ///
    /// * the event path **is** the root — `DELETE_SELF` on the watched directory;
    /// * the event path is the root's name reached from **elsewhere** — a rename
    ///   whose source is the root but whose parent is some other directory.  That
    ///   parent need not be watched at all, which is why this cannot be answered
    ///   from the watched paths.
    ///
    /// Matching is on the final component, because that is what survives a move.
    /// A same-named path elsewhere (e.g. `/other/watched` for a root `/watched`)
    /// therefore counts as a match; for a destructive event whose target is
    /// already gone that is a safe over-approximation, and the alternative —
    /// never cleaning up a moved-away root — is strictly worse.
    pub(crate) fn is_canonical_root_path(canonical: &Path, event_path: &Path) -> bool {
        canonical == event_path
            || (canonical.file_name().is_some() && canonical.file_name() == event_path.file_name())
    }

    /// Check if an event's PID matches the process tree filter for a cmd group.
    /// Returns true if no filter is set or if the PID is a descendant of the target cmd.
    fn matches_process_tree(&self, cmd: Option<&str>, event_pid: u32, read_at_ns: u64) -> bool {
        match cmd {
            Some(cmd_name) => {
                let matched = self.proc.tracker.as_ref().is_some_and(|t| {
                    let view = t.view();
                    let child = match crate::common::utils::generation_for_event(
                        &view, event_pid, read_at_ns,
                    ) {
                        crate::common::utils::EventGeneration::Known(key) => key,
                        _ => return false,
                    };
                    // comm match + descendant check (RUN-23): comm comes from
                    // cn_proc Comm events / bootstrap enrichment; processes
                    // without comm data simply never match.
                    view.live_keys().any(|k| {
                        view.metadata(k).and_then(|m| m.comm.as_deref()) == Some(cmd_name)
                            && view.descendant_of(child, k)
                    })
                });
                debug_log!(
                    self.debug,
                    "  check cmd=\"{}\" pid={}: {}",
                    cmd_name,
                    event_pid,
                    if matched { "MATCH" } else { "SKIP" }
                );
                matched
            }
            None => {
                debug_log!(self.debug, "  check cmd=global pid={}: MATCH", event_pid);
                true
            }
        }
    }

    /// Handle deletion of a monitored canonical root directory.
    /// Moves the path to pending_paths for re-monitoring on recreation,
    /// sets up inotify watches and temporary parent marks.
    fn handle_canonical_root_deleted(&mut self, path: &Path) {
        debug_log!(
            self.debug,
            "monitored directory deleted: {}",
            path.display()
        );
        // Preserve ALL cmd groups before removing
        let all_opts: Vec<PathOptions> = self.opts_for_path(path).into_iter().cloned().collect();
        if let Err(e) = self.remove_path(path, None) {
            eprintln!(
                "[WARNING] Failed to remove deleted path '{}': {e}",
                path.display()
            );
        }
        let path_buf = path.to_path_buf();
        for opts in all_opts {
            self.inotify_state.pending_paths.push((
                path_buf.clone(),
                PathEntry {
                    path: path_buf.clone(),
                    recursive: Some(opts.recursive),
                    types: opts
                        .event_types
                        .as_ref()
                        .map(|v| v.iter().map(|t| t.to_string()).collect()),
                    size: opts
                        .size_filter
                        .map(|f| format!("{}{}", f.op(), format_size(f.bytes()))),
                    cmd: opts.cmd,
                    max_depth: opts.max_depth,
                    symlink_target: None,
                },
            ));
        }
        self.setup_inotify_watches();
        if self.add_temp_parent_mark(path) {
            debug_log!(self.debug, "temp parent mark active for {}", path.display());
        }
        // Path may have been recreated before the inotify watch was established.
        self.check_pending();
    }

    /// Resolve "unknown" fields in pending events after proc events have been drained.
    /// Called by the event loop after the second drain.
    ///
    /// The chain was captured during batch processing. Here it is rebuilt while
    /// the process is still the current generation, so a fork/exec that was
    /// already queued is included; a process that exited between the drains
    /// keeps the batch-time chain.
    pub(crate) fn patch_pending_events(&self, pending: &mut [PendingEvent]) {
        for pe in pending {
            let Some(tracker) = self.proc.tracker.as_ref() else {
                continue;
            };
            let view = tracker.view();

            // Rebuild only while the process is still the same generation and
            // that generation existed when the event was read.
            // - key matches: the second drain may have added a late fork.
            // - key is None and current exists: the fork arrived late, unless
            //   the current generation was born after the read (a reused pid).
            // - current is None or a different key: the process exited or the
            //   pid was reused; keep the batch-time chain.
            if pe.chain_enabled
                && let Some(current) = view.current(proc_tree::Tgid(pe.pid))
                && (pe.read_at_ns == 0
                    || view
                        .get(current)
                        .is_some_and(|node| node.born_ts() <= pe.read_at_ns))
                && (pe.chain_key.is_none() || pe.chain_key == Some(current))
            {
                pe.event.chain = crate::common::utils::build_chain(
                    tracker,
                    &self.proc.attribution,
                    pe.pid,
                    pe.read_at_ns,
                );
            }

            let ev = &mut pe.event;
            if ev.comm.is_empty()
                || ev.cmd.is_empty()
                || ev.user.is_empty()
                || ev.ppid == 0
                || ev.tgid == 0
            {
                // Generation-safe topology from the event-driven tracker.
                // A generation that retired between the batch and this drain
                // still has an attribution snapshot; use it instead of
                // leaving fields empty just because `current` is gone.
                let key = match crate::common::utils::generation_for_event(
                    &view,
                    pe.pid,
                    pe.read_at_ns,
                ) {
                    crate::common::utils::EventGeneration::Known(key) => Some(key),
                    _ => None,
                };
                if let Some(key) = key {
                    if let Some(stored) = self.proc.attribution.get(key) {
                        if ev.comm.is_empty() {
                            ev.comm = stored.comm.clone();
                        }
                        if ev.cmd.is_empty() {
                            ev.cmd = stored.cmd.clone();
                        }
                        if ev.user.is_empty() {
                            ev.user = stored.user.clone();
                        }
                    }
                    if ev.comm.is_empty()
                        && let Some(comm) = view.metadata(key).and_then(|m| m.comm.clone())
                    {
                        ev.comm = comm;
                    }
                    if ev.cmd.is_empty() {
                        ev.cmd = proc_tree::read_cmdline(std::path::Path::new("/proc"), pe.pid)
                            .unwrap_or_default();
                    }
                    if ev.ppid == 0 {
                        ev.ppid = view
                            .get(key)
                            .and_then(|n| n.current_parent())
                            .map(|p| p.tgid.0)
                            .unwrap_or(0);
                    }
                    if ev.tgid == 0 {
                        ev.tgid = key.tgid.0;
                    }
                }
            }
        }
    }

    /// Build the record for one routing group. The chain is attached by
    /// `process_event_batch` and rebuilt after the second proc drain.
    pub(crate) fn build_file_event_for_opts(
        &mut self,
        raw: &DecodedEvent,
        event_type: EventType,
        group: &str,
    ) -> FileEvent {
        let pid = raw.pid.unsigned_abs();
        let event_path: &Path = &raw.path;
        let info = get_proc_info(
            self.proc.tracker.as_ref(),
            &self.proc.attribution,
            pid,
            event_path,
            raw.read_at_ns,
        );
        if let Some(tracker) = self.proc.tracker.as_ref()
            && let Some(key) = tracker.view().current(proc_tree::Tgid(pid))
        {
            self.proc
                .attribution
                .observe_proc(key, &info.comm, &info.cmd, &info.user);
        }

        let file_size = match event_type {
            EventType::Create | EventType::Modify | EventType::CloseWrite => {
                let size = fs::metadata(event_path).map(|m| m.len()).unwrap_or(0);
                self.file_size_cache.put(event_path.to_path_buf(), size);
                size
            }
            EventType::Delete | EventType::DeleteSelf | EventType::MovedFrom => {
                self.file_size_cache.pop(event_path).unwrap_or(0)
            }
            _ => self.file_size_cache.get(event_path).map_or(0, |&s| s),
        };

        // FS_ERROR carries the filesystem's own error code; without it the
        // record only says "some error happened".  Absent for other types.
        let error = if event_type == EventType::FsError {
            raw.fs_error
        } else {
            None
        };

        let time = Timestamp::now();
        FileEvent {
            time,
            time_unix_us: time.as_microsecond(),
            event_type,
            path: event_path.to_path_buf(),
            pid,
            comm: info.comm,
            cmd: info.cmd,
            group: group.to_string(),
            user: info.user,
            file_size,
            ppid: info.ppid,
            tgid: info.tgid,
            chain: Vec::new(),
            fs_error: error,
        }
    }

    /// Find the PathOptions matching a given event path.
    #[cfg(test)]
    pub(crate) fn get_matching_path_options(&self, path: &Path) -> Option<&PathOptions> {
        filters::get_matching_path_options(
            &self.paths,
            &self.monitored_entries,
            &self.canonical_paths,
            path,
        )
    }

    /// Return all PathOptions matching an event path (owned, no borrow conflict).
    /// Uses `monitored_entries` directly (not `path_options`), so (path, cmd) pairs
    /// are preserved even when the same path exists under multiple cmd groups.
    ///
    /// Also checks `pending_paths` so that events captured by temporary parent
    /// marks during the delete-recreate window are matched.
    pub(crate) fn matching_opts_for_event(&self, event_path: &Path) -> Vec<(PathBuf, PathOptions)> {
        let mut result = Vec::new();
        debug_log!(self.debug, "matching path={}", event_path.display());

        // Match monitored_entries
        Self::collect_matching_entries(
            event_path,
            &self.monitored_entries,
            &mut result,
            self.debug,
        );

        // Match pending_paths (convert PathEntry → PathOptions)
        for (pending_path, entry) in &self.inotify_state.pending_paths {
            if !Self::path_matches(event_path, pending_path, entry.recursive.unwrap_or(false)) {
                continue;
            }
            let opts = match PathOptions::try_from(entry) {
                Ok(o) => o,
                Err(_) => continue,
            };
            debug_log!(
                self.debug,
                "  check {}/pending (cmd={}, recursive={}): MATCH",
                pending_path.display(),
                opts.cmd.as_deref().unwrap_or("global"),
                opts.recursive
            );
            result.push((pending_path.clone(), opts));
        }
        if result.is_empty() {
            debug_log!(self.debug, "  -> no matching entries");
        }
        result
    }

    /// Check if an event path matches a monitored path (recursive or direct).
    fn path_matches(event_path: &Path, entry_path: &Path, recursive: bool) -> bool {
        if recursive {
            event_path.starts_with(entry_path)
        } else {
            event_path == entry_path || event_path.parent() == Some(entry_path)
        }
    }

    /// Collect matching (path, opts) from a slice into result, with debug logging.
    fn collect_matching_entries(
        event_path: &Path,
        entries: &[(PathBuf, PathOptions)],
        result: &mut Vec<(PathBuf, PathOptions)>,
        debug: bool,
    ) {
        for (monitored_path, opts) in entries {
            let matches = Self::path_matches(event_path, monitored_path, opts.recursive);
            debug_log!(
                debug,
                "  check {} (cmd={}, recursive={}): {}",
                monitored_path.display(),
                opts.cmd.as_deref().unwrap_or("global"),
                opts.recursive,
                if matches { "MATCH" } else { "no" }
            );
            if matches {
                result.push((monitored_path.clone(), opts.clone()));
            }
        }
    }
}
