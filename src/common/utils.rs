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

pub fn get_proc_info(tracker: Option<&ProcessTracker>, pid: u32, file_path: &Path) -> ProcInfo {
    // 1. Generation-safe topology from the event-driven tracker.
    let mut info = ProcInfo::default();
    if let Some(t) = tracker {
        let view = t.view();
        if let Some(key) = view.current(Tgid(pid)) {
            info.tgid = key.tgid.0;
            if let Some(parent) = view.get(key).and_then(|n| n.current_parent()) {
                info.ppid = parent.tgid.0;
            }
            if let Some(meta) = view.metadata(key) {
                info.comm = meta.comm.clone().unwrap_or_default();
            }
        }
    }
    // 2. On-demand /proc for comm/cmd/uid (short-lived processes may be
    // gone; fall back to file owner for user).
    let proc_root = std::path::Path::new("/proc");
    if let Some(meta) = proc_tree::read_metadata(proc_root, pid) {
        if info.comm.is_empty() {
            info.comm = meta.comm.clone().unwrap_or_default();
        }
        if let Some(uid) = meta.uid {
            info.user = uid_to_username(uid);
        }
    }
    if info.cmd.is_empty() {
        info.cmd = proc_tree::read_cmdline(proc_root, pid).unwrap_or_default();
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

/// Build the current-parent ancestry chain for a PID (RUN-23): walks the
/// tracker's generation-safe ancestry, resolving comm from metadata and
/// cmdline on demand.
pub fn build_chain(tracker: &ProcessTracker, pid: u32) -> Vec<crate::common::ChainLink> {
    let view = tracker.view();
    let Some(key) = view.current(Tgid(pid)) else {
        return Vec::new();
    };
    let (keys, _end) = view.ancestors(key, proc_tree::AncestorMode::CurrentParent);
    let proc_root = std::path::Path::new("/proc");
    keys.into_iter()
        .filter_map(|k| {
            let node = view.get(k)?;
            let comm = node
                .metadata()
                .and_then(|m| m.comm.clone())
                .unwrap_or_default();
            let user = node
                .metadata()
                .and_then(|m| m.uid)
                .map(uid_to_username)
                .unwrap_or_default();
            let cmd = proc_tree::read_cmdline(proc_root, k.tgid.0).unwrap_or_default();
            Some(crate::common::ChainLink {
                pid: k.tgid.0,
                comm,
                cmd,
                user,
            })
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
