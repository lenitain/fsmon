# fsmon design

The daemon owns fanotify marks in the kernel, process topology in `ProcessTracker`, and JSONL consumers fed by one broadcast stream. A command mutates that state or reads a snapshot of it; it does not own it. User-facing behavior is in [Specification](SPEC.md); the socket and JSONL fields are in [Protocol](PROTOCOL.md).

## Terms

| Term | Meaning |
| --- | --- |
| Event | One fanotify record after the reader decoded it: mask, pid, resolved path, optional rename pair, optional filesystem error. |
| Recorded event | A `FileEvent` built from an event and matched entry, then written to `events.jsonl` and broadcast. |
| Monitored entry | A `(path, PathOptions)` pair, owned by one cmd group. |
| Cmd group | `_global`, or a process name matched against `comm`; it selects the process-tree filter and the record's `group`. |
| Filesystem group | One fanotify fd (`FsGroup`) for one `st_dev`, shared by every monitored path on that filesystem. |
| Mark | An inode mark placed on a directory in a fanotify group. fsmon marks directories, never mounts or whole filesystems. |
| Reader | The tokio task that reads one filesystem group and decodes its events. |
| Factory | The forked subprocess that holds `CAP_SYS_ADMIN` and performs `fanotify_init` and `fanotify_mark`. |
| Pending path | A configured path that did not exist when it was added or at startup, and is watched for creation. |
| Store | `monitored.jsonl`, the persistent list of cmd groups and entries. |

## Process model

```text
fsmon daemon (no capabilities after startup)
├─ main task
│   ├─ fanotify batch processing and record construction
│   ├─ socket listener and command handling
│   ├─ cn_proc draining
│   ├─ inotify draining
│   ├─ metrics and watchdog ticks
│   └─ signal handling
├─ reader task × filesystem group
│   └─ fanotify fd, path resolution, batched decode
├─ event writer task
│   └─ broadcast subscriber, one events.jsonl stream
└─ fanotify factory (CAP_SYS_ADMIN, seccomp)
    └─ creates groups, adds and removes inode marks
```

The daemon keeps no per-command state between connections. Paths and options live in the store, fanotify state lives in the kernel and `FanotifyState`, and process topology lives in `ProcessTracker`. Commands read or mutate that state; they do not own it.

## Startup

`cmd_daemon` performs the steps that must happen before any kernel state exists:

1. Load `fsmon.toml`, resolve `~` in the store and log paths, and merge watchdog settings from the command line and `[watchdog]`. `watchdog_multiplier <= 1` prints an error and exits with status 2 before the lock or socket exists.
2. Acquire the singleton lock. `DaemonLock::acquire` creates `$XDG_RUNTIME_DIR/fsmon/lock` (or `/run/user/<UID>/fsmon/lock`), takes a non-blocking exclusive `flock(2)`, sets mode `0666`, and chowns it to the original user. A second daemon fails with `Another fsmon daemon is already running`.
3. Load the store, remove a stale socket at the configured path, create the socket directory with mode `0700`, bind the `UnixListener`, and set the socket to mode `0666`.
4. Build `Monitor` with `MonitorConfig`. `Monitor::new` rejects a buffer outside 4096..1048576 bytes, a path that is the log directory or a recursive path that contains it, and the cmd name `fsmon`. It creates the broadcast channel with capacity `subscribe_buf` (default 4096, minimum 1), the directory cache, the file-size cache, and the reader-death channel. A failure here prints the error, removes the socket, and exits with status 2.
5. Print the cmd groups and their paths, then enter `Monitor::run`.

`Monitor::run` owns the kernel-facing order:

1. Probe privilege with `fanotify_init(GROUP_INIT_FLAGS | FAN_UNLIMITED_MARKS)`. The kernel's own capability check is authoritative; `capget()` can report full capabilities inside a user namespace while the group is still `FANOTIFY_UNPRIV`.
2. Refuse to continue without a privileged group unless `FSMON_ALLOW_UNPRIVILEGED` is set to a value other than `0`. The error is a `PermanentStartupError`, which `cmd_daemon` maps to exit status 2.
3. Create the cn_proc connector and initialize the process tracker from a one-shot `/proc` snapshot. A connector failure is a warning; the tracker keeps the snapshot and stops receiving lifecycle events.
4. Fork the fanotify factory. The child inherits `CAP_SYS_ADMIN`; the parent keeps it only until the initial marks exist.
5. Initialize fanotify: compute each path's mark mask, partition entries into pending paths, set up inotify, create or reuse one group per `st_dev`, mark roots and recursive subtrees, and seed the directory-handle cache.
6. Create and chown the log directory, and run the startup disk-space check. This happens before privilege drop so the chown applies.
7. Report the privilege state, then call `drop_privileges`.
8. Print the startup summary, spawn readers and the event writer, register signal handlers and the inotify/proc connector `AsyncFd`s, and send `READY=1` to systemd.
9. Enter the main `tokio::select!` loop.

