use anyhow::{Context, bail};
use std::collections::VecDeque;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use crate::{debug_log, info_log, warning_log};

use crate::common::dir_cache;
use crate::common::fid_parser::{
    FsGroup, mark_directory_at, mark_mask_from_options, mark_recursive_with_depth, open_dir_safe,
    unmark_directory_at,
};
use crate::common::filters::{self, PathOptions};
use crate::common::monitored::PathEntry;

use super::{FsGroupKey, Monitor};

impl Monitor {
    pub fn add_path(&mut self, entry: &PathEntry) -> anyhow::Result<()> {
        self.add_path_replacing(entry, None)
    }

    /// Add a path, optionally treating `previous` as the owner snapshot that
    /// the new entry replaces.  The socket Add path passes the snapshot it
    /// captured before removing the old entry, so replacing a narrower or
    /// wider set of event types also narrows the kernel mask.
    pub(crate) fn add_path_replacing(
        &mut self,
        entry: &PathEntry,
        previous: Option<&[(PathBuf, PathOptions)]>,
    ) -> anyhow::Result<()> {
        debug_log!(
            self.debug,
            "add_path: path={} cmd={}",
            entry.path.display(),
            entry
                .cmd
                .as_deref()
                .unwrap_or(crate::common::monitored::CMD_GLOBAL)
        );
        let (_original, path) = filters::resolve_recursion_check(&entry.path);
        let opts = PathOptions::try_from(entry)?;

        if opts.cmd.as_deref() == Some("fsmon") {
            bail!(
                "Cannot monitor 'fsmon' process: fsmon daemon's own events \
                 are excluded from monitoring."
            );
        }

        // Reject paths that overlap with the log directory.  This applies to
        // an existing path as well: adding a second cmd group must not slip
        // the log directory past the startup check.
        if let Some(ref log_dir) = self.log_dir {
            let log_canonical = log_dir.canonicalize().unwrap_or_else(|_| log_dir.clone());
            let is_exact = log_canonical == path;
            let is_parent_recursive = opts.recursive && log_canonical.starts_with(&path);
            if is_exact || is_parent_recursive {
                bail!(
                    "Cannot monitor '{}': {} — \
                     Tip: use a path outside the log directory, or use a different logging.path",
                    path.display(),
                    if is_exact {
                        "this path is the log directory itself".to_string()
                    } else {
                        format!("log directory '{}' is inside this path", log_dir.display())
                    },
                );
            }
        }

        let is_new_path = !self.paths.contains(&path);
        if !is_new_path {
            debug_log!(
                self.debug,
                "  path already monitored — adding cmd and updating fanotify mask"
            );
            let old_entries = match previous {
                Some(old) => old.to_vec(),
                None => self.monitored_entries.clone(),
            };
            self.monitored_entries.push((path.clone(), opts.clone()));
            self.sync_path_masks(&path, &old_entries);
            let cmd_label = opts
                .cmd
                .as_deref()
                .unwrap_or(crate::common::monitored::CMD_GLOBAL);
            eprintln!(
                "Monitoring entry: [{}] {} (recursive={})",
                cmd_label,
                path.display(),
                opts.recursive
            );
            self.metrics
                .set_monitored_paths(self.monitored_entries.len() as i64);
            return Ok(());
        }

        if !path.exists() {
            let already_pending = self.inotify_state.pending_paths.iter().any(|(p, e)| {
                p == &path
                    && match (e.cmd.as_deref(), entry.cmd.as_deref()) {
                        (None, Some(crate::common::monitored::CMD_GLOBAL))
                        | (Some(crate::common::monitored::CMD_GLOBAL), None) => true,
                        (a, b) => a == b,
                    }
            });
            if !already_pending {
                info_log!(
                    "Path '{}' does not exist yet — will start monitoring when created.",
                    path.display()
                );
                self.inotify_state
                    .pending_paths
                    .push((path.clone(), entry.clone()));
                self.setup_inotify_watches();
            }
            return Ok(());
        }

        let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());

        let path_mask = mark_mask_from_options(&opts);

        let cmd_label = opts
            .cmd
            .as_deref()
            .unwrap_or(crate::common::monitored::CMD_GLOBAL);
        eprintln!(
            "Monitoring entry: [{}] {} (recursive={})",
            cmd_label,
            path.display(),
            opts.recursive,
        );

