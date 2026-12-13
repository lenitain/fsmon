use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::common::FileEvent;
use crate::common::metrics::MetricsRegistry;
use crate::{debug_log, warning_log};

/// The one append-only JSONL stream in the log directory.
pub(crate) const LOG_FILE_NAME: &str = "events.jsonl";

/// Flush the user-space buffer and call `fdatasync` this often.
const FLUSH_SYNC_INTERVAL: Duration = Duration::from_secs(1);
/// Retry a failed write this often.
const DISK_RETRY_INTERVAL: Duration = Duration::from_secs(10);
/// Events kept while the disk is unavailable.
const MAX_BUFFERED_EVENTS: usize = 10_000;

/// Single-consumer writer for `<log_dir>/events.jsonl`.
///
/// The file is append-only. Before each write the writer compares the path's
/// `(dev, ino)` with the open descriptor, so `logrotate`'s rename-and-create
/// rotation moves subsequent events to the new file. A path that disappeared
/// is recreated on the next write. One `stat` per event is the price of
/// following rotation without a control protocol; file logging is optional.
pub(crate) struct EventLogWriter {
    log_dir: PathBuf,
    log_path: PathBuf,
    file: Option<BufWriter<File>>,
    open_identity: Option<(u64, u64)>,
    disk_buf: VecDeque<FileEvent>,
    disk_healthy: bool,
    last_disk_check: Instant,
    dirty: bool,
    debug: bool,
    metrics: MetricsRegistry,
}

impl std::fmt::Debug for EventLogWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventLogWriter")
            .field("log_path", &self.log_path)
            .field("disk_buf_len", &self.disk_buf.len())
            .field("disk_healthy", &self.disk_healthy)
            .finish()
    }
}

impl EventLogWriter {
    pub(crate) fn new(log_dir: PathBuf, debug: bool, metrics: MetricsRegistry) -> Self {
        let log_path = log_dir.join(LOG_FILE_NAME);
        Self {
            log_dir,
            log_path,
            file: None,
            open_identity: None,
            disk_buf: VecDeque::with_capacity(MAX_BUFFERED_EVENTS),
            disk_healthy: true,
            last_disk_check: Instant::now(),
            dirty: false,
            debug,
            metrics,
        }
    }