The socket is bound before `Monitor::new` but the daemon does not accept commands until `run` reaches the event loop. A startup failure removes the socket only on the paths that call `remove_socket`; a clean shutdown leaves it for the next startup to unlink.

The startup order is in [daemon.rs] and [monitor.rs].

## Privilege model

`CAP_SYS_ADMIN` is needed for one kernel decision: `fanotify_init()` marks a group `FANOTIFY_UNPRIV` when the caller lacks it. For an unprivileged group the kernel blanks `metadata.pid` for events caused by other processes. Paths, event types, and timestamps remain correct; attribution becomes `pid: 0`.

The group's unprivileged flag is stored on the group object, not on the process that reads from it. The daemon can drop all capabilities after creating its groups and still receive real pids because the groups were created by the privileged factory.

### Factory

`FanotifyFactory::spawn` creates a `SOCK_SEQPACKET | SOCK_CLOEXEC` socketpair, forks, and in the child:

- moves the child's socket fd to fd 3, closes every fd above 3 with `close_range(2)` (falling back to a bounded `close` loop when the kernel lacks it), so the factory does not inherit the daemon's log files, socket listener, or epoll fds;
- sets `PR_SET_PDEATHSIG` to `SIGKILL`, then exits if `getppid()` is no longer the parent, so a killed daemon does not leave a privileged orphan;
- sets `PR_SET_NO_NEW_PRIVS` and installs a seccomp-BPF filter that allows exactly `fanotify_init`, `fanotify_mark`, `recvmsg`, `sendmsg`, `read`, `write`, `close`, and `exit_group`; every other syscall kills the process;
- sends a single `READY_BYTE` after the filter is active. The parent waits up to 10 seconds for it and sends no request before it arrives.

The factory's request is a fixed `FactoryRequest { kind, flags, mark_flags, count, mask }` plus ancillary file descriptors. `KIND_CREATE_GROUP` carries one directory fd and returns the new fanotify fd; `KIND_MARK` carries one fanotify fd plus up to 63 directory fds and returns the first errno. No path string, JSON, or event stream crosses the socket. `MAX_FDS` is 64.

The parent-side handle exposes `create_group_and_mark`, `add_marks`, and `remove_marks`. The mark anchor is fixed to inode marks: a mount or filesystem mark would cache a different `EventFsid` on btrfs, making the handle cache key disagree with the event the kernel reports. `remove_marks` takes the mask bits to remove; the kernel rejects an empty `FAN_MARK_REMOVE` with `EINVAL`, so removing a whole mark passes its full current mask, and a subset leaves the other bits in place. All methods take `&self` and serialize on an internal mutex.

The factory's capability set depends on how the daemon was started. Under the systemd unit, `CapabilityBoundingSet=CAP_SYS_ADMIN` leaves the child with that one capability. Under `sudo fsmon daemon`, the child inherits root's full permitted and effective sets; the seccomp allowlist, not a capability drop, is what limits it to the eight fanotify and socket syscalls. The parent drops every capability in both cases.

### Capability drop

`drop_privileges` runs after the initial groups and marks exist:

- when the process is root and the resolved target UID is not 0, it calls `setgroups([])`, `setgid`, and `setuid` to the original user;
- it drops every capability from the bounding set except `CAP_SETPCAP`, then drops `CAP_SETPCAP` last, because the earlier `PR_CAPBSET_DROP` calls need it;
- it clears effective, permitted, and inheritable capability sets with `capset(2)`;
- it sets `PR_SET_NO_NEW_PRIVS`.

Under the hardened systemd unit the process already runs as the target user with only `CAP_SYS_ADMIN`, so the uid/gid half is a no-op and the capability and bounding-set drops do the work. The `CapabilityBoundingSet=` line in the unit is the real guarantee there; the bounding-set loop is best effort.

### Capabilities deliberately absent

`CAP_DAC_READ_SEARCH` is not requested. It would only serve the `open_by_handle_at` path-resolution fallback, which fsmon does not use: directory handles are pre-cached through the unprivileged `name_to_handle_at`, and the resolver's fallback is turned off. Delegating `CAP_DAC_READ_SEARCH` would create a file-read oracle. A handle missing from the cache means the event has no path; `dir_cache_misses` counts the lookups and `events_dropped_no_path` counts the events.