        let dev_id = std::fs::metadata(&canonical)
            .ok()
            .map(|m| std::os::linux::fs::MetadataExt::st_dev(&m))
            .unwrap_or(0);

        let factory = self
            .fanotify
            .factory
            .clone()
            .context("fanotify factory has not been started")?;

        let existing_key = self
            .fanotify
            .groups
            .iter()
            .find_map(|(key, g)| if g.dev_id == dev_id { Some(key) } else { None });

        let group_key = if let Some(key) = existing_key {
            let fan_fd = &self.fanotify.groups[key].fan_fd;
            // Use fd-level operations to avoid TOCTOU (F-017)
            match open_dir_safe(&canonical) {
                Ok(dir_fd) => {
                    if let Err(e) = mark_directory_at(&factory, fan_fd, &dir_fd, path_mask) {
                        warning_log!(
                            "Cannot inode-mark {} on fd {}: {:#}",
                            canonical.display(),
                            fan_fd.as_raw_fd(),
                            e
                        );
                    } else if opts.recursive && canonical.is_dir() {
                        let _ = mark_recursive_with_depth(
                            &factory,
                            fan_fd,
                            path_mask,
                            &canonical,
                            opts.max_depth,
                            self.fanotify.shared_dir_cache.as_ref(),
                        );
                    }
                }
                Err(e) => {
                    warning_log!("Cannot open {} for marking: {:#}", canonical.display(), e);
                }
            }
            self.fanotify.groups[key].ref_count += 1;
            info_log!(
                "Monitoring {} on existing fd {}",
                canonical.display(),
                self.fanotify.groups[key].fan_fd.as_raw_fd()
            );
            key
        } else {
            let dir_fd = open_dir_safe(&canonical)?;
            let new_fd = factory
                .create_group_and_mark(&dir_fd, self.group_init_flags(), path_mask)
                .with_context(|| {
                    format!(
                        "fanotify group creation failed for {} (requires Linux 5.9+ kernel)",
                        canonical.display()
                    )
                })?;

            if opts.recursive && canonical.is_dir() {
                let _ = mark_recursive_with_depth(
                    &factory,
                    &new_fd,
                    path_mask,
                    &canonical,
                    opts.max_depth,
                    self.fanotify.shared_dir_cache.as_ref(),
                );
            }

            let key = self.fanotify.groups.insert(FsGroup {
                dev_id,
                fan_fd: new_fd,
                ref_count: 1,
            });

            self.spawn_fd_reader(key);
            key
        };

        self.fanotify.path_to_group.insert(path.clone(), group_key);
        self.paths.push(path.clone());
        self.canonical_paths.push(canonical.clone());
        self.monitored_entries.push((path.clone(), opts.clone()));

        // Recursive paths were cached by the marking walk; only non-recursive
        // roots still need an explicit entry.
        if !opts.recursive
            && canonical.is_dir()
            && let Some(ref cache) = self.fanotify.shared_dir_cache
        {
            dir_cache::cache_dir_handle(cache, &canonical);
        }

