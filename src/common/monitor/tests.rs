use super::*;
use crate::common::fid_parser::{DecodedEvent, event_type_to_kernel_flag, mask_to_event_types};
use crate::common::filters::PathOptions;
use crate::common::monitored::PathEntry;
use crate::common::utils::{SizeFilter, SizeOp};
use crate::common::{EventType, FileEvent};
use fanotify_fid::consts::{
    FAN_ACCESS, FAN_CREATE, FAN_DELETE, FAN_EVENT_ON_CHILD, FAN_MARK_ADD, FAN_MODIFY, FAN_ONDIR,
    FAN_RENAME,
};
use fanotify_fid::prelude::*;
use jiff::Timestamp;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

// ---- mask_to_event_types ----

#[test]
fn test_mask_to_event_types_single() {
    let types = mask_to_event_types(FAN_CREATE);
    assert_eq!(types.len(), 1);
    assert_eq!(types[0], EventType::Create);
}

#[test]
fn test_mask_to_event_types_multiple() {
    let mask = FAN_CREATE | FAN_DELETE | FAN_MODIFY;
    let types = mask_to_event_types(mask);
    assert_eq!(types.len(), 3);
    assert!(types.contains(&EventType::Create));
    assert!(types.contains(&EventType::Delete));
    assert!(types.contains(&EventType::Modify));
}

#[test]
fn test_mask_to_event_types_none() {
    let types = mask_to_event_types(0);
    assert!(types.is_empty());
}

#[test]
fn test_mask_to_event_types_all() {
    use fanotify_fid::consts::{
        FAN_ACCESS, FAN_ATTRIB, FAN_CLOSE_NOWRITE, FAN_CLOSE_WRITE, FAN_DELETE_SELF, FAN_FS_ERROR,
        FAN_MOVE_SELF, FAN_MOVED_FROM, FAN_MOVED_TO, FAN_OPEN, FAN_OPEN_EXEC,
    };
    let mask = FAN_ACCESS
        | FAN_MODIFY
        | FAN_CLOSE_WRITE
        | FAN_CLOSE_NOWRITE
        | FAN_OPEN
        | FAN_OPEN_EXEC
        | FAN_ATTRIB
        | FAN_CREATE
        | FAN_DELETE
        | FAN_DELETE_SELF
        | FAN_FS_ERROR
        | FAN_MOVED_FROM
        | FAN_MOVED_TO
        | FAN_MOVE_SELF;
    let types = mask_to_event_types(mask);
    assert_eq!(
        types.len(),
        14,
        "FAN_RENAME is deliberately absent from this mask"
    );
}

#[test]
fn test_mask_to_event_types_rename() {
    // The fused rename event maps to exactly one type and is not spelled
    // MOVED_FROM/MOVED_TO: the kernel emits one form or the other.
    let types = mask_to_event_types(fanotify_fid::consts::FAN_RENAME);
    assert_eq!(types.as_slice(), &[EventType::Rename]);
}

#[test]
fn test_rename_parses_and_round_trips() {
    use std::str::FromStr;
    assert_eq!(EventType::Rename.to_string(), "RENAME");
    assert_eq!(EventType::from_str("rename").unwrap(), EventType::Rename);
    assert_eq!(
        event_type_to_kernel_flag(&EventType::Rename),
        fanotify_fid::consts::FAN_RENAME
    );
    assert!(
        !EventType::ALL.contains(&EventType::Rename),
        "ALL must stay combinable: RENAME conflicts with MOVED_FROM/MOVED_TO"
    );
}

#[test]
fn test_mask_to_event_types_with_flags() {
    let mask = FAN_CREATE | FAN_EVENT_ON_CHILD | FAN_ONDIR;
    let types = mask_to_event_types(mask);
    assert_eq!(types.len(), 1);
    assert_eq!(types[0], EventType::Create);
}

// ---- Monitor tests ----

fn options(
    size_filter: Option<SizeFilter>,
    event_types: Option<Vec<EventType>>,
    recursive: bool,
) -> PathOptions {
    PathOptions {
        size_filter,
        event_types,
        recursive,
        cmd: None,
        max_depth: None,
    }
}

fn make_monitor(
    paths: Vec<&str>,
    size_filter: Option<SizeFilter>,
    event_types: Option<Vec<EventType>>,
    recursive: bool,
) -> Monitor {
    Monitor::new(MonitorConfig {
        paths_and_options: paths
            .into_iter()
            .map(|p| {
                (
                    PathBuf::from(p),
                    options(size_filter, event_types.clone(), recursive),
                )
            })
            .collect(),
        ..MonitorConfig::default_for_test()
    })
    .unwrap()
}

#[test]
fn mark_masks_are_computed_per_path() {
    let narrow = PathOptions {
        event_types: Some(vec![EventType::CloseWrite]),
        recursive: true,
        ..PathOptions::default()
    };
    let wide = PathOptions {
        event_types: Some(vec![EventType::Access]),
        recursive: true,
        ..PathOptions::default()
    };
    let monitor = Monitor::new(MonitorConfig {
        paths_and_options: vec![
            (PathBuf::from("/tmp/narrow"), narrow),
            (PathBuf::from("/tmp/wide"), wide),
        ],
        ..MonitorConfig::default_for_test()
    })
    .unwrap();

    let narrow_mask = monitor.mark_mask_for_path(Path::new("/tmp/narrow"));
    let wide_mask = monitor.mark_mask_for_path(Path::new("/tmp/wide"));

    assert!(
        narrow_mask & FAN_ACCESS == 0,
        "a narrow path must not inherit another path's ACCESS bit"
    );
    assert!(wide_mask & FAN_ACCESS != 0);
    assert_ne!(narrow_mask, wide_mask);
}

#[test]
fn mask_for_a_nested_inode_unions_every_owner() {
    use crate::common::fid_parser::{FsGroup, mark_mask_from_options};
    use std::os::fd::OwnedFd;

    let mut monitor = Monitor::new(MonitorConfig {
        ..MonitorConfig::default_for_test()
    })
    .unwrap();
    let root = PathBuf::from("/watched");
    let child = root.join("child");
    let root_opts = PathOptions {
        recursive: true,
        ..PathOptions::default()
    };
    let child_opts = PathOptions {
        event_types: Some(vec![EventType::Access]),
        recursive: false,
        ..PathOptions::default()
    };
    monitor.paths = vec![root.clone(), child.clone()];
    monitor.canonical_paths = monitor.paths.clone();
    monitor.monitored_entries = vec![
        (root.clone(), root_opts.clone()),
        (child.clone(), child_opts.clone()),
    ];
    let dev_null: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
    let key = monitor.fanotify.groups.insert(FsGroup {
        dev_id: 1,
        fan_fd: dev_null,
        ref_count: 2,
    });
    monitor.fanotify.path_to_group.insert(root.clone(), key);
    monitor.fanotify.path_to_group.insert(child.clone(), key);

    let both = monitor.mask_for_inode(&monitor.monitored_entries, &child, key);
    assert_eq!(
        both,
        mark_mask_from_options(&root_opts) | mark_mask_from_options(&child_opts),
        "the nested inode carries the ancestor's walk and the explicit entry"
    );

    let ancestor_only = monitor.mask_for_inode(&[(root.clone(), root_opts.clone())], &child, key);
    assert_eq!(ancestor_only, mark_mask_from_options(&root_opts));
    assert_ne!(
        both, ancestor_only,
        "the explicit entry contributes its own bits"
    );
}