`FAN_UNLIMITED_QUEUE` is never set. It would remove kernel-side backpressure and trade dropped events for unbounded memory growth. `FAN_UNLIMITED_MARKS` is set only when the process actually holds `CAP_SYS_ADMIN`; it lifts the per-UID mark cap that otherwise applies even to root.

### Startup failure mapping

A missing capability is permanent: restarting the same process cannot create the group. `PermanentStartupError` exists for that class, `cmd_daemon` exits 2, and the generated unit lists `RestartPreventExitStatus=2`. Configuration errors in `Monitor::new` and an invalid watchdog multiplier use the same exit code. Other startup errors return through `anyhow` and exit 1, which the unit's `Restart=always` retries.

The factory is in [factory.rs]; the capability and uid drops are in [privileges.rs].

## Fanotify topology

### Groups per filesystem

The kernel refuses to place marks from two filesystems in one fanotify group (`EXDEV`). `FsGroup` therefore has one fd per `st_dev`, stored in a `SlotMap` so removing one group does not invalidate the keys of the others. `path_to_group` maps each monitored path to its group, and `ref_count` counts the marks that keep a group alive.

`init_fanotify` computes a mark mask per configured path — the union of that path's cmd groups' output types plus the structural events the mark tree needs — then walks the canonical root paths:

- for a new `st_dev`, ask the factory for a group and an inode mark on the root;
- for an existing `st_dev`, reuse the fd and add an inode mark on the new root;
- increment `ref_count` for every root that shares the group;
- for a recursive root, run `mark_recursive_with_depth`.

Marks are per inode, so the kernel applies a path's own mask to its own directory. A `-t all` entry no longer forces every other path to receive every event type. Recursive marks always request `CREATE`/`MOVED_TO` (unless the fused `FAN_RENAME` form makes `MOVED_TO` illegal) plus `DELETE_SELF`/`MOVE_SELF`; output filtering remains per entry. When two roots cover the same inode, the kernel's mark is the union of their masks, which is the correct scope for both.

Group init flags are `FAN_CLOEXEC | FAN_NONBLOCK | FAN_CLASS_NOTIF | FAN_REPORT_FID | FAN_REPORT_DIR_FID | FAN_REPORT_NAME`, plus `FAN_UNLIMITED_MARKS` when privileged. `FAN_CLASS_NOTIF` keeps fsmon a notification consumer; it never holds an operation waiting for a decision.

### Mark walk

`mark_recursive_with_depth` is an iterative BFS from the root. Depth 0 is the root, which the caller has already marked; depth 1 and below are marked through the factory. `max_depth` stops the walk when `depth > max`, so `0` marks only the root and `None` has no limit. For a newly created subdirectory, the remaining limit is computed relative to each matching root (`max_depth - depth(new_dir, root)`), and output filtering checks the depth against that root's own limit.

The walk opens each directory with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, skips symlinks in the entry list, and caches the directory handle from the open fd before descending. That cache is what later resolves rename records, which carry parent-directory handles rather than paths. Mark requests are batched up to 63 directory fds per factory round-trip and flushed when the BFS reaches a new depth, so a narrow deep tree does not hold every mark until the end.

`FAN_FS_ERROR` is removed from every mark request. The kernel accepts it only on a filesystem mark, and fsmon uses inode marks. The event type and `fs_error` field stay in the parser for records that arrive, but fsmon does not request the mark that would produce them.

### Paths that do not exist

A path that does not exist at startup, or at `Add` time, is moved to `pending_paths` and removed from the active entry list. Its nearest existing ancestor gets an inotify watch for `CREATE | MOVED_TO`. `check_pending` runs after inotify events and after fanotify batches; for each pending path it tries `add_path` once, and leaves the entry pending when the path still does not exist or the mark setup fails.

When a monitored root is deleted or moved away, the daemon removes it from active monitoring after recording the event, preserves every cmd group's options in `pending_paths`, adds an inotify watch on the nearest existing ancestor, and adds a temporary fanotify inode mark on that ancestor. The temporary mark uses the union of the saved masks, so events created during the recreate window can still match the pending entry. When the path becomes active again, `cleanup_temp_parent_marks` removes the temporary mark and drops the group when its `ref_count` reaches zero.

The inotify watches are not an event source for output. They exist to notice new subdirectories and root deletion; fanotify carries the events. Recursive roots are watched for `CREATE | MOVED_TO | DELETE_SELF | MOVE_SELF`; non-recursive roots for `DELETE_SELF | MOVE_SELF`; pending parents for `CREATE | MOVED_TO`.

