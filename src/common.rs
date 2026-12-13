pub mod attribution;
pub mod cli;
pub mod color;
pub mod config;
pub mod dir_cache;
pub mod fid_parser;
pub mod filters;
pub mod help;
pub mod metrics;
pub mod monitor;
pub mod monitored;
pub mod privileges;
pub mod proc_cache;
pub mod proc_scan;
pub mod security;
pub mod socket;
pub mod utils;
pub mod watchdog;
pub use cli::AddArgs;
pub use utils::{SizeFilter, SizeOp, parse_size, parse_size_filter};

use anyhow::Result;
use jiff::Timestamp;

use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::PathBuf;

/// Enforces single daemon instance via an exclusive `flock(2)` on
/// `/run/user/<UID>/fsmon/lock`.
///
/// The lock is a file lock, not a bound socket: the kernel drops it when the
/// holder dies, so a crashed daemon leaves no stale lock behind, and two
/// daemons can never both reclaim one — which a bind/connect/unlink/rebind
/// sequence cannot promise.
///
/// # Examples
///
/// ```ignore
/// use fsmon::common::DaemonLock;
///
/// // Acquire exclusive lock (fails if another daemon is running)
/// let _lock = DaemonLock::acquire()?;
///
/// // Lock is automatically released when dropped
/// // ...
/// # Ok::<(), anyhow::Error>(())
/// ```
#[derive(Debug)]
pub struct DaemonLock {
    /// Holds the exclusive lock for as long as the daemon runs. Dropping it
    /// releases the lock.
    #[allow(dead_code)]
    flock: nix::fcntl::Flock<std::fs::File>,
}

impl DaemonLock {
    /// Acquire exclusive lock. Fails if another daemon is already running.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Another daemon instance is already running (`EWOULDBLOCK`)
    /// - The lock file cannot be created or opened
    pub fn acquire() -> Result<Self> {
        let path = crate::common::socket::lock_path();

        // Ensure parent directory exists (e.g. /run/user/1000)
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            crate::common::ensure_daemon_dir_permissions(parent)?;
        }

        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| anyhow::anyhow!("Failed to open lock file {}: {}", path.display(), e))?;

        let flock = nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock)
            .map_err(|(_, errno)| match errno {
                nix::errno::Errno::EWOULDBLOCK => {
                    anyhow::anyhow!("Another fsmon daemon is already running")
                }
                e => anyhow::anyhow!("Failed to lock {}: {}", path.display(), e),
            })?;

        // The lock file holds no data, but it must stay reachable by the
        // target user: the daemon may run as root while the lock is left
        // behind for the user's own daemon to pick up.
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o666));
        crate::common::config::chown_to_original_user(&path);

        Ok(DaemonLock { flock })
    }
}

/// 确保 daemon 目录权限正确（0700）
pub fn ensure_daemon_dir_permissions(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    crate::common::config::chown_to_original_user(dir);
    Ok(())
}

use std::str::FromStr;

/// Default number of days to keep log files before cleanup.
pub const DEFAULT_KEEP_DAYS: u32 = 30;
/// Default maximum log file size before cleanup (1 GB).
pub const DEFAULT_MAX_SIZE: &str = ">=1GB";

/// Type of filesystem event captured by fsmon.
///
/// Each variant corresponds to a fanotify event type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EventType {
    Access,
    Modify,
    CloseWrite,
    CloseNowrite,
    Open,
    OpenExec,
    Attrib,
    Create,
    Delete,
    DeleteSelf,
    MovedFrom,
    MovedTo,
    MoveSelf,
    FsError,
    /// A rename, reported by the kernel as a **single** event carrying both the
    /// old and the new location (`FAN_RENAME`).
    ///
    /// Mutually exclusive with [`MovedFrom`](Self::MovedFrom) /
    /// [`MovedTo`](Self::MovedTo): the kernel emits either the fused rename
    /// event or the two halves, depending on which bit is in the mark mask, so
    /// this variant is deliberately absent from [`EventType::ALL`].
    Rename,
}

impl EventType {
    pub const ALL: &'static [EventType] = &[
        EventType::Access,
        EventType::Modify,
        EventType::CloseWrite,
        EventType::CloseNowrite,
        EventType::Open,
        EventType::OpenExec,
        EventType::Attrib,
        EventType::Create,
        EventType::Delete,
        EventType::DeleteSelf,
        EventType::MovedFrom,
        EventType::MovedTo,
        EventType::MoveSelf,
        EventType::FsError,
    ];
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            EventType::Access => "ACCESS",
            EventType::Modify => "MODIFY",
            EventType::CloseWrite => "CLOSE_WRITE",
            EventType::CloseNowrite => "CLOSE_NOWRITE",
            EventType::Open => "OPEN",
            EventType::OpenExec => "OPEN_EXEC",
            EventType::Attrib => "ATTRIB",
            EventType::Create => "CREATE",
            EventType::Delete => "DELETE",
            EventType::DeleteSelf => "DELETE_SELF",
            EventType::MovedFrom => "MOVED_FROM",
            EventType::MovedTo => "MOVED_TO",
            EventType::MoveSelf => "MOVE_SELF",
            EventType::FsError => "FS_ERROR",
            EventType::Rename => "RENAME",
        };
        write!(f, "{}", s)
    }
}

/// EventType 解析错误
#[derive(Debug, Clone)]
pub struct ParseEventTypeError {
    /// 无法解析的事件类型字符串
    pub input: String,
}

impl std::fmt::Display for ParseEventTypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Unknown event type: {}", self.input)
    }
}