        self.metrics
            .set_monitored_paths(self.monitored_entries.len() as i64);
        Ok(())
    }

    pub fn remove_path(&mut self, path: &Path, cmd: Option<&str>) -> anyhow::Result<()> {
        // `paths` and `monitored_entries` hold resolved paths. Resolve here as
        // well so a remove through a symlinked spelling targets the same entry.
        let resolved = filters::resolve_recursion_check(path).1;
        let path = resolved.as_path();
        debug_log!(
            self.debug,
            "remove_path: path={} cmd={}",
            path.display(),
            cmd.unwrap_or("*")
        );

        let is_removed = |candidate: &Path, opts: &PathOptions| {
            candidate == path
                && match cmd {
                    None => true,
                    Some(c) if c == crate::common::monitored::CMD_GLOBAL => opts.cmd.is_none(),
                    Some(c) => opts.cmd.as_deref() == Some(c),
                }
        };

        // Keep the pre-removal owner set. `sync_path_masks` compares it with
        // the entries that remain, so a nested path can drop only its own bits
        // and leave an ancestor's recursive coverage intact.
        let old_entries = self.monitored_entries.clone();
        let before = self.monitored_entries.len();
        self.monitored_entries.retain(|(p, o)| !is_removed(p, o));
        let removed = before - self.monitored_entries.len();

        let pending_before = self.inotify_state.pending_paths.len();
        self.inotify_state.pending_paths.retain(|(p, e)| {
            !(p == path
                && match cmd {
                    None => true,
                    Some(c) if c == crate::common::monitored::CMD_GLOBAL => {
                        e.cmd.is_none()
                            || e.cmd.as_deref() == Some(crate::common::monitored::CMD_GLOBAL)
                    }
                    Some(c) => e.cmd.as_deref() == Some(c),
                })
        });
        let removed_pending = pending_before - self.inotify_state.pending_paths.len();

        if removed == 0 && removed_pending == 0 {
            return Err(anyhow::anyhow!("Path not found: {}", path.display()));
        }

        self.sync_path_masks(path, &old_entries);

        let has_other = self.monitored_entries.iter().any(|(p, _)| p == path);
        if !has_other {
            if let Some(pos) = self.paths.iter().position(|p| p == path) {
                if let Some(key) = self.fanotify.path_to_group.get(path).copied() {
                    self.fanotify.groups[key].ref_count =
                        self.fanotify.groups[key].ref_count.saturating_sub(1);
                    if self.fanotify.groups[key].ref_count == 0 {
                        self.fanotify.groups.remove(key);
                    }
                }
                self.paths.remove(pos);
                self.canonical_paths.remove(pos);
                self.fanotify.path_to_group.remove(path);
            }
            eprintln!("Removed entry: {}", path.display());
        } else {
            let label = cmd.unwrap_or("?");
            eprintln!("Removed entry: [{}] {}", label, path.display());
        }

        // A pending path has no inode mark of its own; the temporary parent
        // mark is its only kernel state. Drop it once the target is active
        // (the active mark replaces it) or no longer watched at all.
        if self.inotify_state.temp_parent_marks.contains_key(path) {
            let still_pending = self
                .inotify_state
                .pending_paths
                .iter()
                .any(|(p, _)| p == path);
            let active = self.paths.iter().any(|p| p == path);
            if active || !still_pending {
                self.remove_temp_parent_mark(path);
            }
        }

        if removed_pending > 0 {
            self.setup_inotify_watches();
        }

        self.metrics
            .set_monitored_paths(self.monitored_entries.len() as i64);
        self.metrics
            .set_reader_groups(self.fanotify.groups.len() as i64);
        Ok(())
    }

    /// Every mask bit that some owner still wants on the inode at `canonical`.
    ///
    /// `entries` is an owner snapshot. A mark can have several owners: an
    /// explicit path (including an alias of the same inode), every recursive
    /// ancestor whose walk reached the inode, and a temporary parent mark.
    /// The kernel keeps one mark per (group, inode), so its mask is the union
    /// of these owners.
    pub(crate) fn mask_for_inode(
        &self,
        entries: &[(PathBuf, PathOptions)],
        canonical: &Path,
        group_key: FsGroupKey,
    ) -> u64 {
        let mut mask = 0u64;
        for (entry_path, opts) in entries {
            let Some(&entry_group) = self.fanotify.path_to_group.get(entry_path) else {
                continue;
            };
            if entry_group != group_key {
                continue;
            }
            let Some(pos) = self.paths.iter().position(|p| p == entry_path) else {
                continue;
            };
            if Self::entry_owns_inode(&self.canonical_paths[pos], opts, canonical) {
                mask |= mark_mask_from_options(opts);
            }
        }
        for mark in self.inotify_state.temp_parent_marks.values() {
            if mark.group == group_key && mark.parent == canonical {
                mask |= mark.mask;
            }
        }
        mask
    }

    /// Does this entry put a mark on the inode at `canonical`?
    fn entry_owns_inode(entry_canonical: &Path, opts: &PathOptions, canonical: &Path) -> bool {
        if entry_canonical == canonical {
            return true;
        }
        if !opts.recursive {
            return false;
        }
        let Ok(relative) = canonical.strip_prefix(entry_canonical) else {
            return false;
        };
        let depth = relative.components().count() as u32;
        match opts.max_depth {
            Some(max) => depth <= max,
            None => true,
        }
    }

    /// Bring the kernel mask for `path` in line with the current entries.
    ///
    /// `old_entries` is the owner snapshot from before the change. The delta
    /// is applied to the path's inode and, when either snapshot has a
    /// recursive entry at `path`, to every marked descendant. This is what
    /// makes add/remove narrow as well as widen: `FAN_MARK_ADD` alone only
    /// ever grows the mask.
    fn sync_path_masks(&self, path: &Path, old_entries: &[(PathBuf, PathOptions)]) {
        if self.fanotify.factory.is_none() {
            return;
        }
        let Some(pos) = self.paths.iter().position(|p| p == path) else {
            return;
        };
        let canonical = self.canonical_paths[pos].clone();
        let Some(&group_key) = self.fanotify.path_to_group.get(path) else {
            return;
        };

        let old_mask = self.mask_for_inode(old_entries, &canonical, group_key);
        let new_mask = self.mask_for_inode(&self.monitored_entries, &canonical, group_key);
        self.apply_mask_delta(&canonical, group_key, old_mask, new_mask);

        let mut scopes: Vec<&PathOptions> = Vec::new();
        for (entry_path, opts) in old_entries.iter().chain(self.monitored_entries.iter()) {
            if entry_path == path && opts.recursive {
                scopes.push(opts);
            }
        }
        if scopes.is_empty() {
            return;
        }
        let unlimited = scopes.iter().any(|opts| opts.max_depth.is_none());
        let max_depth = scopes.iter().filter_map(|opts| opts.max_depth).max();
        if !unlimited && max_depth == Some(0) {
            return;
        }

        let mut queue: VecDeque<(PathBuf, u32)> = VecDeque::new();
        Self::push_child_dirs(&canonical, 1, &mut queue);
        while let Some((dir, depth)) = queue.pop_front() {
            if !unlimited && max_depth.is_some_and(|max| depth > max) {
                continue;
            }
            let old_mask = self.mask_for_inode(old_entries, &dir, group_key);
            let new_mask = self.mask_for_inode(&self.monitored_entries, &dir, group_key);
            if old_mask == 0 && new_mask == 0 {
                continue;
            }
            self.apply_mask_delta(&dir, group_key, old_mask, new_mask);
            if unlimited || max_depth.is_some_and(|max| depth < max) {
                Self::push_child_dirs(&dir, depth + 1, &mut queue);
            }
        }
    }

    fn push_child_dirs(dir: &Path, depth: u32, queue: &mut VecDeque<(PathBuf, u32)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                queue.push_back((entry.path(), depth));
            }
        }
    }

    /// Apply only the bits that differ between two owner unions.
    pub(crate) fn apply_mask_delta(
        &self,
        path: &Path,
        group_key: FsGroupKey,
        old_mask: u64,
        new_mask: u64,
    ) {
        let remove = old_mask & !new_mask;
        let add = new_mask & !old_mask;
        if remove == 0 && add == 0 {
            return;
        }
        let Some(factory) = self.fanotify.factory.as_ref() else {
            return;
        };
        let Some(group) = self.fanotify.groups.get(group_key) else {
            return;
        };
        let Ok(dir_fd) = open_dir_safe(path) else {
            debug_log!(
                self.debug,
                "cannot open {} to update its fanotify mark; the mark is left as is",
                path.display()
            );
            return;
        };

        if remove != 0 {
            match unmark_directory_at(factory, &group.fan_fd, &dir_fd, remove) {
                Ok(()) => debug_log!(
                    self.debug,
                    "removed fanotify mask {:#x} from {}",
                    remove,
                    path.display()
                ),
                Err(e) if is_missing_mark(&e) => debug_log!(
                    self.debug,
                    "no fanotify mark on {} to remove {:#x}",
                    path.display(),
                    remove
                ),
                Err(e) => {
                    warning_log!(
                        "Cannot remove fanotify mask bits from {}: {:#}",
                        path.display(),
                        e
                    );
                }
            }
        }
        if add != 0
            && let Err(e) = mark_directory_at(factory, &group.fan_fd, &dir_fd, add)
        {
            warning_log!(
                "Cannot add fanotify mask bits to {}: {:#}",
                path.display(),
                e
            );
        }
    }

    /// Check disk space for the log directory against the configured threshold.
    pub(crate) fn check_disk_space(log_dir: &std::path::Path, threshold_str: &str) {
        let threshold = match crate::common::utils::parse_disk_min_free(threshold_str) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[WARNING] Invalid disk-min-free '{}': {}", threshold_str, e);
                return;
            }
        };

        let stat = match nix::sys::statvfs::statvfs(log_dir) {
            Ok(s) => s,
            Err(e) => {
                warning_log!("Cannot stat filesystem for '{}': {}", log_dir.display(), e);
                return;
            }
        };

        let block_size = stat.block_size() as u64;
        let total = stat.blocks() as u64 * block_size;
        let free = stat.blocks_available() as u64 * block_size;

        if total == 0 {
            return;
        }

        let below = match threshold {
            crate::common::utils::DiskFreeThreshold::Percent(min_pct) => {
                let free_pct = (free as f64 / total as f64) * 100.0;
                if free_pct < min_pct {
                    warning_log!(
                        "Low disk space on '{}': {:.1}% free ({}/{}), threshold is {}%",
                        log_dir.display(),
                        free_pct,
                        crate::common::utils::format_size(free as i64),
                        crate::common::utils::format_size(total as i64),
                        min_pct,
                    );
                    true
                } else {
                    false
                }
            }
            crate::common::utils::DiskFreeThreshold::Bytes(min_bytes) => {
                if free < min_bytes {
                    warning_log!(
                        "Low disk space on '{}': {} free, threshold is {}",
                        log_dir.display(),
                        crate::common::utils::format_size(free as i64),
                        crate::common::utils::format_size(min_bytes as i64),
                    );
                    true
                } else {
                    false
                }
            }
        };

        if !below {
            info_log!(
                "Disk space OK on '{}': {} free",
                log_dir.display(),
                crate::common::utils::format_size(free as i64)
            );
        }
    }

    /// Find the deepest existing ancestor directory of a path.
    pub(crate) fn nearest_existing_ancestor(path: &Path) -> Option<PathBuf> {
        let mut p = path.to_path_buf();
        loop {
            if p.is_dir() {
                return Some(p);
            }
            if !p.pop() {
                return None;
            }
        }
    }
}