### Live add and remove

`add_path` resolves the path with `canonicalize` when it exists and computes its `st_dev`. It reuses an existing group on the same device, otherwise asks the factory for a new group, and marks the root plus the recursive subtree with the union of that path's output types and the structural events `CREATE`/`MOVED_TO`/`DELETE_SELF`/`MOVE_SELF`. A new group gets a reader task. Adding or replacing a cmd group for an existing path compares the pre-change owner snapshot with the entries that remain, computes the union over explicit paths, recursive ancestors, and temporary parent marks, and applies only the difference; a recursive entry's existing subtree is walked so a new type reaches descendants and a removed type stops there. Different paths keep different marks, so one `-t all` entry no longer broadens every other path.

`remove_path` removes the matching `(path, cmd)` entries from `monitored_entries`. It applies the same owner-union delta to the path's inode and, when the removed entry is recursive, walks its marked descendants. A nested path therefore drops only its own bits and leaves an ancestor's coverage intact. When no owner wants the inode, the delta is the full old mask, including `FAN_ONDIR`/`FAN_EVENT_ON_CHILD`, and the kernel destroys the mark. `ref_count` and `path_to_group` are dropped only after the last cmd group for the path leaves; a pending entry for the same path keeps its temporary parent mark until the target is active or no longer watched. `fsmon remove _global` matches the global group, whose internal cmd is `None`.

Group creation and the mark walk are in [init.rs] and [mark walk]; live add/remove and pending paths are in [live_path.rs] and [dir_watcher.rs].

## Event pipeline

### Readers

`spawn_fd_reader` duplicates the group fd, registers it with tokio's `AsyncFd`, and starts one reader per filesystem group. The reader allocates a buffer of `buffer_size` bytes, calls `read_fid_events_cached`, and sends the resulting `DecodedEvent` batch to the main loop.

`read_fid_events_cached` reads a batch, resolves each event against `DirCache`, and returns a `DecodedBatch`: the usable events plus reader-side accounting. The path store is keyed by `(EventFsid, handle)`, so a handle from one filesystem cannot answer for another. A hit hands the `Path` to the resolver's closure while the entry guard is held; a miss increments the cache's counter. The resolver's syscall fallback is disabled, so a miss is a drop rather than an `open_by_handle_at` call.

The reader counts, before the path requirement, `FAN_Q_OVERFLOW` records (`overflow_events`), events with no recoverable path (`dropped_no_path`), renames with no placeable side (`rename_unresolved`), and renames with exactly one side missing (`rename_sides_missing`). A target-only rename keeps the target path so the processor can expand the half that resolved; the fused event is no longer discarded because its source parent is unknown.

The reader-to-main channel is unbounded unless `channel_capacity` is a positive number. A bounded channel makes a reader wait when the main loop falls behind; the kernel's fanotify queue is the final backstop and reports `FAN_Q_OVERFLOW` as a warning when it overflows. `channel_capacity = 0` is treated as unbounded.

A reader that exits sends its group key on the death channel. `restart_reader` allows a total of `MAX_RESTARTS` (3) spawns within `BACKOFF_WINDOW` (60 seconds), counting the initial spawn; beyond that it marks the reader `gave_up`, prints `Reader task ... has crashed ... giving up`, and `health` reports `alive: false`. `restarts` in `ReaderHealth` increments on every spawn, including the initial one, so a freshly started group reports `1`.

### Main loop

The loop multiplexes:

- `event_rx.recv()` for a decoded batch;
- Ctrl+C and `SIGTERM`, which drain the remaining channel and exit the loop;
- `SIGHUP`, which reloads the monitored store;
- the metrics interval, which prints the `[metrics]` line;
- the watchdog interval, which sends `WATCHDOG=1`;
- the proc connector fd, which drains cn_proc messages;
- the inotify fd, which handles directory creation and self-deletion;
- socket accepts;
- reader death notifications.

On an event batch, the order is deliberate:

1. drain proc events before processing, so a fork/exec that happened before the file event is in the tracker;
2. `process_event_batch`, which expands renames, matches entries, and builds candidate records;
3. drain proc events again, because the process may have exited between the first drain and the record construction;
4. `patch_pending_events`, which fills missing `comm`, `cmd`, `ppid`, and `tgid` from the tracker, the retired attribution snapshot, and `/proc`, and rebuilds the chain for the same process generation;
5. publish the records to the broadcast stream;
6. `check_pending`, which retries pending paths.

