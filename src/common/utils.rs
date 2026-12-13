use std::path::Path;

pub use sizefilter::{SizeFilter, SizeOp, format_size, parse_size, parse_size_filter};

use proc_tree::{ProcessTracker, Tgid};

/// Threshold for disk space pre-check.
/// `Percent(pct)` — warn when free space drops below `pct`% of total.
/// `Bytes(n)`    — warn when free space drops below `n` bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiskFreeThreshold {
    Percent(f64),
    Bytes(u64),
}

/// Parse a `--disk-min-free` style value.
/// "10%" → DiskFreeThreshold::Percent(10.0)
/// "5GB" → DiskFreeThreshold::Bytes(5_368_709_120)
/// "500MB" → DiskFreeThreshold::Bytes(524_288_000)
pub fn parse_disk_min_free(s: &str) -> Result<DiskFreeThreshold, String> {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let val: f64 = pct
            .trim()
            .parse()
            .map_err(|e| format!("invalid percentage '{}': {}", pct, e))?;
        if val <= 0.0 || val > 100.0 {
            return Err(format!("percentage must be between 0 and 100, got {}", val));
        }
        Ok(DiskFreeThreshold::Percent(val))
    } else {
        let bytes = parse_size(s).map_err(|e| format!("invalid size '{}': {}", s, e))?;
        if bytes <= 0 {
            return Err("disk-min-free must be positive".to_string());
        }
        Ok(DiskFreeThreshold::Bytes(bytes as u64))
    }
}

/// Resolved process info for a file event (event-driven, RUN-23).
///
/// The tracker contributes generation-safe topology (tgid/ppid, comm from
/// the cn_proc `Comm` events); `/proc` is read on demand for the fields the
/// event stream cannot carry (cmdline, uid). PID reuse needs no manual
/// verification — `ProcessKey` generations guarantee the current lookup.
#[derive(Debug, Clone, Default)]
pub struct ProcInfo {
    pub comm: String,
    pub cmd: String,
    pub user: String,
    pub ppid: u32,
    pub tgid: u32,
}

/// Which process generation can have produced an event read at `read_at_ns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventGeneration {
    /// The tracker knows the generation; attribution may use it.
    Known(proc_tree::ProcessKey),
    /// The pid currently names a generation born after the reader took the
    /// event off the queue. The event belongs to an older generation or to a
    /// process the tracker never saw; `/proc/<pid>` names the newer process,
    /// so it must not be used for this event.
    Rejected,
    /// The tracker has no opinion (never seen, or the tombstone was pruned).
    /// `/proc` may still identify the process.
    Unknown,
}

/// Pick the process generation that can have produced an event read at
/// `read_at_ns`.
///
/// `current(pid)` is the normal answer.  If that generation was born after the
/// reader took the event off the queue, it cannot be the producer.  The public
/// history API exposes a retired generation only while the pid is unclaimed,
/// so a claimed pid cannot be resolved to its predecessor; report `Rejected`
/// instead of attributing the event to the newer process.  A read time of 0
/// means the record carries no clock evidence (tests).
pub fn generation_for_event(
    view: &proc_tree::core::ReadView<'_>,
    pid: u32,
    read_at_ns: u64,
) -> EventGeneration {
    if let Some(current) = view.current(Tgid(pid)) {
        if read_at_ns != 0
            && view
                .get(current)
                .is_some_and(|node| node.born_ts() > read_at_ns)
        {
            return EventGeneration::Rejected;
        }
        return EventGeneration::Known(current);
    }
    match view.history_lookup(Tgid(pid)) {
        proc_tree::HistoryLookup::KnownExited(key) => EventGeneration::Known(key),
        proc_tree::HistoryLookup::Live(_)
        | proc_tree::HistoryLookup::HistoryPruned
        | proc_tree::HistoryLookup::NeverKnown => EventGeneration::Unknown,
    }
}

pub fn get_proc_info(
    tracker: Option<&ProcessTracker>,
    attribution: &crate::common::attribution::AttributionStore,
    pid: u32,
    file_path: &Path,
    read_at_ns: u64,
) -> ProcInfo {
    // 1. Generation-safe topology. `current` wins unless it was born after
    // the event was read; a retired generation still has a snapshot and a
    // lineage, so use it instead of falling back to whatever now owns the pid.
    let mut info = ProcInfo::default();
    let generation = tracker.map(|t| generation_for_event(&t.view(), pid, read_at_ns));
    if let (Some(t), Some(EventGeneration::Known(key))) = (tracker, generation) {
        let view = t.view();
        {
            info.tgid = key.tgid.0;
            if let Some(parent) = view.get(key).and_then(|n| n.current_parent()) {
                info.ppid = parent.tgid.0;
            }
            if let Some(stored) = attribution.get(key) {
                info.comm = stored.comm.clone();
                info.cmd = stored.cmd.clone();
                info.user = stored.user.clone();
            }
            if let Some(meta) = view.metadata(key) {
                if info.comm.is_empty() {
                    info.comm = meta.comm.clone().unwrap_or_default();
                }
                if info.user.is_empty() {
                    info.user = meta.uid.map(uid_to_username).unwrap_or_default();
                }
            }
        }
    }
    // 2. On-demand /proc for comm/cmd/uid. `/proc` is the freshest image
    // name, so it overrides the tracker and the snapshot while the process
    // (or its zombie entry) is still visible. A rejected generation means
    // `/proc/<pid>` names a different process; do not read it.
    let proc_root = std::path::Path::new("/proc");
    if !matches!(generation, Some(EventGeneration::Rejected)) {
        if let Some(meta) = proc_tree::read_metadata(proc_root, pid) {
            if let Some(comm) = meta.comm
                && !comm.is_empty()
            {
                info.comm = comm;
            }
            if let Some(uid) = meta.uid {
                info.user = uid_to_username(uid);
            }
        }
        if info.cmd.is_empty() {
            info.cmd = proc_tree::read_cmdline(proc_root, pid).unwrap_or_default();
        }
    }
    if info.user.is_empty() {
        info.user = read_file_owner(file_path).unwrap_or_default();
    }
    info
}