#[test]
fn remove_global_matches_the_internal_none_group() {
    use crate::common::fid_parser::FsGroup;
    use std::os::fd::OwnedFd;

    let mut monitor = Monitor::new(MonitorConfig {
        ..MonitorConfig::default_for_test()
    })
    .unwrap();
    let path = PathBuf::from("/watched-not-existing");
    monitor.paths = vec![path.clone()];
    monitor.canonical_paths = monitor.paths.clone();
    // A global entry has `cmd: None`; the CLI spells it `_global`.
    monitor.monitored_entries = vec![(path.clone(), PathOptions::default())];
    let dev_null: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
    let key = monitor.fanotify.groups.insert(FsGroup {
        dev_id: 1,
        fan_fd: dev_null,
        ref_count: 1,
    });
    monitor.fanotify.path_to_group.insert(path.clone(), key);

    monitor
        .remove_path(&path, Some(crate::common::monitored::CMD_GLOBAL))
        .expect("remove the global entry");

    assert!(monitor.monitored_entries.is_empty());
    assert!(monitor.paths.is_empty());
}

#[test]
fn entry_scope_enforces_max_depth_relative_to_its_root() {
    let opts = PathOptions {
        recursive: true,
        max_depth: Some(1),
        ..PathOptions::default()
    };
    let monitor = Monitor::new(MonitorConfig {
        paths_and_options: vec![(PathBuf::from("/tmp/root"), opts)],
        ..MonitorConfig::default_for_test()
    })
    .unwrap();
    let opts = monitor.first_opt_for_path(Path::new("/tmp/root")).unwrap();

    assert!(monitor.is_path_in_scope_for_entry(
        Path::new("/tmp/root"),
        Path::new("/tmp/root"),
        opts
    ));
    assert!(monitor.is_path_in_scope_for_entry(
        Path::new("/tmp/root/a"),
        Path::new("/tmp/root"),
        opts
    ));
    assert!(!monitor.is_path_in_scope_for_entry(
        Path::new("/tmp/root/a/b"),
        Path::new("/tmp/root"),
        opts
    ));
}

#[test]
fn test_should_output_no_filters() {
    let m = make_monitor(vec!["/tmp"], None, None, false);
    let event = make_event("/tmp/test.txt", EventType::Create, 1000, 1024);
    assert!(m.should_output(&event));
}

#[test]
fn test_should_output_type_filter_match() {
    let m = make_monitor(
        vec!["/tmp"],
        None,
        Some(vec![EventType::Create, EventType::Delete]),
        false,
    );
    assert!(m.should_output(&make_event("/tmp/a", EventType::Create, 1, 0)));
    assert!(m.should_output(&make_event("/tmp/a", EventType::Delete, 1, 0)));
    assert!(!m.should_output(&make_event("/tmp/a", EventType::Modify, 1, 0)));
}

#[test]
fn test_should_output_size_filter() {
    let m = make_monitor(
        vec!["/tmp"],
        Some(SizeFilter::new(SizeOp::Ge, 1000)),
        None,
        false,
    );
    assert!(m.should_output(&make_event("/tmp/a", EventType::Create, 1, 2000)));
    assert!(!m.should_output(&make_event("/tmp/a", EventType::Create, 1, 500)));
}

#[test]
fn test_should_output_combined_filters() {
    let m = make_monitor(
        vec!["/tmp"],
        Some(SizeFilter::new(SizeOp::Ge, 100)),
        Some(vec![EventType::Create]),
        false,
    );
    assert!(m.should_output(&make_event("/tmp/data", EventType::Create, 1, 200)));
    assert!(!m.should_output(&make_event("/tmp/data", EventType::Delete, 1, 200)));
    assert!(!m.should_output(&make_event("/tmp/data", EventType::Create, 1, 50)));
}

#[test]
fn test_is_path_in_scope_recursive() {
    let m = make_monitor(vec!["/tmp"], None, None, true);
    assert!(m.is_path_in_scope(Path::new("/tmp")));
    assert!(m.is_path_in_scope(Path::new("/tmp/sub")));
    assert!(m.is_path_in_scope(Path::new("/tmp/sub/deep/file.txt")));
    assert!(!m.is_path_in_scope(Path::new("/var/log")));
    assert!(!m.is_path_in_scope(Path::new("/tmpfile")));
}

#[test]
fn test_is_path_in_scope_non_recursive() {
    let m = make_monitor(vec!["/tmp"], None, None, false);
    assert!(m.is_path_in_scope(Path::new("/tmp")));
    assert!(m.is_path_in_scope(Path::new("/tmp/file.txt")));
    assert!(!m.is_path_in_scope(Path::new("/tmp/sub/file.txt")));
    assert!(!m.is_path_in_scope(Path::new("/var/log")));
}

#[test]
fn test_is_path_in_scope_multiple_paths() {
    let m = make_monitor(vec!["/tmp", "/var/log"], None, None, true);
    assert!(m.is_path_in_scope(Path::new("/tmp/file")));
    assert!(m.is_path_in_scope(Path::new("/var/log/syslog")));
    assert!(!m.is_path_in_scope(Path::new("/etc/passwd")));
}

#[test]
fn test_file_size_cache_eviction() {
    use lru::LruCache;
    use std::num::NonZeroUsize;

    let mut cache = LruCache::new(NonZeroUsize::new(3).unwrap());

    cache.put(PathBuf::from("/a"), 100);
    cache.put(PathBuf::from("/b"), 200);
    cache.put(PathBuf::from("/c"), 300);
    assert_eq!(cache.len(), 3);

    cache.put(PathBuf::from("/d"), 400);
    assert_eq!(cache.len(), 3);
    assert!(cache.get(&PathBuf::from("/a")).is_none());
    assert_eq!(cache.get(&PathBuf::from("/b")), Some(&200));
    assert_eq!(cache.get(&PathBuf::from("/d")), Some(&400));

    cache.get(&PathBuf::from("/b"));
    cache.put(PathBuf::from("/e"), 500);
    assert!(cache.get(&PathBuf::from("/c")).is_none());
    assert_eq!(cache.get(&PathBuf::from("/b")), Some(&200));
}

