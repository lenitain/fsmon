# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

The product surface is now the attributed event stream and the control plane. The
read-side query commands and the log-retention implementation are gone; `jq` and
`logrotate` own those jobs. This is a breaking change under the crate's pre-1.0
policy; the release number is left for the release commit.

### Added

- **fsmon-owned attribution snapshots.** `AttributionStore` keys `comm`,
  `cmd`, and `user` by `ProcessKey`, not by raw PID, and keeps them for retired
  generations. proc-tree continues to own topology only; attribution payloads
  no longer have to live in the upstream library.
- **Reader and writer loss accounting.** The reader reports decoded events,
  pathless drops, overflow records, unresolved renames, and one-sided renames;
  the writer reports broadcast lag and disk-buffer drops. `fsmon health` and the
  periodic metrics line expose them. Overflow is an episode count, not an exact
  lost-event count.

### Changed

- **The ancestry chain follows immutable creation lineage, not the current
  parent.** A parent that exits after the fork remains in the chain through
  proc-tree's tombstone history. `ppid` still reports the current parent, so the
  two can differ after reparenting; this is intentional and documented.
- **`comm` prefers the live `/proc` answer.** The tracker's `comm` can lag an
  exec because cn_proc emits COMM only on `PR_SET_NAME`; a live `/proc` read is
  now authoritative, with the tracker value used when the process is gone.
- **Fanotify masks are per path.** A `-t all` entry no longer broadens every
  other marked directory. Recursive marks add the structural events needed to
  discover new subdirectories and notice a root leaving the tree, while output
  filtering remains per entry. New subdirectories inherit the mask of the
  entries that actually cover them, and `max_depth` is applied relative to each
  root.

### Fixed