/// UID → username via the `users` crate (0.5's `uid_to_username` was
/// removed with the compat layer).
pub fn uid_to_username(uid: u32) -> String {
    users::get_user_by_uid(uid)
        .map(|u| u.name().to_string_lossy().into_owned())
        .unwrap_or_else(|| uid.to_string())
}

/// Build the immutable creation-lineage chain for a PID.
///
/// The chain follows proc-tree's generation-safe lineage through retained
/// tombstones, so an ancestor that exited after the fork is still present.
/// Presentation fields come from fsmon's attribution store first (it survives
/// the process), then the live tracker metadata, then `/proc` for the command
/// line. A generation without any snapshot still yields a link with its PID:
/// the topology is known even when the names are not.
pub fn build_chain(
    tracker: &ProcessTracker,
    attribution: &crate::common::attribution::AttributionStore,
    pid: u32,
    read_at_ns: u64,
) -> Vec<crate::common::ChainLink> {
    let view = tracker.view();
    let EventGeneration::Known(key) = generation_for_event(&view, pid, read_at_ns) else {
        return Vec::new();
    };
    let (keys, _end) = view.lineage_chain(key);
    let proc_root = std::path::Path::new("/proc");
    keys.into_iter()
        .map(|k| {
            let live = view.get(k).is_some_and(|node| node.live());
            let metadata = view.metadata(k);
            let stored = attribution.get(k);
            let mut comm = stored.map(|a| a.comm.clone()).unwrap_or_default();
            let mut user = stored.map(|a| a.user.clone()).unwrap_or_default();
            if comm.is_empty() {
                comm = metadata.and_then(|m| m.comm.clone()).unwrap_or_default();
            }
            if comm.is_empty() && live {
                // The kernel sends COMM only on PR_SET_NAME and writes to
                // /proc/pid/comm, never on fork or exec. A live ancestor with
                // no rename and no recorded file event therefore has no
                // tracker metadata; /proc still knows its name.
                comm = proc_tree::read_metadata(proc_root, k.tgid.0)
                    .and_then(|m| m.comm)
                    .unwrap_or_default();
            }
            if user.is_empty() {
                user = metadata
                    .and_then(|m| m.uid)
                    .map(uid_to_username)
                    .unwrap_or_default();
            }
            let mut cmd = if live {
                proc_tree::read_cmdline(proc_root, k.tgid.0).unwrap_or_default()
            } else {
                String::new()
            };
            if cmd.is_empty()
                && let Some(a) = stored
            {
                cmd = a.cmd.clone();
            }
            crate::common::ChainLink {
                pid: k.tgid.0,
                comm,
                cmd,
                user,
            }
        })
        .collect()
}

/// Fallback: read file owner UID from filesystem metadata
fn read_file_owner(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some(uid_to_username(metadata.uid()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- cross-crate integration tests --

    #[test]
    fn reexported_parse_size_still_works() {
        // These functions now come from sizefilter crate via re-export
        assert_eq!(parse_size("1GB").unwrap(), 1073741824);
        assert_eq!(format_size(1024), "1.0KiB");
        let f = parse_size_filter(">=500MB").unwrap();
        assert_eq!(f.op(), SizeOp::Ge);
        assert_eq!(f.bytes(), 524288000);
    }

    #[test]
    fn size_error_converts_to_anyhow() {
        // SizeError implements std::error::Error → auto-converts to anyhow::Error via ?
        fn returns_anyhow() -> anyhow::Result<i64> {
            Ok(parse_size("invalid")?)
        }
        let err = returns_anyhow().unwrap_err();
        assert!(err.to_string().contains("invalid number"));
    }

    #[test]
    fn test_parse_disk_min_free_percent() {
        let t = parse_disk_min_free("10%").unwrap();
        assert_eq!(t, DiskFreeThreshold::Percent(10.0));

        let t = parse_disk_min_free("0.5%").unwrap();
        assert_eq!(t, DiskFreeThreshold::Percent(0.5));
    }

    #[test]
    fn test_parse_disk_min_free_bytes() {
        let t = parse_disk_min_free("1GB").unwrap();
        assert_eq!(t, DiskFreeThreshold::Bytes(1_073_741_824));

        let t = parse_disk_min_free("500MB").unwrap();
        assert_eq!(t, DiskFreeThreshold::Bytes(524_288_000));
    }

    #[test]
    fn test_parse_disk_min_free_errors() {
        assert!(parse_disk_min_free("101%").is_err());
        assert!(parse_disk_min_free("0%").is_err());
        assert!(parse_disk_min_free("-1GB").is_err());
        assert!(parse_disk_min_free("invalid").is_err());
    }

    #[test]
    fn test_parse_disk_min_free_invalid_percent_range() {
        assert!(parse_disk_min_free("150%").is_err(), ">100 should fail");
        assert!(parse_disk_min_free("-5%").is_err(), "negative should fail");
        assert!(parse_disk_min_free("0%").is_err(), "0 should fail");
    }
}