#[test]
fn test_reject_cmd_fsmon_at_startup() {
    let opts = PathOptions {
        size_filter: None,
        event_types: None,
        recursive: true,
        cmd: Some("fsmon".to_string()),
        max_depth: None,
    };
    let result = Monitor::new(MonitorConfig {
        paths_and_options: vec![(PathBuf::from("/tmp"), opts)],
        ..MonitorConfig::default_for_test()
    });
    assert!(result.is_err(), "Monitor::new() should reject cmd=fsmon");
    let err = result.err().unwrap().to_string();
    assert!(
        err.contains("Cannot monitor 'fsmon' process"),
        "Error should mention fsmon rejection, got: {}",
        err
    );
}

#[test]
fn test_monitor_buffer_size_validation() {
    let opts = options(None, None, false);

    let result = Monitor::new(MonitorConfig {
        paths_and_options: vec![(PathBuf::from("/tmp"), opts.clone())],
        buffer_size: Some(1024),
        ..MonitorConfig::default_for_test()
    });
    assert!(result.is_err());
    assert!(result.err().unwrap().to_string().contains("at least 4096"));

    let result = Monitor::new(MonitorConfig {
        paths_and_options: vec![(PathBuf::from("/tmp"), opts.clone())],
        buffer_size: Some(2 * 1024 * 1024),
        ..MonitorConfig::default_for_test()
    });
    assert!(result.is_err());
    assert!(result.err().unwrap().to_string().contains("not exceed"));

    let result = Monitor::new(MonitorConfig {
        paths_and_options: vec![(PathBuf::from("/tmp"), opts.clone())],
        buffer_size: Some(65536),
        ..MonitorConfig::default_for_test()
    });
    assert!(result.is_ok());
}

#[test]
fn test_add_path_and_remove_path() {
    let mut m = Monitor::new(MonitorConfig {
        ..MonitorConfig::default_for_test()
    })
    .unwrap();

    let entry = PathEntry {
        cmd: None,
        path: PathBuf::from("/tmp/test_add"),
        recursive: Some(true),
        types: None,
        size: None,
        max_depth: None,
        symlink_target: None,
    };

    // add_path on non-existent path → goes to pending_paths
    let result = m.add_path(&entry);
    assert!(result.is_ok());
    assert!(
        m.inotify_state
            .pending_paths
            .iter()
            .any(|(p, _)| p == Path::new("/tmp/test_add"))
    );
    assert!(!m.paths.contains(&PathBuf::from("/tmp/test_add")));

    // remove_path on non-existent path (not in options)
    let result = m.remove_path(Path::new("/nonexistent"), None);
    assert!(result.is_err());
}

// ---- DELETE_SELF canonical root ordering test ----

#[test]
fn test_delete_self_canonical_root_is_recorded() {
    let mut m = Monitor::new(MonitorConfig {
        paths_and_options: vec![(
            std::path::PathBuf::from("/tmp/fsmon_test_delete_self"),
            PathOptions {
                size_filter: None,
                event_types: None,
                recursive: true,
                cmd: None,
                max_depth: None,
            },
        )],
        ..MonitorConfig::default_for_test()
    })
    .unwrap();

    // simulate what run() does: canonicalize the path
    m.canonical_paths = vec![std::path::PathBuf::from("/tmp/fsmon_test_delete_self")];

    // Synthetic decoded DELETE_SELF for the canonical root.  The reader is what
    // resolves a path; a decoded event always carries one.
    let event = DecodedEvent {
        mask: fanotify_fid::consts::FAN_DELETE_SELF,
        pid: 1234,
        path: std::path::PathBuf::from("/tmp/fsmon_test_delete_self"),
        rename: None,
        fs_error: None,
        unparsed: 0,
        read_at_ns: 0,
    };

    let pending = m.process_event_batch(vec![event]);

    // DELETE_SELF event should be recorded (not silently dropped)
    assert!(
        pending
            .iter()
            .any(|pe| pe.event.event_type == crate::common::EventType::DeleteSelf),
        "DELETE_SELF for canonical root should be recorded"
    );

    // Path should be moved to pending_paths after cleanup
    assert!(
        m.inotify_state
            .pending_paths
            .iter()
            .any(|(p, _)| p == &std::path::PathBuf::from("/tmp/fsmon_test_delete_self")),
        "canonical root should move to pending_paths after DELETE_SELF"
    );

    // Path should be removed from active monitoring
    assert!(
        !m.monitored_entries
            .iter()
            .any(|(p, _)| p == &std::path::PathBuf::from("/tmp/fsmon_test_delete_self")),
        "canonical root should be removed from monitored_entries"
    );
}

fn make_event(path: &str, event_type: EventType, pid: u32, size: u64) -> FileEvent {
    FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type,
        path: PathBuf::from(path),
        pid,
        comm: "test_cmd".to_string(),
        cmd: "test".to_string(),
        user: "root".to_string(),
        file_size: size,
        ppid: 0,
        tgid: 0,
        chain: Vec::new(),
        fs_error: None,
    }
}

// ---- Live fanotify tests ----
//
// These place inode marks, the only anchor fsmon uses in production, so a
// `FAN_REPORT_FID` group needs no `CAP_SYS_ADMIN`.  They stay ignored because a
// plain `cargo test` may run where fanotify is unavailable (a container with the
// syscall filtered, or a kernel without FID support); CI runs them explicitly
// with `--ignored`.

#[test]
#[ignore = "live fanotify; CI runs it with --ignored"]
fn test_fanotify_init() {
    let fan = Fanotify::new(
        FAN_CLOEXEC
            | FAN_NONBLOCK
            | FAN_CLASS_NOTIF
            | FAN_REPORT_FID
            | FAN_REPORT_DIR_FID
            | FAN_REPORT_NAME,
    );
    assert!(
        fan.is_ok(),
        "a FAN_REPORT_FID group should need no CAP_SYS_ADMIN"
    );
}

#[test]
#[ignore = "live fanotify; CI runs it with --ignored"]
fn test_fanotify_mark_directory() {
    let test_dir = std::env::temp_dir().join("fsmon_test_mark");
    std::fs::create_dir_all(&test_dir).unwrap();

    let fan = Fanotify::new(
        FAN_CLOEXEC
            | FAN_NONBLOCK
            | FAN_CLASS_NOTIF
            | FAN_REPORT_FID
            | FAN_REPORT_DIR_FID
            | FAN_REPORT_NAME,
    )
    .unwrap();

    let mask = FAN_CREATE | FAN_DELETE | FAN_CLOSE_WRITE;
    // The path form, anchored at the working directory.  FAN_MARK_ADD without
    // a mount or filesystem flag is the inode mark production uses.
    let result = fan.mark(FAN_MARK_ADD, mask, &test_dir);
    assert!(
        result.is_ok(),
        "fanotify_mark should succeed on an existing directory"
    );

    // The descriptor form: the third way to name the object, resolving no path.
    let dir_fd = std::fs::File::open(&test_dir).unwrap();
    let result = fan.mark_fd(&dir_fd, FAN_MARK_ADD, mask);
    assert!(
        result.is_ok(),
        "mark_fd should succeed on an open directory"
    );

    drop(fan);
    let _ = std::fs::remove_dir_all(&test_dir);
}