The second drain catches fork/exec/exit messages that were already queued when the file event arrived. A `PendingEvent` is held until both drains have run, so `ppid` and `tgid` can be filled from a fork the first drain missed. The ancestry chain is built from proc-tree's immutable creation lineage, which can cross retained tombstones; it is rebuilt after the second drain only while the process is still the same generation (the batch-time `ProcessKey` must still be current) and that generation was born no later than the reader's `CLOCK_MONOTONIC` read time. A late fork that existed at the read is added; a process that exited keeps the chain captured at batch time; a pid reused after the read keeps the old generation's chain or leaves the record unattributable.

### Batch processing

`process_event_batch` starts by splitting every `FAN_RENAME` into its two sides. The reader resolved both paths while it held the handles; the main loop only sees paths (or the target path for a target-only rename). A side whose parent handle was missing is `None` and is skipped. A rename with neither side was already counted by the reader as `rename_unresolved` and dropped before this point. `FAN_RENAME` is removed from each half's mask and replaced with `FAN_MOVED_FROM` or `FAN_MOVED_TO`.

For each raw event:

- `FAN_Q_OVERFLOW` is counted by the reader (it has no path and cannot reach this loop); `unparsed` info records are counted and logged in debug mode.
- `mask_to_event_types` turns the kernel mask into one or more fsmon types; one kernel event can carry several types.
- A canonical root that receives `DELETE_SELF`, `MOVED_FROM`, or `DELETE` is recorded before cleanup, then `handle_canonical_root_deleted` removes it. Matching is on the final path component, because a root moved out of the tree no longer has a watched prefix; a same-named path elsewhere is treated as a match, a safe over-approximation for a destructive event.
- Events with the daemon's PID are skipped. Events under `/var/log/fsmon` are skipped.
- `matching_opts_for_event` returns every `(entry path, PathOptions)` whose scope contains the event path, plus pending entries captured by temporary parent marks.
- A `CREATE` or `MOVED_TO` whose path is a directory under a recursive entry triggers `on_new_subdirectory` immediately, before an inotify watch could observe it. This closes the race between creating a directory and placing its mark.
- For each matching entry, `matches_process_tree` checks the cmd group; a `None` cmd is global and matches every pid. Then each event type is filtered by `is_path_in_scope_for_opts` and `should_output_for_opts` (type and size). Survivors become `PendingEvent`s.

For a named cmd group, `matches_process_tree` looks up the event PID in `ProcessTracker`, then searches live tracker keys for one whose `comm` equals the group name and whose ancestry contains the event process. `descendant_of` includes the process itself. An event PID missing from the tracker never matches a named group; it can still match `_global`.

`build_file_event_for_opts` fills the record:

- `pid` is the absolute value of the kernel's signed pid.
- `group` is the cmd group that matched the entry: `_global` or a named group.
- `ppid`/`tgid` come from the resolved generation: `current(tgid)` unless that generation was born after the reader's event read time, in which case the retired `KnownExited` generation is used when available. `comm`/`cmd`/`user` start from the `AttributionStore` snapshot for that generation, then tracker metadata for `comm`/`user`, then `/proc` for the freshest `comm`/uid and for `cmdline`; `user` falls back to the file owner. A rejected generation (a pid reused after the read) skips `/proc/<pid>`, because that path now names the newer process.
- `chain` is built for named cmd groups, and for `_global` when `[daemon].chain_global` is true (the default). It is captured when the record is created, together with the process generation's `ProcessKey`. `patch_pending_events` rebuilds it after the second drain only when `current(tgid)` is that same key (or the key was absent, meaning a fork that existed at the read arrived late), and only when that generation's `born_ts` is no later than the event's read time. A different key or a generation born after the read means the pid was reused, so the old chain is kept or the record stays unattributable. `build_chain` walks proc-tree's `lineage_chain` from the event process: the immutable creation chain, including retired ancestors whose tombstones are still retained. Each link keeps its PID even when no attribution snapshot exists; `comm`/`user` come from fsmon's `AttributionStore` first, then live tracker metadata, and `comm` for a live nameless ancestor from `/proc`; `cmd` comes from `/proc` for a live link or the attribution snapshot for a retired one.
- `file_size` uses the per-path size cache as described in [Specification](SPEC.md#file-size).

### Broadcast and logging

Every surviving `FileEvent` is sent to a `tokio::sync::broadcast` channel with capacity `subscribe_buf`; its `group` field carries the routing group. The event writer and every live subscriber are receivers. Broadcast lag drops the oldest events for that receiver; the writer prints the count, and a subscriber receives the newer records after the gap.

`EventLogWriter` is a single task with a single open file, `<logging.path>/events.jsonl`. It writes one JSON line per event; the record carries `group`, so a merged stream still distinguishes `_global` from a named group. `time` is RFC 3339 UTC and `time_unix_us` is the same instant as microseconds since the epoch.

Before each write the writer compares `symlink_metadata(path).(dev, ino)` with the open descriptor. A `logrotate` rename-and-create therefore moves subsequent writes to the new file; an unlinked path is recreated by the next open. The `stat` is one syscall per event and is the price of following rotation without a control protocol.

Once per second the writer flushes its buffer and calls `fdatasync`; a failed flush keeps the buffer for the next tick. If appending fails, it moves the event into a bounded 10,000-entry in-memory queue, marks the disk unhealthy, and retries every 10 seconds. When the queue is full, further events are not queued. On a successful retry the queue drains in order. When the broadcast sender is dropped, the writer's loop ends and flushes its remaining buffer.

File logging is optional. Without `[logging].path`, no writer task is spawned; the broadcast channel still exists for subscribers.

Reader decoding is in [reader.rs] and [event decoding]; matching and record construction are in [events.rs]; persistence is in [file_writer.rs].

## Process tracking

`ProcessTracker` is configured with `DomainId(1)`, `HistoryPolicy::Count(65536)`, and `StopPolicy::Continue`. The registered source declares weak identity, thread granularity, per-CPU sequence order, and boot-monotonic timestamps; it carries no start-time metadata.

Initialization is one shot: `scan_once` reads `/proc`, `BootstrapBuilder` builds the baseline, and every baseline entry is enriched with `comm` and UID so cmd filters work immediately. From then on, fork/exec/exit and `COMM` messages from the cn_proc connector drive the tracker; there is no polling loop and no recursive `/proc` rescans.

Each cn_proc message carries a per-CPU sequence. `EventMapper` remembers the last sequence per CPU and reports a gap as `SourceHealth::Gapped` when the next sequence jumps. A netlink overrun reports `SourceHealth::Overrun` and prints a warning. Both record a continuity gap; the tracker continues from the next event. Fork events carry the full TID/TGID four-tuple; `ProcessKey` generations keep a reused pid from inheriting the old process's metadata.

`comm` is the only identity field the event stream carries. The kernel calls the `comm` connector only from the `PR_SET_NAME` branch of `kernel/sys.c` and from writes to `/proc/<pid>/comm`, not from fork or exec. A process that lives long enough is covered by the bootstrap snapshot and later reads of `/proc`; a process that spawns and exits between drains can have no `comm` and no `cmd`. Its file event still carries `pid`; `tgid` and `ppid` are filled from the generation the event can belong to. The record-level `comm` prefers the live `/proc` value, so an exec is reflected even without a COMM event. On `ImageChanged`, fsmon clears the tracker's pre-exec metadata together with the `AttributionStore` entry, so the chain cannot present the old image under the current one, then reads `/proc` once for the new image's `comm` and `cmd`; a `COMM` message parsed before an exec in the same netlink read is dropped. A retired generation keeps its `AttributionStore` snapshot, and `get_proc_info` and `patch_pending_events` read it when `current(tgid)` is gone. The reader stamps `CLOCK_MONOTONIC` on every decoded event; if the pid's current generation was born after that instant, the event is left unattributable instead of inheriting the newer process. `chain` follows the immutable creation lineage through retained tombstones and is rebuilt after the second drain only for the same process generation that existed at the read, so a queued fork is included, an exited ancestor remains visible while its tombstone is retained, and a reused pid keeps the old chain or leaves it empty.

`cmd` and `user` are always read on demand: `cmd` from `/proc/<pid>/cmdline`, `user` from `/proc` metadata with the file owner as fallback. A `cmd` value can contain arguments; a cmd-group match uses `comm`.

The tracker bridge is in [proc_cache.rs]; process-info and chain construction are in [utils.rs]; the generation-keyed presentation snapshots that survive retirement are in [attribution.rs].

## Control plane

The socket listener accepts one connection at a time in the main loop. `accept_socket_connection` reads lines until the accumulated message parses as a JSON value or the peer half-closes. `handle_socket_accept` deserializes one `SocketCmd`, dispatches it, and writes one newline-terminated JSON response. `Subscribe` is handled separately: it writes a bare `"Ok"` and spawns `subscriber_task`, which keeps the write half open and streams events.

`Add` and `Remove` mutate only runtime state. The CLI writes the store first and then sends the socket command; a `Permanent` error unwinds the store write in `fsmon add`, while a `Transient` error or an absent daemon leaves the store entry for the next start. A raw socket `Add` is not persisted, and `fsmon monitored` will not show it. A raw `Remove` without `track_cmd` removes every cmd group for that path, while the CLI always names one group.

`List` reports `monitored_entries`, so its `Paths` array includes duplicates across cmd groups; `Health.monitored_paths` is the same count. `Health` reads `reader_states`, the fanotify group map, the directory cache's miss counter, and the factory's `alive` flag. Neither command reloads the store; that is `SIGHUP`'s job.

`SIGHUP` calls `reload_config`, which loads the store, adds entries whose path is not currently in `paths`, and removes active paths no longer in the store. It does not re-read `fsmon.toml`, rebuild the socket, resize caches, restart readers, prune pending paths, or apply new options to an active path. A failed add or remove is printed and the reload continues with the remaining entries.

### Path states

| State | Owner | Transition |
| --- | --- | --- |
| Active | `monitored_entries`, `paths`, `path_to_group` | `Add` for an existing path, or pending path becomes creatable. |
| Pending | `pending_paths` plus an inotify watch | `Add` or startup for a missing path. |
| Temporarily parent-marked | `temp_parent_marks` | A root is deleted or moved away; the nearest ancestor carries the pending mask. |
| Removed | nowhere | `Remove`, or cleanup after a root is gone and no longer recreated. |

### Reader states

| State | Signal |
| --- | --- |
| Running | `reader_states[key].gave_up == false`; `health.readers[].alive == true`. |
| Restarting | The task sent its key on the death channel; `restart_reader` is within the 3-per-60-seconds budget. |
| Gave up | The budget was exhausted; `gave_up == true`, `alive == false`; a daemon restart is required. |

### Command outcomes

| Outcome | Wire form | Meaning |
| --- | --- | --- |
| Success | `{"Ok": <payload>}` | The command was applied, or the snapshot was produced. |
| Permanent error | `{"Err":{"Permanent":"..."}}` | The same request will fail after a restart: a rejected path or a validation error. |
| Transient error | `{"Err":{"Transient":"..."}}` | A runtime condition: no daemon, a failed fanotify operation, or an unreadable request. |

The socket types are in [socket.rs]; dispatch and subscription are in [socket_handler.rs].

## Failure handling

| Failure | Behavior |
| --- | --- |
| Missing `CAP_SYS_ADMIN` | `PermanentStartupError`; exit 2 unless `FSMON_ALLOW_UNPRIVILEGED` is set. |
| Invalid watchdog multiplier, buffer size, log-dir overlap, or `cmd=fsmon` | Error printed; exit 2. Watchdog validation happens before the socket exists; a `Monitor::new` error removes it. |
| Singleton lock held | `Another fsmon daemon is already running`; exit 1; no socket is created by this process. |
| `fanotify_init` or a root mark fails | Warning for that path; daemon continues with the groups it could create. |
| No entries and no pending paths | Daemon stays up, prints `No entries configured`, and accepts socket commands. |
| Reader task exits | Allowed 3 spawns in 60 seconds (initial plus two restarts); then `gave_up` and `health` reports the group dead. |
| Fanotify queue overflow | `[WARNING] fanotify queue overflow - N overflow record(s); an unknown number of events were lost`; `fanotify_overflows` increments. |
| Directory handle miss | Event dropped; `dir_cache_misses` and `events_dropped_no_path` increment. |
| Rename with neither side resolved | Event dropped; `events_unresolved_rename` increments. |
| Rename with one side missing | The resolved half is recorded; `rename_sides_missing` increments. |
| Proc connector cannot be created | Warning; tracker keeps the `/proc` baseline; no lifecycle updates. |
| Proc connector gap or overrun | An overrun prints a warning; both record a continuity gap; tracking continues. |
| Disk write failure | Up to 10,000 events buffered; retry every 10 seconds; `disk_buf` reports the queue; a full queue drops new events and `disk_dropped` counts them. |
| Broadcast receiver lag | `EventLogWriter` prints the dropped count and `writer_lagged` counts it; a subscriber receives the newer records. |
| Invalid socket JSON | `{"Err":{"Transient":"Invalid command: ..."}}`; connection closes. |

## Decisions

The singleton is a `flock(2)` on a file, not a bound socket. The kernel releases a file lock when its holder dies, so a crash leaves no stale lock, and two daemons cannot both reclaim one through a bind/connect/unlink/rebind race.

Marks are grouped by `st_dev` because the kernel rejects a second filesystem in one group. The group key is the userspace view of the superblock; `fsid` is not a substitute, because one fsid can map to two superblocks.

The privileged operation is confined to a factory instead of being retained by the main daemon. The capability never exists as a file on disk, so another local user cannot obtain it the way a `setcap` helper binary would expose it.

`CAP_DAC_READ_SEARCH` is not delegated. It would only enable a path-resolution fallback that fsmon does not need, and it would give the daemon a file-read oracle. The resolver's fallback is off, and misses are observable.

`FAN_UNLIMITED_QUEUE` is not set. Kernel backpressure is preferable to unbounded memory growth; a finite reader channel moves the blocking point from the kernel queue to the reader task.

Inotify is subordinate to fanotify. It notices pending-path creation and root deletion, and it is a backup for new subdirectories, but it does not produce output records.

The store is replaced atomically through a temporary file and rename. `add` and `remove` can be interrupted without leaving a half-written JSONL file, and the daemon's `SIGHUP` path reads the same format the CLI writes.

Configuration is read once at daemon start. `SIGHUP` reloads the store because entries change frequently; caches, logging, and watchdog settings change rarely and are cheaper to apply through a restart.

Events go to one stream. The record carries `group`, and consumers use `jq`, a collector, or `logrotate` for selection and retention. Keeping the routing key in the record makes the stream self-describing; one file per group would make fsmon own an index and a query contract again.

The ancestry chain follows immutable creation lineage, not the mutable current-parent edge. proc-tree's tombstones keep the creation-parent link after a process exits, so a child's chain still reaches an ancestor that died after the fork. The chain is rebuilt after the second proc drain for named groups and, by default, for `_global`, but only while the process is still the same generation and that generation was born no later than the reader's event read time. Rebuilding late lets a fork that was already queued appear; the `ProcessKey` and read-time checks keep a reused pid from taking over the old record. `ppid` continues to report the current parent, so it can differ from `chain[1]` after reparenting. `[daemon].chain_global = false` trades that detail for fewer `/proc` reads on high-volume global watches.

## Boundaries

- Linux only. The daemon uses fanotify FID marks, inotify, cn_proc, and Linux capability syscalls; there is no inotify-only fallback and no non-Linux build.
- `FAN_FS_ERROR` is parsed but not requested. fsmon uses inode marks, and the kernel accepts the error flag only on filesystem marks.
- Event order is the order the main loop processes batches. Readers run concurrently per filesystem group, so there is no global total order across filesystems.
- Lost events are not replayed. The reader counts `fanotify_overflows`, `events_dropped_no_path`, `events_unresolved_rename`, and `rename_sides_missing`; the writer counts `writer_lagged` and `disk_dropped`. `fanotify_overflows` is an episode count: the kernel does not report how many events each overflow discarded, so a runtime loss percentage is a lower bound, not an exact rate. A subscriber that lags sees the newer records without a counter.
- The socket has no authentication or version field. Filesystem permissions on the runtime directory are the access boundary; any process that can reach the socket can add, remove, list, or subscribe.
- The daemon appends to one `events.jsonl`; it does not rotate or delete. The writer follows a rename-based rotation and recreates a deleted file, but retention belongs to `logrotate`, `systemd-tmpfiles`, or another consumer.
- A short-lived process may have empty `comm` and `cmd`, and a named cmd group cannot match it. `pid` remains in the event; `tgid`, `ppid`, and `chain` depend on the fork event's arrival. The chain follows creation lineage through retained tombstones and is rebuilt after the second drain for the same generation, so a queued fork is included and an exited ancestor remains visible while history retention allows; a fork that never reached the tracker is not.

[daemon.rs]: ../src/bin/fsmon/commands/daemon.rs#L23
[monitor.rs]: ../src/common/monitor.rs#L413
[factory.rs]: ../src/common/monitor/factory.rs#L589
[privileges.rs]: ../src/common/privileges.rs#L125
[init.rs]: ../src/common/monitor/init.rs#L109
[mark walk]: ../src/common/fid_parser.rs#L408
[live_path.rs]: ../src/common/monitor/live_path.rs#L18
[dir_watcher.rs]: ../src/common/monitor/dir_watcher.rs#L24
[reader.rs]: ../src/common/monitor/reader.rs#L53
[event decoding]: ../src/common/fid_parser.rs#L192
[events.rs]: ../src/common/monitor/events.rs#L88
[file_writer.rs]: ../src/common/monitor/file_writer.rs#L78
[proc_cache.rs]: ../src/common/proc_cache.rs#L59
[utils.rs]: ../src/common/utils.rs#L55
[attribution.rs]: ../src/common/attribution.rs
[socket.rs]: ../src/common/socket.rs#L37
[socket_handler.rs]: ../src/common/monitor/socket_handler.rs#L115