- **Dynamic `remove` now narrows and actually removes fanotify masks.**
  `FAN_MARK_REMOVE` was called with an empty mask, which the kernel rejects with
  `EINVAL`; both call sites discarded the error, so the inode mark stayed in
  place while the daemon reported the entry as removed. The factory now takes
  the mask to remove, and `remove_path`/`add_path` compute the owner union
  (explicit paths, recursive ancestors, temporary parent marks) and apply only
  the delta. A recursive root's removal walks its marked descendants as well,
  and removing a nested path no longer drops an ancestor's coverage. `fsmon
  remove _global` now matches the global group, whose internal cmd is `None`,
  instead of treating `_global` as a literal process name.
- **Attribution uses the retired snapshot instead of leaving fields empty.**
  `get_proc_info` and `patch_pending_events` looked only at the current
  generation; an event whose process exited between the read and the batch lost
  `comm`/`cmd`/`user` even when `AttributionStore` still had them. They now
  fall back to the retired key. On `exec`, the tracker's pre-exec `comm` is
  cleared as well, so the chain cannot present the old image under the current
  one, and `/proc` is read once for the new image's `comm`/`cmd`. A `comm`
  update that precedes an `exec` in the same netlink read no longer overwrites
  the new image's fields.
- **A pid reused after the event was read is no longer attributed to the new
  process.** The reader stamps `CLOCK_MONOTONIC` on each decoded event; if the
  pid's current generation was born after that instant, the event is treated as
  unattributable instead of inheriting the new process's name. The window
  between event generation and the read remains, and a retired key is not
  recoverable while a newer generation claims the pid.
- **Exit timestamps are forwarded to the tracker.** The kernel's
  `PROC_EVENT_EXIT` timestamp was mapped to `None`, which made a valid exit look
  older than the process's birth and left event-created processes live. Exit
  events now carry their real timestamp.
- **Overflow records are observable again.** `FAN_Q_OVERFLOW` has no path, so
  the reader previously dropped it before the processor's warning branch and
  the loss left no trace. The reader now counts it before the path requirement,
  prints the warning, and exposes the counter.
- **A target-only rename records the half that resolved.** The processor used
  to discard the fused event when the source parent was unknown; the reader now
  keeps the target path so `MOVED_TO` survives.

### Removed

- **`fsmon query`, `fsmon changes`, and `fsmon clean`.** JSONL is the query
  interface. Use `jq` for filtering, projection, deduplication, and "latest per
  path"; use `logrotate` or `systemd-tmpfiles` for retention. The tests,
  benchmarks, help topics, and `[logging].keep_days` / `[logging].size` keys are
  gone with them.
- **`[logging].local_time` and `daemon --logging-local-time`.** `time` is always
  RFC 3339 UTC. Presentation is the consumer's job.
- **The `timefilter` and `tempfile` runtime dependencies.**
- **`fsmon init --completions` / `init -c` and the bundled shell integration.**
  The man pages, bash/fish/zsh/nushell completion scripts, and the
  `clap_complete`, `clap_complete_nushell`, and `clap_mangen` dependencies are
  gone. `fsmon monitored -p` remains available for scripts and custom
  completions.

### Changed

- **One `events.jsonl` stream replaces one file per cmd group.** The file is
  `<logging.path>/events.jsonl`; `[logging].path` keeps its directory meaning.
  Each record carries `group` (`_global` or a named group), so records routed to
  different groups remain distinguishable in the merged stream. A record that
  matches several groups is still written once per group.
- **The writer follows log rotation.** Before each write it compares the path's
  `(dev, ino)` with the open descriptor, so `logrotate`'s rename-and-create
  rotation moves subsequent events to the new file. An externally deleted file is
  recreated. File logging still retries a failed disk every 10 seconds through a
  10,000-event buffer.
- **Subscription `track_cmd` filters by routing group.** It compares the record's
  `group`, not whether the chain is empty or contains a `comm`. A `_global`
  record with a chain still matches `_global`.
- **`FileEvent` has `time_unix_us` and `group`.** `time_unix_us` is the same
  instant as `time`, in microseconds since the epoch and within jq's exact integer
  range. Both fields default on deserialization, so records written before this
  change still parse.

## [0.5.7] - 2026-11-21

No new features, no new commands, and no change to the event stream: the same
events, the same JSONL shape, the same log files on disk. What this is, is the rest
of the dependency modernization — `fanotify-fid` 0.9.0, the timestamps moved
from `chrono` to `jiff`, the size and time filters handed to the crates that
own them — and the packaging change that follows from developing against those
crates side by side.

### Changed

- **`chrono` is gone; the timestamps are `jiff` now.**
  [`chrono` is unmaintained](https://rustsec.org/advisories/RUSTSEC-2026-0543),
  and it was in the tree for one thing: `FileEvent::time`. That field is now a
  `jiff::Timestamp`, and every duration fsmon builds is a
  `jiff::SignedDuration`.
  - **The JSONL still means the same thing.** A timestamp serializes as RFC
    3339 UTC (`2026-11-21T12:34:56.5Z`), and the local-time variant still
    carries the offset instead of the `Z` (`2026-11-21T20:34:56.5+08:00`). The
    one difference is the precision of the fraction: `chrono` printed 0, 3, 6 or
    9 fractional digits (`…T12:34:56.500Z`), `jiff` prints the shortest exact
    form (`…T12:34:56.5Z`). A log written by an older fsmon is read without a
    migration step — RFC 3339 in, RFC 3339 out — and the instants are the
    same.
  - **The library type changed with it.** `FileEvent::time` was
    `chrono::DateTime<Utc>` and is now `jiff::Timestamp`. fsmon does not
    re-export `jiff`, so a consumer that names that field needs `jiff = "1"`
    of its own.
- **The time filters are `timefilter` 0.3.0, and a relative filter is now a
  relative filter.** `TimeFilter` grew a second shape: `Absolute { op, time }`
  or `Relative { op, span }`. A relative filter resolves its threshold when it
  is checked instead of freezing it when it is parsed, so `>1h` means "an hour
  ago" at the moment of the check rather than at the moment of the parse.
  - **One query sees one "now".** `fsmon query` and `fsmon changes` resolve
    every relative filter against a single instant and read the whole log
    against it, so a filter cannot drift while the scan runs; `fsmon clean`
    does the same for the entries it keeps.
  - **`=` is gone.** `TimeOp::Eq` was removed — exact nanosecond equality is
    not a useful filter — so `fsmon query --time "=2026-05-01"` now fails with
    `invalid or unsupported comparison operator`. A range says the same thing:
    `>=2026-05-01` together with `<2026-05-02`.
  - **`parse_time` parses absolute times only.** `parse_time("2h")` is an error
    now; `parse_time_now` and `parse_time_at` are the ways to read a relative
    input, and the latter takes the reference instant, so a caller can be
    deterministic.
  - **`format_datetime` returns RFC 3339 UTC** (`2026-11-21T12:34:56Z`) where
    it used to return the local time as `YYYY-MM-DD HH:MM:SS`. Converting to
    the process timezone is the application's business, and `jiff`'s time zone
    types are there for it.
  - **A filter prints itself canonically.** `fsmon clean` reports
    `(time filter: >30d)` for a relative filter and
    `(time filter: <2027-05-01T00:00:00Z)` for an absolute one; it used to
    report the operator and the local time side by side
    (`Gt 2026-08-22 12:00:00`).
- **The size filters are `sizefilter` 0.3.0, and the units are IEC.**
  `KB`/`MB`/`GB` still parse as the binary units they always were (`1GB` is
  1073741824 bytes), `KiB`/`MiB`/`GiB` are accepted as well, and what fsmon
  prints is now the IEC label: a 1024-byte log is `1.0KiB`, not `1.0KB`. The
  hand-written size comparisons are gone; `SizeFilter::matches_u64` answers
  them.
- **`fanotify-fid` 0.9.0.** The default read forms now refuse a stream that
  stops before its last event ends: a truncated batch is
  `FanotifyError::MalformedStream` instead of a partial list of events. A
  kernel `read(2)` returns whole events, so a partial tail is a fault in the
  stream rather than a short read — and fsmon's reader, which used to process
  the prefix of such a batch, now logs the fault and drops the batch. The
  release also fixes the alignment of the buffer the handle syscalls hand the
  kernel, and adds `Mounts::add_unfiltered` for filesystems whose fsid cannot
  be compared (`btrfs` reports one per subvolume); fsmon does not need it —
  resolution goes through the directory-handle cache, and the syscall fallback
  is off.
- **The sibling crates are path dependencies now.** `fanotify-fid`,
  `proc-connector`, `proc-tree`, `sizefilter` and `timefilter` are declared
  with a version _and_ a sibling path, so fsmon builds against the working
  copies of the crates it is developed with instead of against whatever
  crates.io last served.
  - **CI materializes them.** `.github/scripts/fetch-path-deps.sh` takes the
    published crate from crates.io when the required version is there, and the
    matching git tag (or `main`) when it is not.
  - **A checkout no longer builds on its own.** The five repositories have to
    sit next to the fsmon checkout — or the script has to be run. crates.io is
    unaffected: `cargo install fsmon` resolves the versions from the registry.
- **Routine bumps**: `nix` 0.32, `lru` 0.19, `smallvec` 1.16. The dependency
  tree drops from 114 to 94 packages — `chrono` and its platform-specific tail
  (`windows-*`, `wasm-bindgen`, `js-sys`, `core-foundation-sys`) go with it,
  `jiff` and its time zone database come in.

### Documentation

- **The build instructions account for the path dependencies.** Both READMEs now
  say where the sibling repositories have to sit and point at
  `.github/scripts/fetch-path-deps.sh`, and the stale `rustc 1.78.0` line is
  replaced by the MSRV the crate actually declares (1.88).

### Fixed

- **Only one daemon can run at a time.** The singleton lock was a bound Unix
  socket, and reclaiming a socket left behind by a crashed daemon was a
  check-then-act sequence: bind, connect, unlink, bind again. Two daemons
  starting at the same time could both pass it — one of them then failed
  later with `Failed to bind socket at …`, or worse, both kept running.
  - **The lock is a file lock now.** The daemon takes an exclusive `flock(2)`
    on `/run/user/<UID>/fsmon/lock`. The kernel drops the lock when the
    holder dies, so a crashed daemon leaves no stale lock behind, and two
    daemons can no longer both decide that the lock is stale.
  - **The lock file replaces the lock socket.** `fsmon::common::socket::
    lock_socket_path()` is gone; `lock_path()` returns the path of the lock
    file. The command socket (`daemon.sock`) is unchanged.
  - **A rejected configuration leaves nothing behind.** The watchdog
    multiplier is validated before the daemon takes the lock or creates a
    socket, and the command socket is removed on the exit paths that unwind
    nothing.

### Tests

- **The integration tests run the binary Cargo built for them.**
  `env!("CARGO_BIN_EXE_fsmon")` replaces the path derived from `current_exe()`,
  so the tests cannot end up talking to a stale binary left in the target
  directory.
- **The tests that start a daemon give it a runtime directory of their own.**
  The daemon takes its singleton lock in `$XDG_RUNTIME_DIR`, so tests that
  started daemons against the shared runtime directory raced for the lock —
  and the loser failed for a reason that had nothing to do with what the test
  was checking. `tests/watchdog_validation.rs` and
  `tests/crash_recovery.rs` now use a private runtime directory, which also
  makes them work on a CI runner, where `/run/user/<UID>` does not exist and
  cannot be created.

## [0.5.6] - 2026-09-17

No new features: this release is the adaptation to `fanotify-fid` 0.8.0. No
command-line flag, configuration key, query or output format changes, and the set
of reported event types is identical. What changes is what the reader hands
onward, plus three things a user can observe.

### Changed

- **`fanotify-fid` 0.8.0, and with it the reader's job.** The dependency moves to
  the release whose store is read through a borrow and whose resolver only borrows,
  and the migration exposed the architectural half of the same problem: fsmon's
  reader task read kernel events and shipped them to the processor, so it had to
  make every event owned — one deep copy of the handle and the name **per event** —
  purely to satisfy a lifetime. That was the wrong thing to copy: fsmon drops most
  events, and only a rename ever looks at a handle again.
  - **The reader decodes; the processor decides.** `read_fid_events_cached` now
    resolves the batch and returns `Vec<DecodedEvent>` — mask, pid, a resolved path,
    both resolved paths for a rename, the filesystem error, and a count of records
    the library preserved but fsmon cannot read. No handle, no name, no `FidEvent`,
    and no per-event `into_owned`: the reader keeps the bytes while it has them and
    sends what a decision needs. The channel type changed with it (`DecodedBatch`),
    and `process_event_batch` takes decoded records.
  - **An event the cache cannot place is now dropped in the reader instead of
    forwarded pathless.** It could not match a watched path anyway, and the only
    thing forwarding it bought was a `path == ""` test in every downstream stage.
    `DirCache::misses` — the `dir_cache_misses` metric — is the record of it.
  - **`FAN_RENAME` is resolved where the handles are.** Both sides' parent
    directories are looked up in the reader, so `expand_renames` splits a fused
    rename into `MOVED_FROM`/`MOVED_TO` using two paths and touches no handle and no
    cache. `FAN_RENAME` is removed from each half's mask while splitting: the flag
    describes the fused event, and leaving it on made every derived half also report
    itself as `RENAME` — an event type fsmon has no output for, whose path means "the
    old location" on one half and "the new one" on the other.
  - **`DirCacheStore` implements the new trait pair.** Reading goes through
    `PathStore::with_path`, which hands the path to a closure while the entry's lock
    guard is held — so a hit copies nothing, where the old `PathStore::get` returned
    an owned `PathBuf` per event; recording is `PathMemo::remember`/`forget`. Both
    take `&self`, so one `&DirCache` reads and records.
- **The directory-handle cache is keyed by `(fsid, handle)`.** A handle is issued
  _by a filesystem_, so two filesystems can report the same bytes for different
  directories — a cache keyed on the bytes alone can answer a rename with a path
  from the wrong filesystem, and it does so silently. `DirCache` now keys a nested
  map by fsid first, which also keeps a hit allocation-free.
- **MSRV is 1.88** (was 1.85), following `fanotify-fid`.

### Fixed

- **A path-less event is no longer forwarded to every downstream stage.** Before,
  an event whose path could not be recovered travelled onward carrying an empty
  path, and each stage had to test for it. It is now dropped where it is decoded,
  and `dir_cache_misses` is a count of exactly that — events that named something
  fsmon could not place, and that therefore produced no output. This is why the
  metric reads higher than it did; it was never a count of work attempted.
- **`fsmon` no longer requires the dependency to be present as a local path.** It
  is a normal `fanotify-fid = "0.8.0"` requirement against crates.io.

### Tests

The decode step and the cache the rename path depends on are now tested directly,
because neither had a test that could see them before:

- `src/common/dir_cache/tests.rs`: the cache semantics the rename path depends on —
  identical handle bytes on two filesystems stay apart, an unknown fsid is a miss
  rather than a guess, `forget` is scoped to one filesystem, an expired entry cannot
  come back, capacity bounds the whole cache rather than one filesystem, and the
  `PathStore` adapter reads and writes the same entries the cache's own API does.
- `src/common/fid_parser.rs`: direct tests for the decode step — a cached parent
  becomes a path and an unknown one is dropped and counted, both halves of a rename
  are resolved, a rename with one unknown half keeps the half it has, and
  `FS_ERROR`'s code and the unparsed-record count survive the trip.

## [0.5.5] - 2026-09-16

### Added

- **Privilege separation**: `CAP_SYS_ADMIN` is now confined to a forked, seccomp-filtered **fanotify factory** subprocess instead of living in the whole daemon. The factory's only input is `(dirfd[, fan_fd], flags, mask)` passed over `SCM_RIGHTS`; its syscall whitelist is `fanotify_init, fanotify_mark, recvmsg, sendmsg, read, write, close, exit_group`. The main daemon drops to `CapEff=0` + `PR_SET_NO_NEW_PRIVS` after startup, while privileged groups keep reporting real pids (the kernel stores `FANOTIFY_UNPRIV` on the group object, not the process).
- **Hardened systemd unit**: `fsmon init --service` now generates a unit with `User=`, `AmbientCapabilities=CAP_SYS_ADMIN`, `CapabilityBoundingSet=CAP_SYS_ADMIN`, `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=read-only`, `ReadWritePaths=` limited to store/log/runtime dirs, and `SystemCallFilter=@system-service fanotify_init fanotify_mark` (the two fanotify syscalls are not part of `@system-service`). `PrivateTmp=` is intentionally absent.

### Changed

- **Capability probe replaces `check_root()`**: privilege is detected with the kernel's own `fanotify_init(FAN_UNLIMITED_MARKS)` check (accurate inside user namespaces, unlike `capget()`). Without `CAP_SYS_ADMIN` the daemon now fails loudly instead of silently recording `pid: 0`. Set `FSMON_ALLOW_UNPRIVILEGED=1` to accept the degraded mode.
- Groups are created with `FAN_UNLIMITED_MARKS` when privileged, lifting the per-uid `max_user_marks` cap.

### Fixed

- **A missing capability now exits 2 instead of 1**: the privilege failure is raised as a `PermanentStartupError`, which `fsmon daemon` maps to exit code 2 — the code the generated unit lists in `RestartPreventExitStatus`. Previously it exited 1, so systemd retried a condition no restart can fix, burning through `StartLimitBurst` before giving up.
- **The fanotify factory no longer inherits the daemon's descriptors**: it used to hold the event log, the command-socket listener, the proc-connector socket and epoll fds for its whole life. The child now moves its socketpair end to fd 3 and closes everything above it (one `close_range` call, with a bounded `close` loop as fallback) before installing its seccomp filter. A `CAP_SYS_ADMIN` process should hold nothing it never uses.
- **Recursive marking batches its factory requests**: `mark_recursive_with_depth` used to issue one IPC round-trip per directory. It now fills batches of up to 63 directory fds (`MAX_DIRS_PER_MARK`) and flushes at every BFS depth boundary — so a wide tree costs far fewer round-trips, while a narrow deep tree degrades to one request per level instead of leaving its deepest directories unmarked until the walk ends. Measured on a 5021-directory tree, `fsmon add -r`: 0.386s -> ~0.14s.
- **Silent path-resolution degradation is observable**: the directory-handle cache counts misses (`dir_cache_misses` in `fsmon health` and the periodic metrics line). `open_by_handle_at` is never attempted — `CAP_DAC_READ_SEARCH` is deliberately not requested, and the resolver is passed an empty mount-fd slice so the fallback fails with zero syscalls.
- **Rename events are no longer dropped**: `FAN_RENAME` was not handled at all, so a rename arriving with that bit set (from a hand-built mask, or a future default change) carried no path and was discarded by path matching. It is now expanded into a `MOVED_FROM` for the old location and a `MOVED_TO` for the new one, so every downstream rule — new-subdirectory marking, canonical-root cleanup, path matching — works unchanged. Both sides come from the single fused event, so a rename that leaves the watched tree is still attributed in full, which pairing `MOVED_FROM`/`MOVED_TO` cannot do. The default mask now uses `FAN_RENAME` in place of that pair.
- **Directory handles are cached during the marking walk**: `mark_recursive_with_depth` now stores each directory's handle while it holds the descriptor open (`handle_from_fd`, requiring no privilege) instead of leaving it to a second by-path traversal. Rename records carry parent-directory handles and nothing else, so a handle missing from the cache meant a rename that could not be placed; priming it from the walk removes that cold-start gap and drops one full tree walk per monitored path (`dir_cache::cache_recursive` is gone).
- **Canonical-root cleanup works on recursive watches**: the check compared the event's own path against the canonical roots while the handler was called with the _watched_ path, so for a recursive watch the two never matched. It now keys on the root itself, and a root renamed out of the tree is reachable at all — previously no watched path was a prefix of it, so `matching_path` returned `None` and the daemon kept watching a path that no longer existed.
- **`check_pending` no longer spins forever**: on `add_path` failure the entry was removed and re-appended, so the loop index never advanced. A failure that cannot change (no fanotify factory, for instance) hung the caller; it is now a single pass per call.
- **`StartLimitIntervalSec` moved to `[Unit]`**: systemd has ignored it in `[Service]` since v229, so the generated unit silently lost its restart-rate policy. `systemd-analyze verify` is clean on the result.
- **`FS_ERROR` records carry the error**: `FileEvent.fs_error` is `Option<(i32, u32)>` — negative errno plus the count of errors the kernel merged. Omitted for every other event type, so existing JSONL output is byte-for-byte unchanged. Loss counters for unplaceable renames and unparsed info records appear in the metrics line as `lost(rename/unparsed)=N/M`.
- **`fanotify-fid` 0.7.1**: the dependency moves to the release that stops dropping info record types 4/5/6/7/10/12 fsmon did not depend on the dropped records by construction, so this is a prerequisite for the rename handling above rather than a behaviour change on its own.

## [0.5.4] - 2026-08-03

### Changed

- **Dependency reduction**: transitive dependencies trimmed from 140 to 114 packages. Removed `fs2` (dead dependency), `libsystemd` (replaced with a minimal pure-std `sd_notify` implementation), and `moka` (replaced with a bounded `Mutex<HashMap>` TTL cache for directory handles). `tokio` now enables only the features fsmon actually uses instead of `full`, and `inotify` no longer pulls the tokio stream integration.

## [0.5.3] - 2026-08-02

### Changed

- **Event-driven process tracking** (proc-tree 0.6 migration): process topology is maintained by the cn_proc event stream (fork/exec/exit) instead of periodic `/proc` snapshots — no polling, no recursive `/proc` scanning. The one-shot `/proc` scan now serves only as the bootstrap baseline, with comm/uid enrichment.
- **Quantified event-loss detection**: per-CPU message sequences from proc-connector v0.3 drive exact cursors and report the lost sequence range on a jump.
- **Path resolution delegated to fanotify-fid v0.7**: batch-internal handle propagation, cache tiers and the `open_by_handle_at` fallback are now upstream; fsmon supplies only its bounded moka cache.
- **`proc_ttl_secs` semantics**: time-based TTL replaced by a bounded tombstone history (65536 generations).

### Fixed

- **comm for live processes**: cn_proc `Comm` enrichment now applies after the event batch, so the spawned process exists in the tracker first.
- **ppid for event-driven parents**: parent edges attach even when the parent node is provisional (identity pending) — a fork event's parent-child relation is authoritative.
- PID-reuse verification removed: generation-safe `ProcessKey`s make it unnecessary.

### Notes

- Kernel limitation: cn_proc emits `COMM` events only on `prctl(PR_SET_NAME)`, never on `exec` — short-lived processes have empty `comm`/`cmd` fields (see README "Known Limitations").
- Dependencies (proc-tree / proc-connector / fanotify-fid / sizefilter / timefilter) are local path dependencies in this release; switch to crates.io versions when publishing.

## [0.5.2] - 2026-07-27

### Added

- **`init --completions` / `init -c`**: Generate man pages (via `clap_mangen`) and shell completion scripts for bash, fish, zsh (via `clap_complete`) and nushell (via `clap_complete_nushell`) to standard per-shell directories
- **`monitored --paths-only`**: New flag replacing hidden `list-monitored-paths` subcommand, outputs one path per line for shell completion use

### Changed

- **`about`/`long_about` split**: Shortened `-h` to one-liner per command, moved detailed docs to `--help` only — man page NAME sections are now clean and standard
- **Duplicate detection**: Man pages and completion scripts now check existence before regenerating, printing `Exists <type>: <path>` (consistent with config and service behavior)
- **Ownership safety**: Man pages and completion scripts are now `chown_to_original_user` when created via sudo, matching the existing behavior for config files

### Removed

- **Hidden `Completions` subcommand**: Fully replaced by `init -c`
- **Hidden `ListMonitoredPaths` subcommand**: Replaced by `monitored --paths-only`

### Fixed

- **Output blank lines**: `init -c` and `init -cs` now consistently separate config/service/man-pages/completions sections with blank lines
- **Man page stale files**: Man pages for removed/hidden subcommands are no longer generated

## [0.5.1] - 2026-06-30

### Changed

- **Improved help system**: Redesigned `-h` and `--help` to show different levels of detail:
  - `-h`: Shows summary with Note about cargo install, config paths, and command list
  - `--help`: Shows detailed usage examples for all commands
  - Added color coding: yellow for section headers (Usage, Commands, Options), green for command examples
  - All subcommands now follow the same `-h`/`--help` pattern

- **Simplified permission error messages**:
  - `fsmon daemon`: Now shows simple "fanotify requires root privileges, please run with sudo"
  - `fsmon init --service`: Shows "Try: sudo fsmon init --service"
  - Removed verbose cargo install detection hints from runtime errors

- **Unified color system**: Centralized all ANSI color codes in `color.rs`:
  - `[DEBUG]`: Yellow
  - `[INFO]`: Green
  - `[WARNING]`: Yellow
  - `[ERROR]`: Red
  - All log output now uses consistent macros: `debug_log!`, `info_log!`, `warning_log!`, `error_log!`
  - Help text colors: yellow for headers, green for commands

### Added

- **Cargo install note**: Added prominent note in `-h` output reminding users to copy binary to `/usr/local/bin` if installed via `cargo install`
- **Health subcommand help**: Added `HelpTopic::Health` with detailed description for `--help` output
- **Color module** (`color.rs`): New centralized color management with ANSI codes and macros

## [0.5.0] - 2026-06-30

### Changed

- **proc-tree format adaptation**: Adapted to `proc-tree` crate API changes. `FileEvent` struct has breaking changes:
  - Added `comm` field (process name), separated from `cmd` (full command line)
  - Changed `chain` field from `String` (format: `"pid|comm|user;..."`) to `Vec<proc_tree::ProcessLink>` structured type
  - Internal API migrated from `build_chain_string` to `build_chain_links`
  - `chains_contain` function signature changed from `&str` to `&[proc_tree::ProcessLink]`

**⚠️ Breaking Change**: JSONL log format changed — `chain` is now a JSON array instead of a string, and `comm` field is added. Old log files can still be parsed (`chain` field uses `#[serde(default)]` for backward compatibility).