/// `FAN_MARK_REMOVE` reports `ENOENT` for an inode that has no mark in this
/// group. That is the desired end state, not a failure.
fn is_missing_mark(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.raw_os_error() == Some(libc::ENOENT))
    })
}

#[cfg(test)]
mod tests {
    use super::Monitor;
    use crate::common::filters::PathOptions;
    use std::path::Path;

    fn opts(recursive: bool, max_depth: Option<u32>) -> PathOptions {
        PathOptions {
            recursive,
            max_depth,
            ..PathOptions::default()
        }
    }

    #[test]
    fn a_recursive_entry_owns_its_whole_subtree() {
        let opts = opts(true, None);
        assert!(Monitor::entry_owns_inode(
            Path::new("/watched"),
            &opts,
            Path::new("/watched")
        ));
        assert!(Monitor::entry_owns_inode(
            Path::new("/watched"),
            &opts,
            Path::new("/watched/a/b")
        ));
    }

    #[test]
    fn a_recursive_entry_stops_at_max_depth() {
        let opts = opts(true, Some(1));
        assert!(Monitor::entry_owns_inode(
            Path::new("/watched"),
            &opts,
            Path::new("/watched/a")
        ));
        assert!(!Monitor::entry_owns_inode(
            Path::new("/watched"),
            &opts,
            Path::new("/watched/a/b")
        ));
    }

    #[test]
    fn a_non_recursive_entry_owns_only_its_inode() {
        let opts = opts(false, None);
        assert!(Monitor::entry_owns_inode(
            Path::new("/watched"),
            &opts,
            Path::new("/watched")
        ));
        assert!(!Monitor::entry_owns_inode(
            Path::new("/watched"),
            &opts,
            Path::new("/watched/child")
        ));
    }

    #[test]
    fn an_alias_is_matched_by_its_canonical_path() {
        let opts = opts(false, None);
        assert!(Monitor::entry_owns_inode(
            Path::new("/real/watched"),
            &opts,
            Path::new("/real/watched")
        ));
        assert!(!Monitor::entry_owns_inode(
            Path::new("/real/watched"),
            &opts,
            Path::new("/real/watched/child")
        ));
    }
}