#[test]
#[ignore = "live fanotify; CI runs it with --ignored"]
fn test_fanotify_mark_nonexistent_path() {
    let fan = Fanotify::new(
        FAN_CLOEXEC
            | FAN_NONBLOCK
            | FAN_CLASS_NOTIF
            | FAN_REPORT_FID
            | FAN_REPORT_DIR_FID
            | FAN_REPORT_NAME,
    )
    .unwrap();

    // An inode mark on a path that does not exist: no anchor privilege is
    // involved, so the failure really is the missing path.
    let result = fan.mark(
        FAN_MARK_ADD,
        FAN_CREATE,
        Path::new("/nonexistent_path_12345"),
    );
    assert!(
        result.is_err(),
        "fanotify_mark should fail on nonexistent path"
    );

    drop(fan);
}

#[test]
fn test_fanotify_mark_null_byte_path_no_root() {
    let mask = FAN_CREATE | FAN_DELETE;
    let bad_path = Path::new("/tmp/ok\0evil");
    // Any descriptor will do for the *group* here: a path that cannot be a
    // path is refused before the kernel is asked.  The reader's own
    // `from_fd`-based adoption is what the reader task exercises.
    let dev_null = std::fs::File::open("/dev/null").expect("/dev/null must exist on Linux");
    let any_fd: std::os::fd::OwnedFd = dev_null.into();
    // SAFETY: the descriptor is never handed to the kernel — the NUL in the
    // path is refused first — so its kind does not matter for this test.
    let fan = unsafe { Fanotify::from_fd(any_fd) };
    let result = fan.mark(FAN_MARK_ADD, mask, bad_path);

    match result {
        Err(FanotifyError::Mark(code)) => {
            assert_eq!(
                code,
                libc::EINVAL,
                "null byte path should return EINVAL, got errno={}",
                code
            );
        }
        other => panic!("expected Err(Mark(EINVAL)), got {:?}", other),
    }
}

#[test]
#[ignore = "live fanotify; CI runs it with --ignored"]
fn test_monitor_run_captures_events() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let test_dir = dir.path().to_path_buf();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let counter = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();

    let counter_task = counter.clone();
    let stop_task = stop.clone();
    let test_dir_task = test_dir.clone();

    let handle = rt.spawn(async move {
        let fan = Fanotify::new(
            FAN_CLOEXEC
                | FAN_NONBLOCK
                | FAN_CLASS_NOTIF
                | FAN_REPORT_FID
                | FAN_REPORT_DIR_FID
                | FAN_REPORT_NAME,
        )
        .unwrap();

        let mask = FAN_CREATE | FAN_CLOSE_WRITE | FAN_EVENT_ON_CHILD | FAN_ONDIR;
        fan.mark(FAN_MARK_ADD, mask, &test_dir_task).unwrap();

        // The group is live before the writer starts, so no event can be
        // created in the window between spawn and mark.
        let _ = ready_tx.send(());

        // No directory in the cache, so there is nothing to resolve and this
        // counts what the reader produced, not what it could place.
        let store = NoCache;
        let mounts = Mounts::new();
        let resolver = PathResolver::new(&store, &mounts);

        let mut buf = vec![0u8; 4096];
        while !stop_task.load(Ordering::Relaxed) {
            let mut events = match fan.read_events(&mut buf) {
                Ok(events) => events,
                // An empty queue is not a failure.
                Err(err) if err.is_would_block() => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    continue;
                }
                Err(err) => panic!("read_events failed: {err}"),
            };
            let _ = resolver.resolve_events(&mut events);
            if !events.is_empty() {
                counter_task.fetch_add(events.len(), Ordering::SeqCst);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the fanotify group should be marked before the writer starts");

    for i in 0..3 {
        std::fs::write(
            test_dir.join(format!("test_{i}.txt")),
            format!("content {i}\n"),
        )
        .unwrap();
    }

    // A loaded CI runner may take longer than the old fixed 200 ms window.
    let deadline = Instant::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    stop.store(true, Ordering::Relaxed);
    rt.block_on(handle).unwrap();

    let events_captured = counter.load(Ordering::SeqCst);
    assert!(
        events_captured > 0,
        "should capture at least some events, got {events_captured}"
    );
}

// ---- Subscribe tests ----

#[tokio::test]
async fn test_subscriber_task_receives_events() {
    use crate::common::ChainLink;
    let (tx, mut rx) = tokio::sync::broadcast::channel(64);
    let mut rx2 = tx.subscribe();
    let event = FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type: EventType::Create,
        path: PathBuf::from("/tmp/test.txt"),
        pid: 1234,
        comm: "test_cmd".to_string(),
        cmd: "test-cmd".to_string(),
        user: "root".to_string(),
        file_size: 100,
        ppid: 0,
        tgid: 0,
        chain: vec![
            ChainLink {
                pid: 100,
                comm: "bash".into(),
                cmd: "bash".into(),
                user: "root".into(),
            },
            ChainLink {
                pid: 200,
                comm: "test-cmd".into(),
                cmd: "test-cmd".into(),
                user: "root".into(),
            },
        ],
        fs_error: None,
    };
    tx.send(event.clone()).unwrap();

    let received1 = rx.recv().await.unwrap();
    let received2 = rx2.recv().await.unwrap();
    assert_eq!(received1.path, PathBuf::from("/tmp/test.txt"));
    assert_eq!(received2.path, PathBuf::from("/tmp/test.txt"));
}

#[tokio::test]
async fn test_subscriber_task_filters_by_type() {
    let allowed = [EventType::Delete, EventType::CloseWrite];

    let create_event = FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type: EventType::Create,
        path: PathBuf::from("/tmp/ignored.txt"),
        pid: 1,
        comm: "test_cmd".to_string(),
        cmd: "test".to_string(),
        user: "root".to_string(),
        file_size: 0,
        ppid: 0,
        tgid: 0,
        chain: Vec::new(),
        fs_error: None,
    };
    assert!(!allowed.contains(&create_event.event_type));

    let delete_event = FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type: EventType::Delete,
        path: PathBuf::from("/tmp/deleted.txt"),
        pid: 2,
        comm: "test_cmd".to_string(),
        cmd: "test".to_string(),
        user: "root".to_string(),
        file_size: 0,
        ppid: 0,
        tgid: 0,
        chain: Vec::new(),
        fs_error: None,
    };
    assert!(allowed.contains(&delete_event.event_type));
}