## [0.4.16] - 2026-06-29

### Added

- **Public type Debug implementations**: Added `Debug` trait implementations for 17 public types that were missing them, and added `PartialEq` and `Eq` traits to `FileEvent`. This fixes Rust API Guidelines violations for C-DEBUG and C-COMMON-TRAITS.

### Fixed

- **Dependency API adaptation**: Adapted to new APIs for 5 dependency crates:
  - `SizeFilter`: `filter.op` → `filter.op()`, `filter.bytes` → `filter.bytes()`
  - `TimeFilter`: `f.time` → `f.time()`, `f.op` → `f.op()`
  - `FidEvent`: `ev.path` → `ev.path()`, `ev.mask` → `ev.mask()`, `ev.pid` → `ev.pid()`
  - `ProcessInfo`: `info.cmd` → `info.cmd()`, `info.user` → `info.user()`, etc.
  - Used constructors instead of struct literals
  - Fixed clippy warnings

- **Default implementations**: Added `Default` implementations for `PathOptions` and `MonitorConfig` structs, and added `rust-version` and documentation to `Cargo.toml`.

- **Error type improvements**: Added dedicated `ParseEventTypeError` error type for `EventType::from_str` and implemented `Display` trait for `FileEvent`. Fixes Rust API Guidelines violations for C-GOOD-ERR and C-CONV-TRAITS.

### Refactored

- **CdTarget enum**: Refactored `cmd_cd` function from multiple boolean parameters to `CdTarget` enum with variants `Log`, `Monitored`, and `Config`. Provides `from_args` method for backward compatibility. Fixes C-CUSTOM-TYPE violation.

### Documentation

- **Safety documentation**: Added `# Safety` documentation for unsafe code in `flush_and_sync_dirty_logs()` and `fchown_to_user()` functions, explaining safety guarantees and error handling. Fixes C-FAILURE violation.

- **Crate-level documentation**: Added detailed crate-level documentation to `lib.rs` with overview, usage examples, and module structure. Added documentation examples to `Config`, `FileEvent`, `PathOptions`, `MonitorConfig`, and `Monitor` types. Fixes C-CRATE-DOC and C-EXAMPLE violations.

- **API examples and errors**: Added examples to `DaemonLock`, `SocketCmd`, `Query`, `Watchdog`, and `MetricsRegistry`. Added `# Errors` documentation to `DaemonLock::acquire()`, `Config::load()`, `Monitored::save()`, `Monitor::new()`, and `send_cmd()`. Improves C-EXAMPLE and C-FAILURE compliance.