impl std::error::Error for ParseEventTypeError {}

impl FromStr for EventType {
    type Err = ParseEventTypeError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_uppercase().as_str() {
            "ACCESS" => Ok(EventType::Access),
            "MODIFY" => Ok(EventType::Modify),
            "CLOSE_WRITE" => Ok(EventType::CloseWrite),
            "CLOSE_NOWRITE" => Ok(EventType::CloseNowrite),
            "OPEN" => Ok(EventType::Open),
            "OPEN_EXEC" => Ok(EventType::OpenExec),
            "ATTRIB" => Ok(EventType::Attrib),
            "CREATE" => Ok(EventType::Create),
            "DELETE" => Ok(EventType::Delete),
            "DELETE_SELF" => Ok(EventType::DeleteSelf),
            "MOVED_FROM" => Ok(EventType::MovedFrom),
            "MOVED_TO" => Ok(EventType::MovedTo),
            "MOVE_SELF" => Ok(EventType::MoveSelf),
            "FS_ERROR" => Ok(EventType::FsError),
            "RENAME" => Ok(EventType::Rename),
            _ => Err(ParseEventTypeError {
                input: s.to_string(),
            }),
        }
    }
}

/// A single filesystem event record.
///
/// Contains all metadata about a file change: timestamp, event type,
/// affected path, process information, and optional process ancestry chain.
///
/// # 示例
///
/// ```rust,no_run
/// use fsmon::common::{FileEvent, EventType};
/// use jiff::Timestamp;
/// use std::path::PathBuf;
///
/// # fn main() -> anyhow::Result<()> {
/// let time = Timestamp::now();
/// let event = FileEvent {
///     time,
///     time_unix_us: time.as_microsecond(),
///     event_type: EventType::Create,
///     path: PathBuf::from("/tmp/test.txt"),
///     pid: 1234,
///     comm: "touch".into(),
///     cmd: "touch".into(),
///     group: "_global".into(),
///     user: "user".into(),
///     file_size: 0,
///     ppid: 100,
///     tgid: 1234,
///     chain: vec![],
///     fs_error: None,
/// };
///
/// // 序列化为 JSONL
/// let json = event.to_jsonl_string();
/// println!("Event: {}", json);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEvent {
    pub time: Timestamp,
    /// Microseconds since the Unix epoch. The machine-sortable form of
    /// [`time`](Self::time), within the integer range of jq's numbers.
    /// `#[serde(default)]` lets records written before this field parse.
    #[serde(default)]
    pub time_unix_us: i64,
    pub event_type: EventType,
    pub path: PathBuf,
    pub pid: u32,
    pub comm: String,
    pub cmd: String,
    /// The cmd group this record was routed to: `_global` or a named group.
    /// A record that matches several groups is written once per group.
    #[serde(default = "default_group")]
    pub group: String,
    pub user: String,
    pub file_size: u64,
    #[serde(default)]
    pub ppid: u32,
    #[serde(default)]
    pub tgid: u32,
    #[serde(default)]
    pub chain: Vec<ChainLink>,
    /// FS_ERROR only: `(negative errno, merged error count)`.
    ///
    /// Omitted for every other event type, so existing output is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_error: Option<(i32, u32)>,
}

fn default_group() -> String {
    crate::common::monitored::CMD_GLOBAL.to_string()
}

/// One ancestry link of a file event chain (RUN-23 replacement for the 0.5
/// `ProcessLink`; JSON shape preserved: pid/comm/cmd/user).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainLink {
    pub pid: u32,
    pub comm: String,
    pub cmd: String,
    pub user: String,
}

impl std::fmt::Display for FileEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} {} (pid={}, user={})",
            self.time.strftime("%Y-%m-%d %H:%M:%S"),
            self.event_type,
            self.path.display(),
            self.pid,
            self.user
        )
    }
}

impl FileEvent {
    /// Serialize to a single JSON line (for log storage / pipe output).
    /// `time` is UTC (ISO 8601 with Z suffix); `time_unix_us` is the same
    /// instant as microseconds since the epoch.
    pub fn to_jsonl_string(&self) -> String {
        serde_json::to_string(self).expect("FileEvent serialization should not fail")
    }

    /// Deserialize from a single JSON line
    pub fn from_jsonl_str(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }
}

/// Parse a JSONL line into a FileEvent.
pub fn parse_log_line_jsonl(line: &str) -> Option<FileEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    FileEvent::from_jsonl_str(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_jsonl_string_time_fields() {
        let time = Timestamp::now();
        let ev = FileEvent {
            time,
            time_unix_us: time.as_microsecond(),
            event_type: EventType::Create,
            path: std::path::PathBuf::from("/tmp/test.txt"),
            pid: 1234,
            comm: "touch".into(),
            cmd: "touch".into(),
            group: "_global".into(),
            user: "pilot".into(),
            file_size: 0,
            ppid: 100,
            tgid: 1234,
            chain: vec![],
            fs_error: None,
        };

        let line = ev.to_jsonl_string();
        assert!(line.contains("\"time\":\""), "time is serialized");
        assert!(line.contains("Z\""), "time is UTC");
        assert!(
            line.contains(&format!("\"time_unix_us\":{}", time.as_microsecond())),
            "epoch microseconds are serialized alongside the readable time"
        );

        let parsed = parse_log_line_jsonl(&line).expect("round trip");
        assert_eq!(parsed.time, time);
        assert_eq!(parsed.time_unix_us, time.as_microsecond());
    }
}