#[tokio::test]
async fn test_subscriber_task_handles_lagged() {
    let (tx, mut rx) = tokio::sync::broadcast::channel(4);

    for i in 0..10 {
        let _ = tx.send(FileEvent {
            time: Timestamp::now(),
            time_unix_us: 0,
            group: "_global".into(),
            event_type: EventType::Create,
            path: PathBuf::from(format!("/tmp/batch_{}.txt", i)),
            pid: 100 + i as u32,
            comm: "test_cmd".to_string(),
            cmd: "test".to_string(),
            user: "root".to_string(),
            file_size: i as u64,
            ppid: 0,
            tgid: 0,
            chain: Vec::new(),
            fs_error: None,
        });
    }

    let result = rx.recv().await;
    match result {
        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
            assert!(n > 0, "should lag with >0 dropped events, got {}", n);
        }
        Ok(event) => {
            assert!(
                event.file_size >= 6,
                "should be a recent event, got file_size={}",
                event.file_size
            );
        }
        Err(e) => panic!("unexpected error: {:?}", e),
    }
}

// ---- FileEvent.comm and chain format tests ----

#[test]
fn test_file_event_comm_field() {
    let event = FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type: EventType::Create,
        path: PathBuf::from("/tmp/test.txt"),
        pid: 1234,
        comm: "touch".to_string(),
        cmd: "touch /tmp/test.txt".to_string(),
        user: "root".to_string(),
        file_size: 0,
        ppid: 100,
        tgid: 1234,
        chain: Vec::new(),
        fs_error: None,
    };

    assert_eq!(event.comm, "touch");
    assert_eq!(event.cmd, "touch /tmp/test.txt");
    // comm != cmd
    assert_ne!(event.comm, event.cmd);
}

#[test]
fn test_file_event_chain_as_vec() {
    use crate::common::ChainLink;
    let event = FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type: EventType::Create,
        path: PathBuf::from("/tmp/test.txt"),
        pid: 1234,
        comm: "touch".to_string(),
        cmd: "touch /tmp/test.txt".to_string(),
        user: "root".to_string(),
        file_size: 0,
        ppid: 100,
        tgid: 1234,
        chain: vec![
            ChainLink {
                pid: 1234,
                comm: "touch".into(),
                cmd: "touch /tmp/test.txt".into(),
                user: "root".into(),
            },
            ChainLink {
                pid: 100,
                comm: "bash".into(),
                cmd: "bash -l".into(),
                user: "root".into(),
            },
        ],
        fs_error: None,
    };

    assert_eq!(event.chain.len(), 2);
    assert_eq!(event.chain[0].comm, "touch");
    assert_eq!(event.chain[1].comm, "bash");
}

#[test]
fn test_file_event_json_serialization() {
    use crate::common::ChainLink;
    let event = FileEvent {
        time: Timestamp::now(),
        time_unix_us: 0,
        group: "_global".into(),
        event_type: EventType::Create,
        path: PathBuf::from("/tmp/test.txt"),
        pid: 1234,
        comm: "touch".to_string(),
        cmd: "touch /tmp/test.txt".to_string(),
        user: "root".to_string(),
        file_size: 0,
        ppid: 100,
        tgid: 1234,
        chain: vec![ChainLink {
            pid: 1234,
            comm: "touch".into(),
            cmd: "touch /tmp/test.txt".into(),
            user: "root".into(),
        }],
        fs_error: None,
    };

    let json = event.to_jsonl_string();
    // Should contain comm field
    assert!(json.contains("\"comm\":\"touch\""));
    // Should contain chain as JSON array (not escaped string)
    assert!(json.contains("\"chain\":[{"));
    // Should NOT have escaped quotes in chain
    assert!(!json.contains("\\\""));

    // Round-trip
    let parsed = FileEvent::from_jsonl_str(&json).unwrap();
    assert_eq!(parsed.comm, "touch");
    assert_eq!(parsed.cmd, "touch /tmp/test.txt");
    assert_eq!(parsed.chain.len(), 1);
    assert_eq!(parsed.chain[0].comm, "touch");
}

#[test]
fn chain_is_rebuilt_after_a_late_fork() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, HistoryPolicy, IdentityEvidence, LifecycleEvent,
        ProcessMetadata, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());

    let meta = |cursor| EventMeta {
        src,
        epoch: 0,
        timestamp: None,
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    tracker.apply(&LifecycleEvent::Spawn {
        meta: meta(1),
        child_tid: Tid(1),
        child_tgid: Tgid(1),
        parent_tid: Tid(0),
        parent_tgid: Tgid(0),
        evidence: IdentityEvidence::Weak,
    });
    let root = tracker.current(Tgid(1)).expect("root");
    tracker.enrich(
        root,
        Some(ProcessMetadata {
            comm: Some("init".into()),
            uid: Some(0),
        }),
    );

    // The fork that the first drain missed; it is applied before the patch.
    tracker.apply(&LifecycleEvent::Spawn {
        meta: meta(2),
        child_tid: Tid(100),
        child_tgid: Tgid(100),
        parent_tid: Tid(1),
        parent_tgid: Tgid(1),
        evidence: IdentityEvidence::Weak,
    });
    let child = tracker.current(Tgid(100)).expect("child");
    tracker.enrich(
        child,
        Some(ProcessMetadata {
            comm: Some("touch".into()),
            uid: Some(0),
        }),
    );

    let chain_key = tracker.current(Tgid(100));
    let mut monitor = make_monitor(vec!["/tmp"], None, None, false);
    monitor.proc.tracker = Some(tracker);

    let mut pending = vec![PendingEvent {
        event: make_event("/tmp/late", EventType::Modify, 100, 0),
        pid: 100,
        chain_enabled: true,
        chain_key,
        read_at_ns: 0,
    }];
    monitor.patch_pending_events(&mut pending);

    let comms: Vec<_> = pending[0]
        .event
        .chain
        .iter()
        .map(|link| link.comm.as_str())
        .collect();
    assert_eq!(comms, vec!["touch", "init"]);
}

#[test]
fn chain_survives_an_exit_between_the_drains() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, ExitScope, HistoryPolicy, IdentityEvidence,
        LifecycleEvent, ProcessMetadata, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());
    let meta = |cursor| EventMeta {
        src,
        epoch: 0,
        timestamp: None,
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    for (cursor, child, parent, comm) in [(1, 1, 0, "init"), (2, 100, 1, "short-lived")] {
        tracker.apply(&LifecycleEvent::Spawn {
            meta: meta(cursor),
            child_tid: Tid(child),
            child_tgid: Tgid(child),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Weak,
        });
        if let Some(key) = tracker.current(Tgid(child)) {
            tracker.enrich(
                key,
                Some(ProcessMetadata {
                    comm: Some(comm.into()),
                    uid: Some(0),
                }),
            );
        }
    }

    // The batch-time chain is captured before the exit is drained.
    let batch_chain = crate::common::utils::build_chain(
        &tracker,
        &crate::common::attribution::AttributionStore::default(),
        100,
        0,
    );
    let chain_key = tracker.current(Tgid(100));
    assert_eq!(batch_chain.len(), 2);

    tracker.apply(&LifecycleEvent::Exit {
        meta: meta(3),
        tid: Tid(100),
        tgid: Tgid(100),
        scope: ExitScope::Task,
    });

    let mut monitor = make_monitor(vec!["/tmp"], None, None, false);
    monitor.proc.tracker = Some(tracker);
    let mut event = make_event("/tmp/short-lived", EventType::Modify, 100, 0);
    event.chain = batch_chain;
    let mut pending = vec![PendingEvent {
        event,
        pid: 100,
        chain_enabled: true,
        chain_key,
        read_at_ns: 0,
    }];
    monitor.patch_pending_events(&mut pending);

    let comms: Vec<_> = pending[0]
        .event
        .chain
        .iter()
        .map(|link| link.comm.as_str())
        .collect();
    assert_eq!(
        comms,
        vec!["short-lived", "init"],
        "an exited process keeps the chain built at batch time"
    );
}