- **Rust API Guidelines audit report**: Added comprehensive audit report (`audit_report.md`) documenting API Guidelines compliance. Updated report with completed documentation fixes, improving compliance from 83.3% to 87.5%.

### Chore

- **Cargo.lock added**: Added `Cargo.lock` to version control for reproducible builds.
- **Code formatting**: Applied `cargo fmt` across codebase for consistent style.

## [0.4.15] - 2026-06-23

### Security

- **Environment variable injection hardened**: When running as root (via sudo), fsmon now
  verifies that `SUDO_USER` matches the username for `SUDO_UID` before trusting these
  environment variables. Previously, an attacker could set `SUDO_UID=9999` to impersonate
  a different user. Now mismatched variables are ignored and fsmon falls back to the
  HOME directory owner.
- **Symlink attack prevention**: Added symlink checks throughout the codebase:
  - Log file cleaning refuses to process symlinks (prevents replacing symlink targets)
  - Directory monitoring skips symlinks in recursive traversal
  - `fsmon add` displays symlink targets for transparency
- **Path blacklist enforcement**: `fsmon add` now checks paths against the security
  blacklist _before_ resolution, preventing `/proc/self` from being resolved to
  `/proc/<PID>` and bypassing the check.
- **TOCTOU race conditions eliminated**: Replaced path-based operations with fd-based
  operations for:
  - Directory marking (`open_dir_safe` + `mark_directory_at`)
  - File writing (`O_NOFOLLOW` flag)
  - File existence checks (removed `path.exists()` calls)
- **Secure temporary files**: Uses the `tempfile` crate for log rotation, creating files
  with restrictive 0600 permissions by default.
- **Subscribe path validation**: Added security checks for paths received via the
  subscribe socket protocol.

### Added

- **`--max-depth` option**: Limit recursion depth when monitoring directories recursively.
  Useful for preventing resource exhaustion on deep directory trees.
  ```
  fsmon add _global --path /tmp/test -r --max-depth 3
  fsmon add _global --path /tmp/test -r --max-depth 0  # root directory only
  ```

### Fixed

- **Daemon directory permissions**: Runtime directories (e.g. `/run/user/<UID>/fsmon/`)
  are now created with 0700 permissions and proper ownership, preventing unauthorized
  access to daemon sockets and lock files.
- **Externally deleted log files**: When a log file is deleted while the daemon is running
  (e.g. by logrotate or manual cleanup), the daemon now detects this via `fstat` and
  automatically recreates the file on the next write. Previously, events were silently
  lost.
- **Deep directory recursion**: Replaced recursive directory traversal with iterative
  BFS (breadth-first search) to prevent stack overflow on deeply nested directory trees.

## [0.4.14] - 2026-06-14

### Fixed

- **Log file chown ENOENT race**: Replaced path-based `chown` with fd-based `fchown` in
  `open_log_file`. Previously, if a log file was deleted between `open()` and `chown()`,
  the daemon would fail with ENOENT and the file would remain owned by root. Now `fchown`
  operates on the file descriptor directly, eliminating the TOCTOU race.
- **Deep directory pending paths**: `setup_inotify_watches` now uses incremental mode
  instead of clearing the watches vector on every call. Previously, watches added by
  `on_new_subdirectory` during inotify event processing were lost, causing events from
  those watches to be silently ignored.
- **Size filter without operator**: `fsmon clean --size 100MB` and `size = "100MB"` in
  config files now work automatically (treated as `>=100MB`). Previously, omitting the
  operator caused "size filter must start with an operator" error.

## [0.4.13] - 2026-06-09

### Added

- **`fsmon cd -c`**: open a subshell in the config directory (`~/.config/fsmon/`).
  Consistent with `-l` (log dir) and `-m` (monitored dir) — all three flags
  now spawn a subshell in the respective directory.

## [0.4.12] - 2026-06-09

### Added

- **Command aliases**: All subcommands now support short aliases for faster typing:
  - `daemon` → `d`
  - `add` → `a`
  - `remove` → `r`
  - `monitored` → `m`
  - `query` → `q`
  - `clean` → `cl`
  - `changes` → `ch`
  - `init` → `i`
  - `health` → `h`
  - `cd` (no alias, already short)