    /// Consume the broadcast stream until the daemon shuts down.
    pub(crate) async fn run(mut self, mut rx: tokio::sync::broadcast::Receiver<FileEvent>) {
        use tokio::time::interval;

        let mut flush_sync_timer = interval(FLUSH_SYNC_INTERVAL);

        loop {
            tokio::select! {
                result = rx.recv() => {
                    match result {
                        Ok(event) => {
                            if let Err(e) = self.write_event(&event)
                                && self.debug
                            {
                                debug_log!(self.debug, "EventLogWriter write error: {}", e);
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            self.metrics.add_writer_lagged(n);
                            warning_log!("EventLogWriter dropped {} events (disk too slow)", n);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
                _ = flush_sync_timer.tick() => {
                    if !self.disk_healthy {
                        self.flush_disk_buf();
                    }
                    self.flush_and_sync();
                }
            }
        }

        self.flush_disk_buf();
        self.flush_and_sync();
    }

    /// Write one event, or keep it for a later retry when the disk is down.
    fn write_event(&mut self, event: &FileEvent) -> std::io::Result<()> {
        if !self.disk_healthy {
            if self.last_disk_check.elapsed() >= DISK_RETRY_INTERVAL {
                self.flush_disk_buf();
            }
            if !self.disk_healthy {
                self.buffer_event(event);
                return Ok(());
            }
        }

        match self.write_line(event) {
            Ok(()) => {
                self.disk_healthy = true;
                Ok(())
            }
            Err(e) => {
                self.disk_healthy = false;
                self.last_disk_check = Instant::now();
                self.buffer_event(event);
                Err(e)
            }
        }
    }

    /// Append one line. The caller owns the disk-health decision.
    fn write_line(&mut self, event: &FileEvent) -> std::io::Result<()> {
        self.ensure_current_file()?;
        let Some(writer) = self.file.as_mut() else {
            return Err(std::io::Error::other("log file is not open"));
        };
        writeln!(writer, "{}", event.to_jsonl_string())?;
        self.dirty = true;
        Ok(())
    }

    fn buffer_event(&mut self, event: &FileEvent) {
        if self.disk_buf.len() < MAX_BUFFERED_EVENTS {
            self.disk_buf.push_back(event.clone());
        } else {
            self.metrics.add_disk_dropped(1);
        }
        self.metrics
            .set_disk_buffer_events(self.disk_buf.len() as i64);
    }

    /// Keep the open descriptor on the inode the path currently names.
    ///
    /// `logrotate` renames the old file and creates a new one; the descriptor
    /// still points at the renamed inode. Comparing `(dev, ino)` moves the
    /// writer to the new file before the next event. A missing path is left
    /// for `open_log_file` to recreate.
    fn ensure_current_file(&mut self) -> std::io::Result<()> {
        if self.file.is_some() {
            let current = fs::symlink_metadata(&self.log_path)
                .ok()
                .map(|meta| (meta.dev(), meta.ino()));
            if current == self.open_identity {
                return Ok(());
            }
            self.close_file();
        }

        let file = open_log_file(&self.log_path, &self.log_dir)?;
        let meta = file.metadata()?;
        self.open_identity = Some((meta.dev(), meta.ino()));
        self.file = Some(BufWriter::new(file));
        Ok(())
    }

    fn close_file(&mut self) {
        if let Some(mut writer) = self.file.take()
            && let Err(e) = writer.flush()
        {
            warning_log!(
                "flush failed while closing '{}': {}",
                self.log_path.display(),
                e
            );
        }
        self.open_identity = None;
        self.dirty = false;
    }

    /// Flush user-space buffers and persist them once per tick.
    fn flush_and_sync(&mut self) {
        if !self.dirty {
            return;
        }
        let result = match self.file.as_mut() {
            Some(writer) => writer.flush().and_then(|()| writer.get_ref().sync_data()),
            None => {
                self.dirty = false;
                return;
            }
        };
        match result {
            Ok(()) => self.dirty = false,
            Err(e) => {
                // Keep the buffer and retry on the next tick. A transient
                // ENOSPC must not discard events that are still in the
                // BufWriter.
                warning_log!("flush/sync failed for '{}': {}", self.log_path.display(), e);
            }
        }
    }

    /// Retry buffered events in order, stopping at the first failure.
    fn flush_disk_buf(&mut self) {
        while let Some(event) = self.disk_buf.pop_front() {
            if let Err(e) = self.write_line(&event) {
                if self.debug {
                    debug_log!(self.debug, "buffered write still failing: {}", e);
                }
                self.disk_buf.push_front(event);
                break;
            }
        }
        self.disk_healthy = self.disk_buf.is_empty();
        self.last_disk_check = Instant::now();
        self.metrics
            .set_disk_buffer_events(self.disk_buf.len() as i64);
    }
}

/// Open the event stream with create+append.
///
/// `O_NOFOLLOW` refuses a symlink planted at the log path; `O_CLOEXEC` keeps
/// the descriptor out of the privileged factory. The file is chowned to the
/// original user through the descriptor, so a concurrent unlink cannot turn
/// the chown into a path race.
fn open_log_file(log_path: &Path, log_dir: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let file = opts.open(log_path).or_else(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            let _ = fs::create_dir_all(log_dir);
            let _ = crate::common::fid_parser::chown_to_user(log_dir);
            let mut opts = OpenOptions::new();
            opts.create(true)
                .append(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
            opts.open(log_path)
        } else {
            Err(e)
        }
    })?;
    fchown_to_user(&file);
    Ok(file)
}

/// fchown a file descriptor to the original user (SUDO_UID/SUDO_GID).
/// Best-effort: errors are logged but not propagated — the file is still usable.
///
/// # Safety
///
/// This function calls `libc::fchown` to change file ownership. The call is safe
/// because:
/// - The fd is a valid, open file descriptor from `File::open`
/// - `uid` and `gid` are valid u32 values from `resolve_uid_gid()`
/// - The return value is checked; errors are logged but not propagated
/// - Expected errors (EPERM, EOPNOTSUPP, ENOSYS) are silently ignored for
///   compatibility with vfat/exfat/NFS filesystems
fn fchown_to_user(file: &File) {
    let (uid, gid) = crate::common::config::resolve_uid_gid();
    use std::os::fd::AsRawFd;
    let ret = unsafe { libc::fchown(file.as_raw_fd(), uid, gid) };
    if ret != 0 {
        let err = std::io::Error::last_os_error();
        let errno = err.raw_os_error().unwrap_or(0);
        if errno != libc::EPERM && errno != libc::EOPNOTSUPP && errno != libc::ENOSYS {
            warning_log!(
                "fchown failed for log file (fd {}): {}",
                file.as_raw_fd(),
                err
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{EventType, FileEvent};
    use jiff::Timestamp;
    use std::path::PathBuf;

    fn event(path: &str) -> FileEvent {
        let time = Timestamp::now();
        FileEvent {
            time,
            time_unix_us: time.as_microsecond(),
            group: "_global".into(),
            event_type: EventType::Modify,
            path: PathBuf::from(path),
            pid: 1,
            comm: "test".into(),
            cmd: "test".into(),
            user: "test".into(),
            file_size: 0,
            ppid: 0,
            tgid: 1,
            chain: Vec::new(),
            fs_error: None,
        }
    }

    fn writer(dir: &Path) -> EventLogWriter {
        EventLogWriter::new(dir.to_path_buf(), false, MetricsRegistry::new(false))
    }

    #[test]
    fn follows_rename_based_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = writer(dir.path());
        writer.write_event(&event("/old")).unwrap();
        writer.flush_and_sync();

        let rotated = dir.path().join("events.jsonl.1");
        fs::rename(dir.path().join(LOG_FILE_NAME), &rotated).unwrap();

        writer.write_event(&event("/new")).unwrap();
        writer.flush_and_sync();

        let current = fs::read_to_string(dir.path().join(LOG_FILE_NAME)).unwrap();
        assert!(current.contains("\"/new\""), "new file: {current}");
        assert!(!current.contains("\"/old\""), "old event must stay rotated");

        let old = fs::read_to_string(&rotated).unwrap();
        assert!(old.contains("\"/old\""), "rotated file: {old}");
    }

    #[test]
    fn recreates_an_externally_deleted_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = writer(dir.path());
        writer.write_event(&event("/first")).unwrap();
        writer.flush_and_sync();

        fs::remove_file(dir.path().join(LOG_FILE_NAME)).unwrap();
        writer.write_event(&event("/second")).unwrap();
        writer.flush_and_sync();

        let current = fs::read_to_string(dir.path().join(LOG_FILE_NAME)).unwrap();
        assert!(current.contains("\"/second\""), "recreated file: {current}");
    }
}