#[test]
fn chain_keeps_a_retired_ancestor_from_the_attribution_store() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, ExitScope, HistoryPolicy, IdentityEvidence,
        LifecycleEvent, ProcessMetadata, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());
    let meta = |cursor: u64, ts: u64| EventMeta {
        src,
        epoch: 0,
        timestamp: Some(ts),
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    for (cursor, ts, child, parent) in [(1, 10, 1, 0), (2, 11, 100, 1), (3, 12, 200, 100)] {
        tracker.apply(&LifecycleEvent::Spawn {
            meta: meta(cursor, ts),
            child_tid: Tid(child),
            child_tgid: Tgid(child),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Weak,
        });
    }
    for (tgid, comm) in [(1, "init"), (100, "parent"), (200, "child")] {
        let key = tracker.current(Tgid(tgid)).expect("spawned process");
        tracker.enrich(
            key,
            Some(ProcessMetadata {
                comm: Some(comm.into()),
                uid: Some(0),
            }),
        );
    }

    let mut attribution = crate::common::attribution::AttributionStore::default();
    attribution.seed(&tracker);
    let parent_key = tracker.current(Tgid(100)).expect("parent");
    tracker.apply(&LifecycleEvent::Exit {
        meta: meta(4, 13),
        tid: Tid(100),
        tgid: Tgid(100),
        scope: ExitScope::Process,
    });
    attribution.retire(parent_key);

    let chain = crate::common::utils::build_chain(&tracker, &attribution, 200, 0);
    let pids: Vec<u32> = chain.iter().map(|link| link.pid).collect();
    let comms: Vec<&str> = chain.iter().map(|link| link.comm.as_str()).collect();
    assert_eq!(pids, vec![200, 100, 1]);
    assert_eq!(comms, vec!["child", "parent", "init"]);
}

#[test]
fn event_fields_use_the_retired_snapshot() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, ExitScope, HistoryPolicy, IdentityEvidence,
        LifecycleEvent, ProcessMetadata, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    const GONE: u32 = 8_000_000;

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());
    let meta = |cursor: u64, ts: u64| EventMeta {
        src,
        epoch: 0,
        timestamp: Some(ts),
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    for (cursor, ts, child, parent) in [(1, 10, 1, 0), (2, 11, GONE, 1)] {
        tracker.apply(&LifecycleEvent::Spawn {
            meta: meta(cursor, ts),
            child_tid: Tid(child),
            child_tgid: Tgid(child),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Weak,
        });
    }
    let key = tracker.current(Tgid(GONE)).expect("spawned process");
    tracker.enrich(
        key,
        Some(ProcessMetadata {
            comm: Some("short-lived".into()),
            uid: Some(0),
        }),
    );

    let mut attribution = crate::common::attribution::AttributionStore::default();
    attribution.seed(&tracker);
    attribution.observe_proc(key, "short-lived", "short-lived --flag", "alice");
    tracker.apply(&LifecycleEvent::Exit {
        meta: meta(3, 12),
        tid: Tid(GONE),
        tgid: Tgid(GONE),
        scope: ExitScope::Process,
    });
    attribution.retire(key);

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("seen");
    std::fs::write(&file, b"x").expect("write file");
    let info = crate::common::utils::get_proc_info(Some(&tracker), &attribution, GONE, &file, 0);

    assert_eq!(info.comm, "short-lived");
    assert_eq!(info.cmd, "short-lived --flag");
    assert_eq!(info.user, "root", "the snapshot's user survives retirement");
    assert_eq!(info.tgid, GONE);
    assert_eq!(info.ppid, 1, "the retired generation keeps its parent edge");
}

#[test]
fn chain_uses_the_current_generation_after_pid_reuse() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, ExitScope, HistoryPolicy, IdentityEvidence,
        LifecycleEvent, ProcessMetadata, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());
    let meta = |cursor| EventMeta {
        src,
        epoch: 0,
        timestamp: None,
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    let spawn = |tracker: &mut ProcessTracker, cursor, child, parent, comm: &str| {
        tracker.apply(&LifecycleEvent::Spawn {
            meta: meta(cursor),
            child_tid: Tid(child),
            child_tgid: Tgid(child),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Weak,
        });
        if let Some(key) = tracker.current(Tgid(child)) {
            tracker.enrich(
                key,
                Some(ProcessMetadata {
                    comm: Some(comm.into()),
                    uid: Some(0),
                }),
            );
        }
    };

    spawn(&mut tracker, 1, 1, 0, "init-a");
    spawn(&mut tracker, 2, 2, 0, "init-b");
    spawn(&mut tracker, 3, 100, 1, "old-child");
    tracker.apply(&LifecycleEvent::Exit {
        meta: meta(4),
        tid: Tid(100),
        tgid: Tgid(100),
        scope: ExitScope::Task,
    });
    spawn(&mut tracker, 5, 100, 2, "new-child");

    let mut monitor = make_monitor(vec!["/tmp"], None, None, false);
    monitor.proc.tracker = Some(tracker);
    let mut pending = vec![PendingEvent {
        event: make_event("/tmp/reused", EventType::Modify, 100, 0),
        pid: 100,
        chain_enabled: true,
        chain_key: None,
        read_at_ns: 0,
    }];
    monitor.patch_pending_events(&mut pending);

    let comms: Vec<_> = pending[0]
        .event
        .chain
        .iter()
        .map(|link| link.comm.as_str())
        .collect();
    assert_eq!(
        comms,
        vec!["new-child", "init-b"],
        "a reused pid must not inherit the old parent"
    );
}