- Aliases are displayed in `--help` output for discoverability.
- **Version flag**: Both `-v` and `-V` now work for `--version` (previously only `-V`).
- **Zellij-style colors**: Help output uses yellow headers and green literals (matching zellij's style).

### Fixed

- **Event type validation**: `fsmon add` now rejects invalid event types (e.g. `INVALID_TYPE`) with an error instead of silently accepting them.
- **Subscribe protocol deadlock**: Server-side `accept_socket_connection` now breaks the read loop after parsing a complete JSON object, preventing deadlock when the client waits for a response before sending more data.
- **Subscribe examples socket path**: Fixed socket path in `extensions/examples/subscribe.py` and `subscribe.sh` from `/tmp/fsmon-<UID>.sock` to `/run/user/<UID>/fsmon/daemon.sock`.
- **`--recursive` flag**: Added long option `--recursive` for `-r` flag in `fsmon add`.
- **Help output duplication**: Removed duplicate content from `long_about` that was shown alongside clap-generated Usage/Arguments/Options.

### Changed

- **Simplified help descriptions**: `long_about` now only contains supplementary info, not repeating the short `about` description.
- **Removed root after_help**: Quick-start examples removed from main `--help` (available in subcommand `-h` instead).
- **Enabled clap color feature**: Added `color` feature to clap dependency for styled terminal output.

### Documentation

- Updated README.md and README.zh-CN.md with command alias tables.

## [0.4.11] - 2026-06-08

### Removed

- **Eliminated all `unsafe` code**: Replaced `unsafe { libc::kill(...) }` in test harness with safe `nix::sys::signal::kill()`. The project now contains zero `unsafe` blocks.

### Changed

- **Unified CLI naming convention**: All CLI flags now follow `[section] field → --section-field` pattern.
  - `--disk-min-free` → `--logging-disk-free`
  - `--local-time` → `--logging-local-time`
  - `--channel-capacity` → `--cache-channel`
  - `--subscribe-buf` → `--cache-subscribe`
  - `--buffer-size` → `--cache-buffer`
- **Removed dead `--cache-stats-interval` / `stats_interval_secs`**: This parameter was defined but never used in the event loop. Use `--metrics-interval` for periodic status reports.
- **Added missing config↔CLI parity**:
  - Added `[daemon]` config section with `debug` and `metrics_interval` (previously CLI-only)
  - Added `[cache] buffer_size` config option (previously CLI-only as `--buffer-size`)
- **Socket path hardcoded to XDG_RUNTIME_DIR**: Removed `[socket]` config section and `SocketConfig` struct. Socket paths are now:
  - Command socket: `/run/user/<UID>/fsmon/daemon.sock`
  - Singleton lock: `/run/user/<UID>/fsmon/lock.sock`
  - Follows XDG Base Directory Specification (`$XDG_RUNTIME_DIR`)
  - More secure: runtime dir is 0700 per-user, no world-writable `/tmp/`
  - No cleanup risk from `tmpwatch` or `systemd-tmpfiles`
  - Hardcoded (not configurable, no CLI flag) — consistent with other Linux user daemons (systemd, D-Bus, PipeWire)
- **Daemon startup output**: Now prints both singleton lock and command socket paths

## [0.4.10] - 2026-06-07

### Added

- **Benchmark suite** (`benchmark/`): complete performance and correctness test framework
  - event correctness tests (create/modify/delete/move/recursive/stress)
  - post-processing performance tests (query/clean)
  - perf collection scripts (`perf/stress.sh`, `perf/query.sh`, `perf/clean.sh`)
  - Shared config `common.sh`: reads paths from `fsmon.toml`, no hardcoded paths
  - Each script manages its own daemon lifecycle

### Changed

- **Removed `--sync-interval` / `sync_interval_secs` config**: Log files are now flushed and synced to disk every 1 second automatically.
  - Previously, data stayed in BufWriter until buffer full or daemon exit, causing empty log files during runtime.
  - Now: `BufWriter → flush() → OS buffer → fdatasync() → Disk` every second.
  - Simpler configuration: one less knob to tune.
- **`fsmon monitored` human-readable output**: Replaced JSONL output with a structured, human-readable format.
  - Shows process groups with clear headers (`Process: <cmd>`).
  - Lists paths with details (recursive/non-recursive, event types, size filters).
  - Displays all event types when fewer than 14 are selected; shows all 14 when all are selected.
  - Example output:
    ```
    === Monitored Paths ===

    Process: nginx
      /var/www/myapp (recursive, types: MODIFY, CREATE)
    ```
- **Project structure reorganized**: Moved all implementation code from `src/` root to `src/common/` module.
  - Created minimal `src/lib.rs` (3 lines) that only re-exports `pub mod common`.
  - All `use fsmon::xxx` imports changed to `use fsmon::common::xxx`.
  - No `#[path]` hacks — clean module hierarchy.
- **Test files renamed**: Removed meaningless `p1_` prefix from integration tests.
- **CLI hint improved**: `fsmon add` and socket error messages more user-friendly.

## [0.4.9] - 2026-06-06

### Fixed

- **`proc_tree::proc::read_proc_status_fields` removed**: The published `proc-tree` crate (v0.1.1) only exports `parse_proc_entry`, not `read_proc_status_fields`. Updated `utils.rs` to use `parse_proc_entry` directly, simplifying the fallback logic.

### Changed

- **`Monitor` struct refactored**: Extracted 30+ flat fields into three cohesive sub-structs:
  - `FanotifyState`: `groups`, `path_to_group`, `dir_cache`, `shared_dir_cache`
  - `InotifyState`: `inotify`, `watches`, `pending_paths`, `temp_parent_marks`
  - `ProcessState`: `cache`, `tree`
  - Pure structural refactoring, no logic changes.
- **`live_path.rs` split**: 929 lines → three focused modules:
  - `live_path.rs` (411 lines): `add_path`, `remove_path`, `check_disk_space`
  - `dir_watcher.rs` (289 lines): inotify setup, event handling, pending paths
  - `temp_marks.rs` (163 lines): temporary parent mark lifecycle
- **`Monitor::new()` simplified**: Removed `from_config()` wrapper and `#[allow(clippy::too_many_arguments)]`. `new()` now takes `MonitorConfig` directly. Added `MonitorConfig::default_for_test()` for test convenience.
- **`FileLogWriter` file handle caching**: Added `handles: HashMap<PathBuf, BufWriter<File>>` (max 64) to avoid open+close per event. `get_or_open()` reuses existing handles, `sync_dirty_logs()` uses cached handles when available.
- **`handle_proc_events` return type**: Changed from `bool` to `()` — callers never checked the return value.
- **Proc connector drain dedup**: `proc_readable` branch now calls `drain_proc_conn()` instead of inline match loop.

## [0.4.8] - 2026-06-05

### Changed

- **Process cache refactored to use `proc-tree` crate**: Major simplification of process cache internals
  - **`proc-tree` integration**: Added `proc-tree` as dependency, replacing custom moka-based process cache implementation
  - **`proc_cache.rs` simplified**: From ~580 lines to 83 lines, now only handles proc-connector byte parsing and constants
  - **Removed wrapper functions**: Eliminated `snapshot_process_tree()`, `is_descendant()`, `build_chain()`, `CacheParams`, `new_cache_with()`, `new_pid_tree_with()` wrappers
  - **Direct trait usage**: Callers now use `proc_tree::snapshot`, `proc_tree::is_descendant`, `proc_tree::build_chain` directly
  - **Removed duplicate utilities**: Cleaned up `utils.rs` by removing `read_proc_comm`, `read_proc_status_fields`, `uid_to_username` (now in proc-tree)
  - **Type aliases removed**: `PidTree` and `ProcCache` type aliases replaced with direct `DefaultCache`/`DefaultTree` imports
  - **moka retained for dir_cache**: `moka` still used for directory cache (separate concern from process cache)
  - Net result: -543 lines removed, +100 lines added. All 242 tests pass.

## [0.4.7] - 2026-06-05

### Fixed

- **Watchdog liveness detection**: Moved heartbeat from separate tokio task into the main event loop (`tokio::select!`). Previously the watchdog was a standalone task that kept sending `WATCHDOG=1` regardless of whether the main loop was responsive. If a synchronous operation blocked the main loop (e.g., `fs::metadata` on NFS), systemd couldn't detect the hang because heartbeats continued. Now the heartbeat is a tick branch in `select!` — if the main loop blocks, the tick can't be polled, heartbeats stop, and systemd restarts the service.
  - `watchdog.rs`: Removed `start()` task spawn, added `send_heartbeat()` method
  - `monitor/mod.rs`: Added `heartbeat_tick` branch to main `select!` loop

### Changed

- **Docs**: Updated README file trees to reflect current source structure (added `watchdog.rs`, `cli.rs`, `config/` directory, `monitor/init.rs`, `monitor/tests.rs`, `bin/tests/`)

## [0.4.6] - 2026-06-05

### Changed

- **Code quality refactoring**: Comprehensive cleanup based on thermal-nuclear code review
  - **TimeFilter methods**: Extracted `matches()`, `is_lower_bound()`, `is_upper_bound()` methods, eliminating 30+ lines of duplicated match blocks across `query.rs` and `clean.rs`
  - **PID status reading dedup**: Removed duplicate `read_proc_info` in `proc_cache.rs`, now reuses `utils::read_proc_status_fields`
  - **`query.rs` split**: 1078 lines → `query/core.rs` (300 lines) + `query/tests.rs` (750 lines)
  - **`clean.rs` split**: 1014 lines → `clean/core.rs` (230 lines) + `clean/tests.rs` (780 lines)
  - **PathEntry → PathOptions conversion unified**: Added `TryFrom<&PathEntry> for PathOptions` impl, eliminating 4 duplicated conversion blocks
  - **chown logic unified**: `chown_to_original_user` now delegates to `chown_to_user` for single source of truth
  - **Unused code cleanup**: Removed dead imports and unused skeleton modules
- **Structural refactoring**: Major code quality improvements for maintainability and readability
  - **Config module**: Moved from flat `config.rs` to `config/` directory structure for consistency
  - **Monitor event loop**: Extracted `run()` into focused helper methods (`matches_process_tree()`, `handle_canonical_root_deleted()`, etc.)
  - **FsGroup storage**: Replaced `Vec<FsGroup>` with `SlotMap` to eliminate index fixup logic and improve safety
  - **Helper extraction**: Added `path_matches()` and `collect_matching_entries()` helpers to reduce code duplication
  - **Debug logging**: Extracted `debug_log!` macro, replacing 31 debug sites with consistent macro calls
  - **MonitorConfig**: Inlined `MonitorConfig` struct, made `new()` private for better encapsulation
  - **Test organization**: Unified test structure by inlining all unit tests and moving CLI tests to `tests/cli_tests.rs`

### Fixed

- **Singleton lock**: Replaced `flock` with Unix socket for daemon singleton lock to improve reliability
- **Lock file permissions**: Explicitly set `chmod 666` after creating lock file to prevent permission issues
- **Watchdog tests**: Handled `Permission denied` in watchdog validation tests for proper CI execution
- **Daemon restart**: Removed `chown` on daemon lock file to prevent permission denied errors on restart
- **Clippy warnings**: Resolved `module_inception` warning to pass CI checks
- **CLI socket communication (two bugs)**:
  1. **Half-close**: `send_cmd()` did not shut down the write end after sending the command. The server's `read_line` loop blocked waiting for more data, never got EOF, and never sent a response. Added `writer.shutdown(Shutdown::Write)` after flush.
  2. **Response parsing**: Client parsed response as `SocketResponse` but server sends `Result<SocketResponse, SocketError>` (with `Ok`/`Err` wrapper). Client now parses the `Result` type directly.
  - Affected commands: `fsmon health`, `fsmon add` (daemon notification), `fsmon remove` (daemon notification), and all CLI→daemon socket commands.

### Chore

- **Cleanup**: Removed temporary plan/todo files and unused skeleton modules
- **Formatting**: Applied `cargo fmt` across codebase for consistent style
- **Dead code**: Removed unused `debug_log` method and macro

### Test

- All 387 existing tests pass with zero warnings
- No behavioral changes — pure refactoring

## [0.4.5] - 2026-06-04

### Added

- **systemd watchdog integration**: Periodic `WATCHDOG=1` notifications to prevent systemd from restarting the service
  - `--watchdog-interval SECS`: Heartbeat interval in seconds (default: disabled)
  - `--watchdog-multiplier N`: Timeout multiplier (default: 2), `WatchdogSec = interval × multiplier`
  - Config file: `[watchdog]` section with `interval_secs` and `multiplier`
  - Daemon refuses to start if multiplier ≤ 1
  - Tests: 16 unit tests, 10 integration tests
- **Metrics improvements**: All counters now available in `--metrics-interval` output
  - New counters: subscribers, monitored_paths, pending_paths, disk_buffer_events, events by type/cmd
  - Zero overhead when `--metrics-interval` is disabled
  - 37 metrics unit tests added

### Changed

- **Unified systemd integration**: All sd_notify calls now use libsystemd
  - Removed hand-written socket code from `file_writer.rs`
  - Use `libsystemd::daemon::notify` for READY=1 and WATCHDOG=1 signals
  - Added `sd_notify` helper function for consistent usage
- **Default config file**: All parameters documented with strict annotations
  - Watchdog multiplier MUST be > 1 warning
  - Clear section separators and CLI flag references for every option
- **`DaemonOptions` struct**: Grouped daemon command parameters to satisfy clippy

### Fixed

- **Lock file ownership**: Lock file chowned to original user when daemon runs as root
- **Doc-code mismatches**: Corrected README, README.zh-CN, and socket.rs documentation
- **Clippy warnings**: Removed needless raw string hashes, fixed stale doc comments
- **Multiplier validation**: Daemon rejects multiplier ≤ 1 regardless of watchdog enabled state

### Test

- Watchdog configuration tests (`p1_watchdog.rs`): 16 tests for config parsing, CLI args, merge priority
- Watchdog validation tests (`p1_watchdog_validation.rs`): 10 tests for daemon startup rejection
- Metrics unit tests: 37 tests covering all counter operations

## [0.4.4] - 2026-06-04

### Changed

- **Socket protocol upgraded from TOML to JSON**: Type-safe Socket protocol refactoring for improved maintainability and type safety
  - `SocketCmd` changed from string command to enum type, supporting `Add`, `Remove`, `Health`, `Subscribe`, `Metrics` commands
  - `SocketResp` struct changed to `SocketResponse` enum, supporting `Ok`, `Health`, `Error`, `Events` response types
  - `ErrorKind` changed to `SocketError` enum (Permanent/Transient)
  - Protocol format upgraded from TOML to JSON, using `serde_json` instead of `toml`
  - Updated daemon-side `socket_handler.rs` code to support new enum types
  - Updated CLI-side `add.rs`, `remove.rs`, `health.rs` code to use new type-safe API
  - Updated all test cases
- **Extensions examples updated**: Adapted to new JSON protocol format
  - `subscribe.sh`: Send JSON commands
  - `subscribe.py`: Send JSON commands, updated response checks
  - `README.md`: Updated protocol description

### Fixed

- **Improved error handling**: Replaced `unwrap()` with proper error propagation in `AsyncPolyfill::await_()`
- **Code style**: Merged nested or-patterns in `fid_parser.rs` for better readability

### Documentation

- **Added protocol semantic documentation comments**: Improved Socket protocol documentation

## [0.4.3] - 2026-06-04

### Changed

- **Upgraded `nix` from 0.29 to 0.31**: leverages new `OwnedFd`-returning API for
  `dup()` and `open()`, eliminating 2 `unsafe` blocks in `reader.rs`.
- **Wrapped `libc::sysconf` unsafe call** in `clock_ticks_per_sec()` helper
  function (`proc_cache.rs`). Contains the only remaining `unsafe` in a single
  well-documented function with a fallback default of 100 (common Linux value).

## [0.4.2] - 2026-06-01

### Added

- **Independent integration test suite** (`tests/`) with shared `tests/common/` harness
  - `p1_cli.rs` — 22 CLI end-to-end tests (add/monitored/remove/query/changes/clean)
  - `p1_monitor.rs` — 8 event parsing, serialization, and EventType completeness tests
  - `p1_crash_recovery.rs` — 12 crash recovery tests (DaemonLock, atomic writes, config resilience, log truncation)
  - `p1_utils.rs` — 16 utility function tests (parse_size, parse_size_filter, parse_time_filter)
  - `tests/README.md` — test index with run commands and layering guide
- **GitHub Actions CI workflow** (`.github/workflows/ci.yml`)
  - Build + unit tests + integration tests on every push/PR
  - `cargo fmt --check` and `cargo clippy -- -D warnings`
- **GitHub Actions Benchmark workflow** (`.github/workflows/bench.yml`)
  - Release build + binary size measurement + smoke test
- **`--metrics` daemon flag**: periodic one-line status report to stderr
  - Reports uptime, RSS (MB), cache sizes (dir/proc/pid-tree/file-size), and reader task health (total/alive/gave-up)
  - Independent of `--debug`; designed for production monitoring via grep/awk
- **`p1_metrics.rs`** — 3 output format validation tests

### Changed

- **Cache stats moved from `--debug` to `--metrics`**
  - `--debug` now only controls event-level tracing (matching, routing, reader lifecycle)
  - `--cache-stats-interval` and `--debug` no longer required for periodic cache reporting
- `cargo fmt` applied to all source files for consistent formatting

## [0.4.1] - 2026-05-30

### Added

- **Minimal extension examples**: 4 scripts covering the 2 data exit points —
  `read-jsonl.{sh,py}` for persistent JSONL files and `subscribe.{sh,py}` for
  real-time Unix socket streaming. Each exit point has symmetric Shell and Python
  implementations under `examples/`.

### Changed

- **Extensions reorganized**: removed all downstream bridge scripts (Kafka
  producer, Elasticsearch bulk indexer, InfluxDB line protocol, S3 archiver)
  and the TCP /metrics HTTP listener. Extensions consolidated from 4
  subdirectories into a single `examples/` directory with 4 minimal scripts.
  Simplifies the project surface to its core: JSONL file output and Unix socket
  subscribe stream.
- **`extensions/README.md`**: simplified to English-only, documenting the 2
  data exit points with minimal examples.
- **clippy clean**: fixed all clippy warnings across all source files
  (`collapsible_if`, `new_without_default`, `redundant_closure`, `for_kv_map`,
  `unnecessary_sort_by`, `let_and_return`, `useless_vec`). Zero warnings on
  `cargo clippy --all-targets`.

### Fixed

- **subscribe.py buffering bug**: the extension example `subscribe.py` mixed
  `sock.recv(1)` with `sock.makefile("r")`, which caused the buffered reader to
  miss JSONL events that arrived after the TOML handshake. Replaced with unified
  `sock.makefile("rb")` for both response parsing and event streaming.
- **query/changes ignore `local_time` config**: `fsmon query` and `fsmon changes`
  always output UTC timestamps regardless of the `logging.local_time` setting.
  Fixed by threading the `local_time` flag through `Query::new()` and using
  `to_jsonl_string_local()` when enabled. Now query, changes, log files, and
  subscribe streams all consistently respect the configured timezone.
- **monitored.jsonl non-atomic save**: `Monitored::save()` used `File::create`
  which truncates the file before writing, leaving a corrupted store on crash,
  power loss, or `kill -9`. Replaced with temp-file + `sync_all` + `rename` —
  POSIX guarantees atomic rename, so the original file stays intact until the
  new content is fully written and synced.
- **Extension script bugfixes**: corrected subscribe protocol handshake in both
  Shell (`subscribe.sh`) and Python (`subscribe.py`) examples; fixed
  `Elasticsearch()` constructor exception on ES 9.x with try/except wrapper;
  fixed `s3 client` hang with `connect_timeout` when no AWS credentials present;
  fixed `admin.py --socket` parameter being silently ignored; fixed
  `fsmon-log-tail.py` default log path from `/var/log/fsmon` to
  `~/.local/state/fsmon`.
- **Subscribe protocol**: runtime validation fixes for subscribe command payload
  and TOML header parsing.

### Removed

- **TCP /metrics HTTP listener**: `--metrics-listen` CLI flag and `[metrics]`
  config section removed. The socket `cmd="metrics"` command still returns
  Prometheus text format — just not via a separate TCP port. This simplifies
  the daemon's network surface.
- **All downstream bridge extensions**: Kafka, Elasticsearch, InfluxDB, and S3
  bridge scripts removed. These were downstream-specific and better maintained
  separately. The 2 data exits (JSONL files + Unix socket subscribe) are
  universal and tool-agnostic.
- **`regex` dependency**: removed unused crate from `Cargo.toml`.
- **Dead code**: removed `EXIT_CONFIG` constant, `format_prometheus` function,
  `new_cache`/`new_pid_tree` methods, `CounterVec::name`/`help` and
  `IntGauge::name`/`help` fields, `socket::listen`, `PathParams::new`, unused
  field, redundant re-export, and unnecessary thin wrappers.

## [0.4.0] - 2026-05-29

### Added

- **`fsmon cd` flags**: `-m`/`--monitored` and `-l`/`--logging` flags to
  cd directly to the monitored store or logging directory. `-m` auto-creates
  the monitored directory and an empty store on first use.
- **Unified broadcast event stream**: all events flow through a single
  `tokio::sync::broadcast` channel inside the daemon. File writing, subscribe,
  and metrics all consume from the same stream — no duplicated work, consistent
  ordering, zero-copy cloning.
- **Subscribe protocol** (`cmd = "subscribe"`): real-time event streaming over the
  Unix socket. Subscribers receive JSONL events as they happen. Supports per-connection
  filters (`track_cmd`, `types`, `local_time`). See `extensions/subscribe-stream/`.
- **Prometheus metrics endpoint**: dual-transport design — always available via Unix
  socket (`cmd = "metrics"`), plus an optional TCP HTTP listener
  (`--metrics-listen 127.0.0.1:9845`). Returns standard Prometheus text format.
  Counters: `fsmon_events_total{event_type,cmd}`. Gauges: `fsmon_subscribers`,
  `fsmon_monitored_paths`, `fsmon_reader_groups`, `fsmon_pending_paths`,
  `fsmon_disk_buffer_events`. Configurable via `--subscribe-buf` (default 4096).
- **Local time support**: `--local-time` CLI flag and `logging.local_time` config
  option. When enabled, all timestamps in JSONL output use local timezone offset
  (e.g. `+08:00`) instead of UTC `Z`. Per-subscriber override via subscribe command.
  Field order is preserved identically to UTC mode.
- **Integration examples** (`extensions/`): 10 Python scripts organized by the
  4 data exit points, all with detailed quick-start / wire-protocol / bridge-to
  documentation:
  - `jsonl-logs/fsmon-log-tail.py` — tail, grep, aggregate on-disk JSONL files
  - `subscribe-stream/fsmon-subscribe-demo.py` — minimal subscribe consumer
  - `subscribe-stream/fsmon-webhook.py` — HTTP webhook bridge (Slack, Discord, etc.)
  - `subscribe-stream/fsmon-kafka.py` — Apache Kafka producer
  - `subscribe-stream/fsmon-to-es.py` — Elasticsearch bulk indexing
  - `subscribe-stream/fsmon-to-influxdb.py` — InfluxDB line protocol
  - `subscribe-stream/fsmon-to-s3.py` — S3 batch archiver
  - `subscribe-stream/fsmon-custom-format.py` — CSV, TSV, syslog, Loki, JSON output
  - `socket-admin/fsmon-admin.py` — programmatic add/remove/list/health
  - `http-metrics/fsmon-metrics.py` — pull metrics via socket
  - `http-metrics/prometheus.yml` — Prometheus scrape config + 4 alerting rules
  - `http-metrics/fsmon-grafana.json` — Grafana dashboard (8 panels)
- **Atomic metrics counters**: `MetricsRegistry` with lock-free `AtomicU64` counters
  and labeled `CounterVec` — zero overhead on the hot path.
- **Subscribe protocol integration tests**: end-to-end wire format test with TOML
  command parsing, JSONL event streaming, and cmd/type filter verification.
- **TCP /metrics integration tests**: HTTP 200, Content-Type, Connection: close,
  Content-Length matching, empty registry, and labeled counter output.
- **TESTING.md**: manual test procedures for all output channels.

### Changed

- **FileLogWriter decoupled**: log writing moved from `process_event_batch` hot path
  to a standalone `FileLogWriter` task. It subscribes to the broadcast stream
  just like any other consumer — file I/O no longer blocks event processing.
- **File logging on by default**: the default `[logging].path` is
  `~/.local/state/fsmon`. Set to `""` (empty) or remove the `[logging]` section to disable.
  Log path is config-only; no CLI flag to toggle.
- **`--log-path` removed**: log path is now config-only (`logging.path` in fsmon.toml).
  Removed from all CLI flags, help text, and documentation.
- **Generated config restructured**: `fsmon init` output has three active sections —
  `[monitored]`, `[logging]`, `[socket]` — with CLI availability annotations.
- **Monitor module split**: `monitor.rs` (3153 lines) decomposed into 9 focused
  submodules: `channel`, `events`, `file_writer`, `filtering`, `live_path`,
  `reader`, `socket_handler`, `tests`, `mod`. Each ~100–400 lines.
- **`src/help/` removed**: inline `changes.md` help text, removing the separate
  help module directory.
- **Internationalization cleanup**: all Chinese text removed from source code,
  comments, and docs (except `README.zh-CN.md`). Codebase is now English-only.
- **Extensions reorganized**: moved from flat `extensions/*.py` to 4 subdirectories
  matching the 4 data exit points. All scripts updated with path references,
  enriched docstrings, and consistent `EXAMPLE ONLY` disclaimer.
- **to_jsonl_string_local**: preserves exact struct field order (same as UTC mode),
  only replacing the timestamp value inline.
- **Deferred event publish**: `process_event_batch` no longer sends events
  directly to the broadcast channel. It returns `Vec<PendingEvent>`, and the
  event loop handles the two-phase drain→build→drain→patch→publish pipeline.
  This closes the race window between fanotify and proc connector events
  without locks, sleeping, or callback indirection.

### Fixed

- **`fsmon cd` fallback**: when `path` is `None`, falls back to
  `~/.local/state/fsmon` instead of panicking.
- **`fsmon add` directory creation**: only `fsmon add` auto-creates the
  monitored store directory; `fsmon init` never creates log directories.
- **Config template**: added missing `local_time` field to the default
  commented configuration template.
- **Stale `--log-path` references**: purged from all code, docs, help text,
  and README.
- **Process attribution regression**: snapshot-produced `start_time_ns` was
  hardcoded to `0`, causing the PID reuse check to reject ALL pre-existing
  process cache entries as "reused" — every event from those processes fell
  through to the `/proc` fallback, and for short-lived processes (`rm`,
  `touch`) that had already exited, the fallback also failed, resulting in
  `cmd="unknown"` / `user="unknown"` across all events. Fixed by reading the
  real `start_time_ns` from `/proc/{pid}/stat` during the snapshot.
- **Race between fanotify and proc connector**: fanotify DELETE events and
  proc connector Exec events arrive through independent kernel subsystems
  with no ordering guarantee. A short-lived process's fanotify event could
  be processed before its Exec event populated the caches. Fixed with a
  **two-phase publish pipeline**: build events → drain proc events a second
  time (typically ~200ns, almost always `WouldBlock`) → resolve any
  remaining `unknown` fields from now-populated caches → publish to broadcast.
  This eliminates the race at the architecture level rather than patching
  events after they're emitted.
- **Monitored directory deletion recovery**: When a monitored directory is
  deleted (`rm -rf`) and later recreated (`mkdir`), the daemon now detects
  both transitions and re-establishes monitoring on the new inode.
  inotify `DELETE_SELF` is the primary trigger (fanotify `FAN_DELETE_SELF`
  is unreliable in FID mode). After deletion, a temporary fanotify inode
  mark is placed on the nearest existing ancestor directory to capture events
  during the recreate window. `check_pending()` retries path re-monitoring
  when the directory reappears. Steady-state overhead is zero (fast-path
  returns immediately when nothing is pending).
- **Recursive monitoring post-startup gap**: new subdirectories created under
  recursively-monitored paths after daemon startup are now detected via
  inotify and automatically get fanotify inode marks. Previously only
  subdirectories existing at startup were monitored.
- **`rm -rf` recursive delete event preservation**: child file events are no
  longer lost during recursive directory removal. Handle propagation across
  event batches resolves paths from sibling subdirectory deletions.
- **`(deleted)` suffix stripping**: paths resolved via `resolve_file_handle`
  with trailing ` (deleted)` marker now have the suffix stripped from _all_
  path components, fixing display for deeply nested deleted paths.
- **Fanotify edge-triggered epoll draining**: reader tasks drain all queued
  events per edge notification using `retain_ready()`, preventing event loss
  when multiple events arrive between epoll wakeups.
- **`remove_path` PathOptions ordering**: `PathOptions` are now saved _before_
  the `retain` call in `remove_path`, ensuring correct fanotify mark teardown
  even when the same path has entries across multiple cmd groups.
- **`fsmon add/remove` path resolution**: relative paths now resolve to
  absolute before storage in the monitored database.
- **`fsmon cd -m`**: always goes to the store directory root, not the first
  monitored path. Auto-creates directory + empty store on first use.
- **`check_pending` fast path**: when no paths are pending and no temporary
  marks exist, the function returns immediately (2 `is_empty()` checks)
  instead of re-adding all inotify watches (N syscalls).

### Removed

- **Watchdog filesystem mark**: removed the lightweight `FAN_DELETE |
  FAN_MOVED_FROM` filesystem mark that was added alongside every inode mark
  as a fallback for deletion detection. The inotify `DELETE_SELF` mechanism
  is now the sole and reliable primary detector. This simplifies `add_mark`
  from ~80 lines of directory-tree-walking fs mark fallback logic to ~20
  lines of inode mark only, and removes the `FsGroup.is_fs_mark` field and
  all associated branching in 7 call sites.

### Architecture

The 0.4.0 daemon exposes **4 data exit points**, all consuming from a single
broadcast event stream:

```
fanotify → event_stream_tx (broadcast)
              ├── FileLogWriter  → JSONL disk files       (exit ①)
              ├── subscribe      → Unix socket stream      (exit ②)
              ├── socket admin   → add/remove/list/health  (exit ③)
              └── metrics        → Prometheus text         (exit ④)
```

## [0.3.4] - 2026-05-26

### Added

- `fsmon changes` subcommand: deduplicated per-path event summary. Same filters as `query`,
  but groups by path and outputs only the latest event per path, sorted by time descending.
  (`fsmon changes _global -t '>2026-05-25'`)
- `--sync-interval N` CLI flag and `sync_interval_secs` config option: periodic `fdatasync`
  on dirty log files to prevent event loss on crash. Default: disabled. Recommended: 5s.
- `test_fanotify_mark_null_byte_path_no_root`: verifies `fanotify_mark` rejects interior null
  bytes before syscall (no root needed).

### Changed

- Log writes now track dirty log paths for periodic `fdatasync` (when sync-interval is enabled).
- SIGTERM / Ctrl-C handlers drain pending events then `fdatasync` before exit.
- Switched `fanotify-fid` dependency to local path for development.
- `fanotify_mark`: replaced `path.as_bytes().to_vec()` + manual null-termination
  with `CString::new(path.as_encoded_bytes())`, eliminating one heap allocation.

### Removed

- Removed unused `procfs` dependency from `Cargo.toml` (reduces compilation time).

### Fixed

- **Permissions**: `resolve_uid_gid()` and `resolve_uid()` no longer depend on
  `SUDO_UID` as the only fallback. When running as root without `SUDO_UID`
  (e.g. systemd), they now derive the original user from the owner of `$HOME`.
  This means log files and directories are correctly owned by the user
  regardless of how fsmon was started — `sudo`, `systemd`, or any other
  root-launched context.

## [0.3.2] - 2026-05-15

### Added

- `--channel-capacity` CLI / `channel_capacity` config: bounded event channel to cap memory
  under extreme event storms (default: unbounded).
- `--disk-min-free` CLI / `disk_min_free` config: disk space pre-check with runtime buffer
  (up to 10,000 events buffered in memory when disk is full, retried every 10s).
- `fsmon health` subcommand: query daemon health via Unix socket (alive/dead tracking).
- `fsmon init --service`: install systemd service file for automatic crash recovery.
- `sd_notify(READY=1)` support for systemd `Type=notify` services.
- Reader task supervision with auto-restart on death.
- Graceful shutdown: drain event channel on SIGTERM/Ctrl-C before exit.
- Debug mode: periodic cache stats output (`--debug`, default every 60s).
- Configurable cache parameters: dir_cache capacity/TTL, file_size_cache capacity,
  proc_cache TTL, buffer size — via CLI > fsmon.toml > code defaults.
- PID reuse detection: stores `start_time_ns` from `/proc/stat` and verifies on cache hit.
- Process tree snapshot on daemon start: seeds `PidTree` + `ProcCache` from `/proc/*/status`.
- Log directory auto-recreation on ENOENT during runtime.

### Changed

- **Cache rewrite**: `DashMap` → `moka::sync::Cache` for dir_cache (100k cap + 1h TTL +
  W-TinyLFU eviction) and proc_cache/pid_tree, removing `dashmap` dependency.
- **Process cache refactor**: removed `pid_cache` (LruCache), unified under `proc_cache` (moka).
- Is_descendant / build_chain: added cycle detection via visited set.
- Event routing: `monitored_entries` stores `PathOptions` per (path, cmd) pair, supporting
  the same path under multiple cmd groups with different filters.
- Socket add/remove now uses `(path, cmd)` pair as the unique entry identifier.

### Fixed

- `rm -rf` recursive delete: child file events no longer lost during directory removal.
- Daemon startup validates `cmd=fsmon` even from manual `monitored.jsonl` edits.
- Cached processes with reused PIDs are now correctly detected and re-fetched.
- All Clippy warnings resolved.

### Performance

- `BufWriter` for log writes (reduces write syscalls).
- Reusable 32KB fanotify read buffer across loop iterations.
- Pre-compiled regex patterns outside hot path.
- `/etc/passwd` UID lookup cached with `OnceLock`.
- `SmallVec` for per-event type lists and handle keys.

## [0.3.1] - 2026-05-13

### Added

- CLI parameter and config file support for cache TTL intervals.
- `proc-connector` dependency for safe netlink process event handling.

### Fixed

- `rm -rf` recursive delete: sub-file events no longer lost during recursive directory removal.
- Daemon startup validates `cmd=fsmon` (prevents manual `monitored.jsonl` edits from bypassing validation).
- All Clippy warnings resolved.

## [0.3.0] - 2026-05-13

### Added

- **Cache system rewrite**: `DashMap` replaced with `moka::sync::Cache` for:
  - `dir_cache`: 100k capacity + 1h TTL + W-TinyLFU eviction
  - `proc_cache`: process info cache (PID → cmd/user/ppid/tgid/start_time)
  - `pid_tree`: process ancestry tree (PID → ppid + cmd)
- **Configurable cache parameters**: CLI args + `fsmon.toml` + code defaults chain.
- **Cache stats**: periodic debug output (`--debug`, default every 60s).
- **PID reuse detection**: verifies `start_time_ns` from `/proc/stat` on cache hit.
- **Process tree snapshot**: seeds tree from `/proc/*/status` on daemon start.
- **Cycle-safe tree walks**: `is_descendant` / `build_chain` with visited set.
- `timefilter` dependency for time-based event filtering.

### Changed

- Eliminated `dashmap` dependency entirely.
- `pid_cache` (LruCache) removed, unified under `proc_cache` (moka).

### Fixed

- `is_descendant` and `build_chain` now handle cycles without infinite loops.

## [0.2.7] - 2026-05-12

### Added

- **Process tree tracking**: `--cmd` flag for process ancestry chain in events.
- **Cmd-based log files**: each cmd group writes to its own `{cmd}_log.jsonl`.
- **`fsmon remove` enhancements**: remove entire cmd group, atomic multi-path removal.
- **Event routing**: (path, cmd) pair as unique entry identifier; same path under multiple
  cmd groups with different filters.
- **Debug mode**: `daemon --debug` with event routing traces.
- **Integration tests**: full add/remove/query/clean coverage for CLI (no sudo).

### Changed

- **Monitored store**: migrated from flat list to cmd-grouped JSONL structure.
- **Log filenames**: `{hash}_log.jsonl` → `{cmd}_log.jsonl`.
- **Query**: `<CMD>` positional argument required, `--path` filters by event path.
- **Clean**: `<CMD>` positional required, aligned with cmd-group model.
- **Add/Remove**: cmd is now the first positional argument.
- **Null group**: renamed to `_global` internally and in log filenames.
- `ppid` / `tgid` fields added to `FileEvent`.
- `sizefilter` extracted to separate crate for size parsing/filtering.

### Removed

- `--cmd` inverted mode (`!` prefix).
- All exclude-path / exclude-cmd functionality (superseded by cmd groups).

## [0.2.6] - 2026-05-11

### Changed

- Replaced threaded proc connector polling with async event-driven model using
  `tokio::signal::unix` + `AsyncFd`.

### Fixed

- Drain proc connector events before processing fanotify batch to minimize cache miss window.
- Handle `Truncated` error from proc connector gracefully instead of exiting.

## [0.2.5] - 2026-05-11

### Added

- `fsmon p2l` (path-to-log) and `fsmon log-path` commands.
- `temp-env` dev-dependency for safe env var manipulation in tests.

### Changed

- Replaced raw netlink FFI with safe `proc-connector` crate.
- Migrated from `libc::read` to `fanotify_fid::read` in tests.
- Replaced unsafe env var manipulation with `temp-env` crate.
- Various unsafe code cleanups: `safe_open_dir`, `safe_dup` helpers, removed unused `AsFd`.

## [0.2.4] - 2026-05-09

### Added

- `--types all` shorthand for all 14 event types.
- `--exclude` / `--exclude-cmd` with `!` invert prefix and `|` alternation.
- `FAN_FS_ERROR` event type (14th type).
- `fsmon remove` supports multiple paths.
- Hidden `list-managed-paths` subcommand for shell completion.
- CREATE event recovery: direct handle resolution when cache misses.
- CLI parsing tests for add, query, clean, remove, types, exclude.
- `fsmon init` / `fsmon cd` subcommands for chezmoi-style directory setup.
- Completely rewritten help system.

### Changed

- **Comprehensive refactor**: `monitor.rs` split into `filters.rs` + `fid_parser.rs`;
  `lib.rs` split out `clean.rs`; binary split into `commands/` module directory.
- `--size` now uses operators (`>=1MB`, `<500KB`), replaces old `--min-size`/`--max-size`.
- `--all-events` removed; `--types` now controls kernel mask directly.
- `--format` flag removed; all output is JSONL.
- `--since`/`--until` unified into repeatable `-t` flag.
- Short flags unified to lowercase.
- `generate` subcommand renamed to `init`.
- Config field `max_size` renamed to `size`.
- Fanotify fd dedup: same-filesystem paths share a single fan_fd + mount_fd.

### Fixed

- fd leak on repeated add/remove (dedup by filesystem).
- CREATE events with unresolved paths now recover correctly.
- `FAN_FS_ERROR` stripped from inode marks to avoid EINVAL.
- Directory auto-creation and chown on log path recreation.

## [0.2.3] - 2026-05-09

### Changed

- Ported to `fanotify-fid` 0.2.0 API (`OwnedFd`, `FanotifyError`, `&[OwnedFd]`).
- Pulled `fanotify-fid` from crates.io.

### Fixed

- Reader task was creating a temporary `OwnedFd` each loop iteration, closing the fanotify fd
  every cycle. Now properly holds the fd.

## [0.2.2] - 2026-05-08

### Changed

- Replaced `fanotify-rs` with `fanotify-fid`.
- Replaced `DashMap` with `moka::sync::Cache` for dir cache (performance).

### Fixed

- `remove_path` removes inode marks from ALL fanotify fds, not just the first.
- `add` on already-managed path no longer removes and re-adds (no unnecessary mark churn).

## [0.2.1] - 2026-05-08

### Changed

- README updates and clarifications.

## [0.2.0] - 2026-05-07

### Added

- Daemon singleton via `flock` (`DaemonLock`).
- Path validation in `fsmon add` (reject overlapping with log dir).

### Changed

- **Major safety refactor**: replaced unsafe `libc` calls with safe Rust alternatives:
  - `libc::open/close` → `nix::fcntl::open` + `nix::unistd::close`
  - `getpwuid_r/sysconf/CStr` → `users::get_user_by_uid`
  - `libc::flock` → `fs2::FileExt::try_lock_exclusive`
  - `libc::chown` → `nix::unistd::chown`
  - `libc::geteuid/getegid` → `nix::unistd` safe versions
- Fanotify fd ownership RAII-ized: spawned tasks auto-close fds on drop.
- `mount_fds` `Vec<OwnedFd>` fully RAII, fixing fd leak bug.

### Fixed

- fd leak: mount_fds were not being closed properly on group teardown.

## [0.1.6] - 2026-05-04

### Added

- **JSONL migration**: log files, monitored store, and query output all use JSONL format.
- **Process connector**: netlink-based process event monitoring via `proc-connector`.
- **Process tree**: `is_descendant` + `build_chain` for ancestry tracking.
- **Multi-fd architecture**: cross-filesystem fanotify monitoring with separate fds + reader tasks.
- **Socket-based CLI-daemon protocol**: live add/remove without daemon restart.
- **Cmd-based log files**: per-process-name log segregation.
- **Config system rewrite**: `Config` struct with `[monitored]`, `[logging]`, `[socket]` sections.
- **Store system**: `Monitored` struct for persistent path database (JSONL).
- **Clean/Query improvements**: per-cmd filtering, binary search optimization, stream-based cleaning.
- **Systemd hardening**: configurable security options via CLI/config.
- **Type-safe EventType enum**: replaces string-based event types.
- **Buffer size validation**: min 4KB, max 1MB.
- `--exclude-cmd` / `--only-cmd` capture filters.
- `keep_days` / `max_size` config with CLI override chain.
- LRU capacity limit on file_size_cache.
- Recursive cache for `-r` flag.
- Generate default config command.

### Changed

- **Single-binary merge**: `fsmon` and `fsmon-cli` merged into one binary with subcommands.
- Configuration moved from `/etc/fsmon/fsmon.toml` to user path (`~/.config/fsmon/fsmon.toml`).
- Podman-style architecture: user manages daemon lifecycle, no systemd dependency.
- Log/db file extension changed to `.jsonl`.
- `--since`/`--until` → `-t` with operator syntax.
- Output format always JSONL; removed `OutputFormat` enum.
- `generate` → `init` subcommand.

### Performance

- Binary search optimization for time-range queries (avoids full scan).
- Stream-based log cleaning (constant memory, no full file load).
- `BufWriter` for log writes.
- `SmallVec` for handle keys and event type lists.
- `/etc/passwd` UID cache with `OnceLock`.
- Pre-compiled exclude regex.
- Reusable 32KB read buffer.

### Fixed

- fd leak: reader task creating temp OwnedFd each iteration.
- Cross-filesystem `fanotify_mark` EXDEV fallback.
- Handle `FAN_Q_OVERFLOW` events.
- `DELETE_SELF` on pre-existing dirs returns empty path (now resolved).
- Regex metacharacter escaping in exclude patterns.
- PID-based temp file names to avoid collision in `clean_logs`.
- `fsid` included in `HandleKey` to prevent cross-filesystem collisions.
- Drop guard for temp file cleanup in `clean_logs` on crash.
- `SIGTERM` graceful shutdown.
- `EPERM` from `fanotify_mark` handled gracefully in live-add.
- Config absence unlimited retry bug.

## [0.1.5] - 2026-05-01

### Added

- `fsmon generate`: default config template generation.
- Expanded config search paths.

## [0.1.4] - 2026-04-30

### Added

- `PROGRESS.md` for tracking implementation status.
- `fsmon.toml` configuration file support.
- Configurable systemd security hardening.
- Binary search optimization for time-range queries.
- LRU capacity limit on `file_size_cache` (prevents unbounded growth).
- RAII guards for fanotify fd and mount fds.
- Recursive cache for `-r` flag.

### Changed

- `tokio::select!` with `AsyncFd` for event loop (removed 10ms sleep).
- Extracted magic numbers as named constants.
- String event types replaced with type-safe `EventType` enum.

### Fixed

- `DELETE/DELETE_SELF` events: `size_change` was always 0, now captured via `fstat`.
- Regex metacharacter escaping in exclude patterns.
- `EINTR` handling in proc connector `recv` loop.
- `fsid` included in `HandleKey` to prevent cross-filesystem collisions.
- PID-based temp file name to avoid collision in `clean_logs`.

## [0.1.3] - 2026-04-11

### Added

- User hints when `sudo` cannot find cargo-installed `fsmon`.
- Alternative install methods in README.

### Fixed

- Version display bug.

## [0.1.2] - 2026-04-07

### Added

- Integration tests requiring sudo.
- Crates.io release preparation.

## [0.1.1] - 2026-03-31

### Added

- `AGENTS.md` for AI agent instructions.
- License link in README.

### Changed

- Replaced self-managed daemon with systemd service management.

## [0.1.0] - 2026-03-22

### Added

- Initial release of `fsmon`.
- Fanotify FID-based file change monitoring.
- Daemon mode: background monitoring with fanotify.
- CLI commands: `add`, `remove`, `query`, `clean`, `daemon`, `status`, `stop`, `start`.
- Event types: ACCESS, MODIFY, CLOSE_WRITE, OPEN, CREATE, DELETE, MOVED_FROM, MOVED_TO,
  OPEN_EXEC, ATTRIB, DELETE_SELF, MOVE_SELF, CLOSE_NOWRITE.
- Log files with time-range query and size-based cleaning.
- Exclude patterns (glob/regex).
- Recursive directory monitoring.
- Systemd service integration.
- English and Chinese READMEs.