#[test]
fn chain_keeps_the_old_generation_when_pid_reuse_precedes_patch() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, ExitScope, HistoryPolicy, IdentityEvidence,
        LifecycleEvent, ProcessMetadata, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());
    let meta = |cursor| EventMeta {
        src,
        epoch: 0,
        timestamp: None,
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    let spawn = |tracker: &mut ProcessTracker, cursor, child, parent, comm: &str| {
        tracker.apply(&LifecycleEvent::Spawn {
            meta: meta(cursor),
            child_tid: Tid(child),
            child_tgid: Tgid(child),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Weak,
        });
        if let Some(key) = tracker.current(Tgid(child)) {
            tracker.enrich(
                key,
                Some(ProcessMetadata {
                    comm: Some(comm.into()),
                    uid: Some(0),
                }),
            );
        }
    };

    spawn(&mut tracker, 1, 1, 0, "init-a");
    spawn(&mut tracker, 2, 2, 0, "init-b");
    spawn(&mut tracker, 3, 100, 1, "old-child");
    let old_key = tracker.current(Tgid(100));
    let old_chain = crate::common::utils::build_chain(
        &tracker,
        &crate::common::attribution::AttributionStore::default(),
        100,
        0,
    );
    tracker.apply(&LifecycleEvent::Exit {
        meta: meta(4),
        tid: Tid(100),
        tgid: Tgid(100),
        scope: ExitScope::Task,
    });
    spawn(&mut tracker, 5, 100, 2, "new-child");

    let mut monitor = make_monitor(vec!["/tmp"], None, None, false);
    monitor.proc.tracker = Some(tracker);
    let mut event = make_event("/tmp/old-generation", EventType::Modify, 100, 0);
    event.chain = old_chain;
    let mut pending = vec![PendingEvent {
        event,
        pid: 100,
        chain_enabled: true,
        chain_key: old_key,
        read_at_ns: 0,
    }];
    monitor.patch_pending_events(&mut pending);

    let comms: Vec<_> = pending[0]
        .event
        .chain
        .iter()
        .map(|link| link.comm.as_str())
        .collect();
    assert_eq!(
        comms,
        vec!["old-child", "init-a"],
        "a reused pid must not overwrite the old generation's chain"
    );
}

#[test]
fn a_generation_born_after_the_read_is_not_used() {
    use proc_tree::{
        ClockDomain, DomainId, EventMeta, ExitScope, HistoryPolicy, IdentityEvidence,
        LifecycleEvent, ProcessTracker, StopPolicy, Tgid, Tid, TrackerConfig,
    };

    let mut tracker = ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        stop: StopPolicy::Continue,
    });
    let src = tracker.register_source(crate::common::proc_cache::source_capabilities());
    let meta = |cursor: u64, ts: u64| EventMeta {
        src,
        epoch: 0,
        timestamp: Some(ts),
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    };
    let spawn = |tracker: &mut ProcessTracker, cursor: u64, ts: u64, child: u32, parent: u32| {
        tracker.apply(&LifecycleEvent::Spawn {
            meta: meta(cursor, ts),
            child_tid: Tid(child),
            child_tgid: Tgid(child),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Weak,
        });
    };

    spawn(&mut tracker, 1, 10, 1, 0);
    spawn(&mut tracker, 2, 11, 100, 1);
    let old_key = tracker.current(Tgid(100)).expect("old generation");
    tracker.apply(&LifecycleEvent::Exit {
        meta: meta(3, 12),
        tid: Tid(100),
        tgid: Tgid(100),
        scope: ExitScope::Process,
    });
    spawn(&mut tracker, 4, 20, 100, 1);
    let new_key = tracker.current(Tgid(100)).expect("new generation");
    assert_ne!(old_key, new_key);

    let view = tracker.view();
    assert_eq!(
        crate::common::utils::generation_for_event(&view, 100, 15),
        crate::common::utils::EventGeneration::Rejected,
        "a generation born after the read cannot be the producer"
    );
    assert_eq!(
        crate::common::utils::generation_for_event(&view, 100, 25),
        crate::common::utils::EventGeneration::Known(new_key)
    );
    assert_eq!(
        crate::common::utils::generation_for_event(&view, 100, 0),
        crate::common::utils::EventGeneration::Known(new_key),
        "a record without a read time keeps the current generation"
    );
}

#[tokio::test]
async fn subscriber_filters_by_cmd_group_not_chain() {
    use crate::common::metrics::MetricsRegistry;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let (server, client) = tokio::net::UnixStream::pair().unwrap();
    let (_, writer) = server.into_split();
    let (tx, rx) = tokio::sync::broadcast::channel(8);

    tokio::spawn(super::socket_handler::subscriber_task(
        writer,
        rx,
        Some("_global".into()),
        None,
        MetricsRegistry::new(false),
    ));

    let mut reader = BufReader::new(client);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line.trim(), "\"Ok\"");

    let mut global = make_event("/tmp/global", EventType::Create, 1, 0);
    global.chain.push(crate::common::ChainLink {
        pid: 1,
        comm: "init".into(),
        cmd: "init".into(),
        user: "root".into(),
    });
    let named = make_event("/tmp/named", EventType::Create, 2, 0);

    global.group = "_global".into();
    let mut named = named;
    named.group = "nginx".into();
    tx.send(global).unwrap();
    tx.send(named).unwrap();

    let mut event_line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        reader.read_line(&mut event_line),
    )
    .await
    .expect("subscriber should emit the global event")
    .unwrap();
    assert!(event_line.contains("\"/tmp/global\""), "{event_line}");
}

// ---- FAN_RENAME expansion ----

/// A `FAN_RENAME` must become one MOVED_FROM (old side) and one MOVED_TO (new
/// side), both placed on real paths.
///
/// Before this, the event carried no path — the payload lives in info records
/// the parser dropped — so path matching found nothing and the rename was
/// silently discarded.
#[test]
fn test_rename_expands_into_moved_from_and_moved_to() {
    let root = tempfile::tempdir().unwrap();
    let dir_a = root.path().join("a");
    let dir_b = root.path().join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let mut m = make_monitor(vec![root.path().to_str().unwrap()], None, None, true);

    // Both sides arrive resolved: the reader had the handles and the cache, and
    // what crosses to the processor is a path per side.
    let event = DecodedEvent {
        mask: FAN_RENAME,
        pid: 4242,
        path: dir_a.join("old.txt"),
        rename: Some((Some(dir_a.join("old.txt")), Some(dir_b.join("new.txt")))),
        fs_error: None,
        unparsed: 0,
        read_at_ns: 0,
    };

    let pending = m.process_event_batch(vec![event]);
    let types: Vec<EventType> = pending.iter().map(|p| p.event.event_type).collect();

    assert!(
        types.contains(&EventType::MovedFrom),
        "old side must be reported as MOVED_FROM, got {types:?}"
    );
    assert!(
        types.contains(&EventType::MovedTo),
        "new side must be reported as MOVED_TO, got {types:?}"
    );

    let from = pending
        .iter()
        .find(|p| p.event.event_type == EventType::MovedFrom)
        .unwrap();
    let to = pending
        .iter()
        .find(|p| p.event.event_type == EventType::MovedTo)
        .unwrap();

    assert_eq!(from.event.path, dir_a.join("old.txt"));
    assert_eq!(to.event.path, dir_b.join("new.txt"));
    assert_eq!(m.metrics.events_unresolved_rename(), 0);
}

/// A rename neither of whose parents the cache knew must be counted, not dropped
/// in silence — that is the difference between "no rename" and "rename lost".
///
/// The reader is what discovers this, and it says so by resolving neither side:
/// a decoded rename with two `None`s is a rename that happened somewhere fsmon
/// cannot name.
#[test]
fn test_rename_with_neither_side_resolved_is_counted() {
    let mut m = make_monitor(vec!["/tmp"], None, None, true);

    let event = DecodedEvent {
        mask: FAN_RENAME,
        pid: 1,
        // The reader could not place either half, so it kept what it could of the
        // event — its own path is still a path — and reported the pair as empty.
        path: PathBuf::from("/tmp/x"),
        rename: Some((None, None)),
        fs_error: None,
        unparsed: 0,
        read_at_ns: 0,
    };

    let pending = m.process_event_batch(vec![event]);

    assert!(
        pending.is_empty(),
        "a rename with no placeable half must not become an event: {} record(s)",
        pending.len(),
    );
    assert_eq!(
        m.metrics.events_unresolved_rename(),
        1,
        "the loss must be observable"
    );
}

/// `FAN_FS_ERROR` must carry the filesystem's error code into the record.
#[test]
fn test_fs_error_reports_code_and_count() {
    let mut m = make_monitor(vec!["/tmp"], None, None, true);
    let event = DecodedEvent {
        mask: fanotify_fid::consts::FAN_FS_ERROR,
        pid: 1,
        path: PathBuf::from("/tmp/whatever"),
        rename: None,
        fs_error: Some((-5, 3)),
        unparsed: 0,
        read_at_ns: 0,
    };

    let pending = m.process_event_batch(vec![event]);
    let pe = pending
        .iter()
        .find(|p| p.event.event_type == EventType::FsError)
        .expect("FS_ERROR must be recorded");
    assert_eq!(pe.event.fs_error, Some((-5, 3)));
}

/// Non-FS_ERROR records must not grow the field.
#[test]
fn test_fs_error_field_absent_for_other_types() {
    let mut m = make_monitor(vec!["/tmp"], None, None, true);
    let event = DecodedEvent {
        mask: fanotify_fid::consts::FAN_CREATE,
        pid: 1,
        path: PathBuf::from("/tmp/plain.txt"),
        rename: None,
        fs_error: None,
        unparsed: 0,
        read_at_ns: 0,
    };
    let pending = m.process_event_batch(vec![event]);
    assert!(!pending.is_empty(), "CREATE should still be recorded");
    assert!(pending.iter().all(|p| p.event.fs_error.is_none()));
}

/// Info records the library preserved but fsmon cannot read must be counted.
#[test]
fn test_unparsed_info_records_are_counted() {
    let mut m = make_monitor(vec!["/tmp"], None, None, true);
    // The reader counts what the library preserved and could not interpret — a
    // MNT and a RANGE record here — because a decoded event has no room for
    // records fsmon will never read.
    let event = DecodedEvent {
        mask: fanotify_fid::consts::FAN_CREATE,
        pid: 1,
        path: PathBuf::from("/tmp/x"),
        rename: None,
        fs_error: None,
        unparsed: 2,
        read_at_ns: 0,
    };

    let _ = m.process_event_batch(vec![event]);
    assert_eq!(m.metrics.unparsed_info_records(), 2);
}

/// Renaming a monitored canonical root away must trigger the same cleanup as
/// deleting it.
///
/// The cleanup rule keys on `MovedFrom`, and before renames were understood the
/// event had no path at all — so `matching_path` found nothing and the root
/// stayed in `monitored_entries` forever, pointing at a path that no longer
/// exists.
#[test]
fn test_rename_of_canonical_root_triggers_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("watched");
    let away = root.path().join("moved-away");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&away).unwrap();

    let mut m = make_monitor(vec![sub.to_str().unwrap()], None, None, false);
    // run() does this: the configured path becomes the canonical root.
    m.canonical_paths = vec![sub.clone()];

    // The root was renamed away, so the event names two locations: the root as it
    // was (`sub`) and as it now is.  The reader resolved both from the directory
    // cache, and the event's own path is the source side — the one that says the
    // root is gone.
    let event = DecodedEvent {
        mask: FAN_RENAME,
        pid: 4242,
        path: sub.clone(),
        rename: Some((Some(sub.clone()), Some(away.join("watched")))),
        fs_error: None,
        unparsed: 0,
        read_at_ns: 0,
    };

    let pending = m.process_event_batch(vec![event]);
    eprintln!("DIAG daemon_pid={} event_pid={}", m.daemon_pid, 4242u32);
    eprintln!("DIAG canonical={:?}", m.canonical_paths);
    eprintln!(
        "DIAG entries={:?}",
        m.monitored_entries
            .iter()
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>()
    );

    // What the rename produces is the `MOVED_FROM` for the root: the root's own
    // entry is removed below, and this event is the last record of it, so it is
    // built first and survives the cleanup.  (The old watch on `/tmp/.../watched`
    // produces an inotify `MOVE_SELF`/`DELETE_SELF` from the path itself; this
    // event is the fanotify side of the same fact, and it carries the pid.)
    assert_eq!(
        pending
            .iter()
            .map(|p| (p.event.event_type, p.event.path.clone()))
            .collect::<Vec<_>>(),
        vec![(EventType::MovedFrom, sub.clone())],
        "the rename must be reported as the root leaving its path"
    );
    // And the destination is outside every monitored path, so it is **not**
    // reported as a new location: the scope rule keeps a move out of the tree
    // from inventing an event about a path nobody watches.
    assert!(
        !pending
            .iter()
            .any(|p| p.event.event_type == EventType::MovedTo),
        "a destination outside the watched tree must not be logged"
    );
    // What matters most: the root left `monitored_entries`, because keeping it
    // would leave the daemon watching a path that no longer exists.
    assert!(
        !m.monitored_entries.iter().any(|(p, _)| p == &sub),
        "the renamed-away root must leave monitored_entries"
    );
}

#[test]
fn test_is_canonical_root_path_shapes() {
    let root = Path::new("/tmp/abc/watched");
    // DELETE_SELF: event path is the root itself.
    assert!(Monitor::is_canonical_root_path(
        root,
        Path::new("/tmp/abc/watched")
    ));
    // Renamed away: same basename, different parent.
    assert!(Monitor::is_canonical_root_path(
        root,
        Path::new("/tmp/abc/moved-away/watched")
    ));
    // A child of the root is not the root.
    assert!(!Monitor::is_canonical_root_path(
        root,
        Path::new("/tmp/abc/watched/child")
    ));
    // Unrelated path.
    assert!(!Monitor::is_canonical_root_path(
        root,
        Path::new("/tmp/abc/other")
    ));
}
