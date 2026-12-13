# fsmon specification

fsmon records one JSONL event per filesystem change, writes each **cmd group** (`_global` or a process name) to its own log, and reads those logs back for `query`, `changes`, and `clean`. `add` and `remove` edit the **store**, the JSONL file that lists monitored paths. Privilege separation and the fanotify pipeline are in [Design](DESIGN.md); the socket messages and field-level JSON are in [Protocol](PROTOCOL.md).

| Command | Alias | Purpose |
| --- | --- | --- |
| `daemon` | `d` | Run the monitor. |
| `add` | `a` | Add a path to a cmd group. |
| `remove` | `r` | Remove a path or a cmd group. |
| `monitored` | `m` | List the store. |
| `query` | `q` | Print matching log records. |
| `changes` | `ch` | Print the latest record per path. |
| `clean` | `cl` | Apply time and size retention to a log. |
| `health` | `h` | Read the running daemon's health. |
| `init` | `i` | Create the config file, service unit, or completions. |
| `cd` | none | Open a subshell in a fsmon directory. |

## Events

An **event** is one filesystem change reported by fanotify: a timestamp, one or more event types, a path, the process that caused it, and the file size fsmon knows at the time. The daemon writes events to the log of each cmd group that owns a matching path and broadcasts the same record to live subscribers.

A recorded event is one JSON object per line:

```json
{"time":"2026-12-13T10:07:32.55244225Z","event_type":"CREATE","path":"/var/www/index.html","pid":4242,"comm":"nginx","cmd":"nginx: worker process","user":"www-data","file_size":1024,"ppid":4200,"tgid":4242,"chain":[{"pid":4242,"comm":"nginx","cmd":"nginx: worker process","user":"www-data"},{"pid":4200,"comm":"nginx","cmd":"nginx: master process","user":"root"}]}
```

`time` is RFC 3339, `chain` starts with the event process and walks current parents, and `fs_error` appears only on `FS_ERROR` records as `[negative errno, merged count]`. The field table, omission rules, and old-log defaults are in [Protocol](PROTOCOL.md#event-records).

### Event types

`event_type` is serialized in screaming snake case. Fifteen names are accepted by `--types`; fourteen of them form the `all` set.

| Name | Default mask | Trigger |
| --- | --- | --- |
| `ACCESS` | no | A file was read. |
| `MODIFY` | no | A file was written. |
| `CLOSE_WRITE` | yes | A writable file descriptor was closed. |
| `CLOSE_NOWRITE` | no | A read-only file descriptor was closed. |
| `OPEN` | no | A file was opened. |
| `OPEN_EXEC` | no | A file was opened for execution. |
| `ATTRIB` | yes | Metadata changed: permissions, timestamps, ownership, link count. |
| `CREATE` | yes | A file or directory was created in a watched directory. |
| `DELETE` | yes | A file or directory entry was removed. |
| `DELETE_SELF` | yes | The watched object itself was deleted. |
| `MOVED_FROM` | no | A file or directory left a watched location. |
| `MOVED_TO` | no | A file or directory arrived at a watched location. |
| `MOVE_SELF` | yes | The watched object itself was moved. |
| `FS_ERROR` | no | The filesystem reported an error. `FAN_FS_ERROR` is stripped from every inode mark because the kernel accepts it only for filesystem marks, so fsmon does not request these records; the parser still accepts the type and the `fs_error` field. |
| `RENAME` | yes | The kernel's fused rename record. Never appears in output; expanded to `MOVED_FROM` and `MOVED_TO`. |

The default mask is `CLOSE_WRITE | ATTRIB | CREATE | DELETE | DELETE_SELF | RENAME | MOVE_SELF`, plus the kernel's child-event and directory bits. `--types` replaces that set with the listed types, so `-t MODIFY` stops `CREATE` and `DELETE` records for the entry. `-t all` selects the fourteen non-`RENAME` names.

`RENAME` is accepted by the parser but is not a record type. The daemon expands every `FAN_RENAME` into a `MOVED_FROM` half and a `MOVED_TO` half before matching; an explicit `-t RENAME` therefore selects the kernel mask but produces no output, because neither half carries `event_type: "RENAME"`.

### File size

`CREATE`, `MODIFY`, and `CLOSE_WRITE` read the size from the path when the event is processed and store it in a per-path size cache. `DELETE`, `DELETE_SELF`, and `MOVED_FROM` take the last known size from that cache. Every other type reads the cache and reports `0` when the path was never seen. A deletion of a file fsmon never saw at create or modify time therefore reports `file_size: 0`.

### Renames

The kernel reports a rename as one event holding both parent-directory handles and both names. fsmon resolves both sides while the reader still holds the handles and emits the old side as `MOVED_FROM` and the new side as `MOVED_TO`. If only one parent handle resolves, only that half is recorded. If neither resolves, the event has no path to match and is dropped; `events_unresolved_rename` in the metrics line counts it.

## Monitoring entries

A **monitored entry** is a path plus the options attached to it in one **cmd group**. `_global` is the group that matches every process. Any other group name is matched against the `comm` of the process that caused the event, not against the full command line: `fsmon add nginx` matches a process whose `comm` is `nginx`, including a worker process whose `cmd` is `nginx: worker process`.

The same path can appear in several cmd groups. Each group has its own log, filters, and process-tree match; the daemon keeps one inode mark per path with the union of the requested masks. An event that matches several groups is recorded once per group, with the chain and log file of that group; `_global` and a named group can therefore both hold a record for the same change.

| Option | Effect |
| --- | --- |
| `recursive` | An event matches when its path starts with the entry path. Without it, only the entry path and its immediate children match. |
| `max_depth` | Limits the recursive walk to `N` levels below the root. `0` marks only the root directory. Absent means unlimited. |
| `types` | Replaces the kernel mask and the output-type filter with the listed event types. `all` selects the fourteen non-`RENAME` types. |
| `size` | Keeps an event only when `file_size` matches the comparison. A value without an operator is treated as `>=`. |

Size comparisons use binary units: `1KB`, `1KiB`, and `1024B` are all 1024 bytes. Supported operators are `>=`, `>`, `<=`, `<`, and `=`; fractions are truncated to whole bytes.

A non-recursive entry matches a child produced by the kernel as an event path, so creating `/watched/file` inside a watched directory is recorded; a change deeper than one level is not. A recursive entry marks every existing subdirectory at add time and marks new subdirectories as they are created or moved in. Symlinked directories are not followed during that walk.

### Adding paths

`fsmon add <CMD> --path <PATH>` requires both a cmd group and a path. `_global` is the group for events from all processes. The command resolves the path, validates it, writes the entry to the monitored store, and then asks the running daemon to apply it.

```bash
fsmon add _global --path /var/www -r
fsmon add nginx --path /var/log/nginx -t MODIFY -t CREATE
fsmon add _global --path /srv/data -r --max-depth 2 -s '>1MB'
```

The path is expanded from `~`, cleaned, and canonicalized when it exists; a symlink is resolved to its target. A relative path is joined with the current directory. A path that does not exist is accepted and enters the daemon's pending set; it is monitored when it is created. The command prints `Entry added: <path>`.

The store is written before the daemon is contacted. If the daemon returns a permanent error, `fsmon add` removes the new store entry again and reports the error; if the daemon is not running, or returns a transient error, the entry stays in the store and is picked up on the next daemon start. Re-adding the same `(path, cmd)` pair replaces its options; the daemon's log receives no new entry, only the changed mask.

`fsmon add` rejects `--cmd fsmon` because the daemon discards its own events by PID, and rejects paths under `/proc/self`. A path that is the log directory, or a recursive path that contains the log directory, is rejected to prevent feedback. Adding a path already covered by a recursive entry, or a recursive path that contains an existing entry, prints a note but does not fail.

### Removing paths

`fsmon remove <CMD>` removes the entire cmd group from the store. `fsmon remove <CMD> --path <PATH> --path <PATH>` removes only those paths from that group, and is atomic: every path must exist in the group before anything is removed. Resolution expands `~` and relative paths the same way `add` does.

```bash
fsmon remove nginx
fsmon remove nginx --path /var/log/nginx
```

With `--path`, each removal is also sent to the running daemon. Without `--path`, only the store is rewritten; the running daemon keeps the old group until it receives `SIGHUP` or restarts. `SIGHUP` re-reads the monitored store, adds entries that are not active, and removes active paths that are no longer listed. It does not reload `fsmon.toml`, and it does not apply new options to a path that is already active; use `fsmon add` to replace those options, or restart the daemon.

### Listing entries

`fsmon monitored` reads the store, not the daemon's runtime state, and prints each group with its paths and options. `fsmon monitored -p` prints only paths, one per line, for shell completion. A path added through a raw socket `Add` command is visible to `List` but not to `fsmon monitored` until it is persisted.

### Opening directories

`fsmon cd -l`, `fsmon cd -m`, and `fsmon cd -c` start a subshell in the log directory, the monitored store's directory, or the config directory. Exactly one flag is required. The target directory is created if it does not exist, then chowned to the original user. The shell comes from `$SHELL`, falling back to `/bin/sh`; `exit` returns to the caller. The monitored target is the parent of `[monitored].path`, and the config target is the parent of `fsmon.toml`.

## Logs

Events are appended to one file per cmd group in the configured logging directory. The file name is the group name with `/` replaced by `_`, followed by `_log.jsonl`: `_global` becomes `_global_log.jsonl`, and a group named `bun /home/user/.bun/bin/pi` becomes `bun _home_user_.bun_bin_pi_log.jsonl`.

A group with no matching event has no file. `query`, `changes`, and `clean` derive the same file name from the cmd argument; they do not search the store for the group. Logs are append-only from the daemon's side. The daemon flushes its buffered writers and calls `fdatasync` once per second, and flushes its buffers when the broadcast stream closes. It keeps up to 64 open log handles and reopens a file if it was removed externally.

When writing fails, for example because the filesystem is full, the daemon keeps up to 10,000 events in memory and retries every 10 seconds. Once that queue is full, further events for the failing log are not queued; the metrics line reports `disk_buf=<n>`. A slow file writer that falls behind the broadcast channel loses the oldest events and prints `FileLogWriter dropped <n> events (disk too slow)`.

Removing the `[logging]` section, or omitting `path`, disables file logging. Events are still recorded and broadcast to live subscribers; `query`, `changes`, and `clean` then have no files to read.

## Querying

`fsmon query <CMD>` reads `<cmd>_log.jsonl` and writes matching events to stdout as JSONL, in log order. `<CMD>` is required; `_global` reads the global log. The command does not contact the daemon.

```bash
fsmon query _global
fsmon query nginx -t '>1h'
fsmon query _global -p /var/www -p /srv -t '>=2026-12-01' -t '<2026-12-14'
fsmon query nginx | jq 'select(.event_type == "MODIFY")'
```

| Option | Meaning |
| --- | --- |
| `-p`, `--path <PATH>` | Keep an event whose path starts with at least one of the given prefixes. Repeatable; the prefixes are ORed. The prefix is compared literally against the absolute `event.path`, so pass an absolute path; `~` is not expanded here. |
| `-t`, `--time <FILTER>` | Keep an event that matches every filter. Repeatable; lower bounds combine to the latest bound, upper bounds to the earliest. |

Lower bounds are used to seek: the reader binary-searches the log for the first event at or after the latest lower bound, then scans forward. Relative filters are resolved against one instant per command, so `>1h` means the same cutoff for the whole scan. Multiple time filters are ANDed: `-t '>=2026-12-01' -t '<2026-12-14'` is a range, while `-t '>1d' -t '>1h'` is the stricter one-hour bound.

If the log directory or the group's log file does not exist, the command prints `No matching log files found` and exits successfully. Malformed lines in an existing log are skipped by the parser and do not abort the query.

### Time filters

A time filter is one comparison operator followed by an absolute time or a relative duration.

| Form | Example | Meaning |
| --- | --- | --- |
| Relative | `>1h`, `>=7d`, `<30m` | Compare the timestamp against `now` minus the duration. `>1h` keeps events newer than one hour ago. |
| Absolute | `<2026-05-01`, `>=2026-05-01 10:00` | Compare against a fixed instant. A value without an offset is UTC. |
| RFC 3339 | `<=2026-05-01T10:00:00+08:00` | Offsets are honored and converted to the instant. |

Durations accept human forms such as `90s`, `30m`, `2h`, `1h30m`, `7d`, and `1w`, and ISO 8601 forms such as `PT0.5S` and `P1D`. Days and weeks are fixed 24-hour and 7-day durations; months and years are rejected. The operator is required and `=` is not supported: exact nanosecond equality is not a useful filter. Use `>=2026-05-01` with `<2026-05-02` for a day.

The comparison is against the timestamp, not the age. `<7d` keeps records older than seven days; `>=7d` keeps records no older than seven days. This direction matters for `clean`.

### Changes

`fsmon changes <CMD>` applies the same path and time filters as `query`, collapses records by `path`, keeps the newest record for each path, and prints the result newest first. It is a view over the logs, not a record of current filesystem state: a deleted file still appears with its last event.

```bash
fsmon changes _global -t '>1h' | jq -r '.path'
```

### Cleaning

`fsmon clean <CMD>` rewrites one log file, removing entries that fail the retention filter and trimming the tail when the remaining bytes exceed the size filter. The daemon never cleans logs on its own; run `clean` from cron or a systemd timer.

| Input | Default |
| --- | --- |
| Time filter | `[logging].keep_days`, or `>30d` when the key is absent. `--time` overrides both. |
| Size filter | `[logging].size`, or `>=1GB` when the key is absent. `--size` overrides both. |

The time filter selects entries to keep. `-t '>30d'` keeps the last 30 days, `-t '>7d'` keeps the last week, and `-t '<2026-05-01'` keeps entries older than that instant. The size filter is applied to the bytes that survive the time pass: if those bytes match the filter, the file is trimmed from the front to approximately the filter's threshold. `-s '>=500MB'` therefore leaves about 500 MB, and `-s '100MB'` is treated as `>=100MB`. The comparison is a trigger, not a target: `=0` matches only a file that is already empty, so it leaves a non-empty file untouched; `>=0` matches every size and trims to zero.

Without `--dry-run`, the command writes a temporary file, copies the original to a `.bak`, renames the temporary file over the original, and removes the backup after a successful rename. A failed rename restores the backup. An interruption before the rename leaves the original log in place; a `.tmp` or `.bak` file can remain, and the original is intact. Symbolic links are refused rather than followed. Output names the file, the number of deleted entries, the time filter used, and the size before and after. A missing log directory prints `Log directory not found`; a missing file for a present directory is an error from the filesystem, not a silent success.

With `--dry-run`, each time-filtered entry is printed as `[to-delete] <time> | <type> | <path>`, followed by a summary; the log is not modified.

## Live subscription

A process can subscribe to the daemon's event stream over the Unix socket. The client sends one JSON command, receives a JSON `"Ok"`, and then reads JSONL events until it disconnects. Subscriptions see the same records as the log writer, including events for cmd groups whose file logging is disabled.

```bash
extensions/examples/subscribe.sh | jq 'select(.event_type == "CREATE")'
```

`Subscribe` accepts an optional `track_cmd`, an optional `types` list, and an optional `local_time` override. A named `track_cmd` keeps events whose chain contains a link with that `comm`; `_global` keeps events whose chain is empty. Because a chain is built only for entries with a named cmd group, this separates global records from process-attributed records. The full wire format, including how to frame requests and what filters do to each message, is in [Protocol](PROTOCOL.md#subscribe).

## Configuration

The configuration file is `$XDG_CONFIG_HOME/fsmon/fsmon.toml`, falling back to `~/.config/fsmon/fsmon.toml`; a root process ignores `XDG_CONFIG_HOME` and uses `$HOME/.config`. `fsmon init` writes a reference file with the two path keys set and every other option commented out. A missing file, an empty file, or a file containing only comments loads the defaults.

Monitored entries live in the store, not here. This file holds the store path, logging settings, daemon options, cache sizes, and watchdog settings.

| Key | Default | CLI override | Effect |
| --- | --- | --- | --- |
| `[monitored].path` | `~/.local/share/fsmon/monitored.jsonl` | none | Store file. Its parent is created by `add` on first use. |
| `[logging].path` | `~/.local/state/fsmon` | none | Log directory. Absent or section removed disables file logging. |
| `[logging].keep_days` | `30` | `clean --time` | Default retention for `clean`. The daemon does not read it. |
| `[logging].size` | `>=1GB` | `clean --size` | Default size limit for `clean`. The daemon does not read it. |
| `[logging].disk_min_free` | none | `daemon --logging-disk-free` | Warn at startup when the log filesystem has less free space than this. Accepts `10%` or `5GB`. |
| `[logging].local_time` | `false` | `daemon --logging-local-time` | Use local time with an offset in log and subscription timestamps. `query` and `changes` read this key for their output. |
| `[daemon].debug` | `false` | `daemon --debug` | Print event matching and routing decisions to stderr. |
| `[daemon].metrics_interval` | disabled | `daemon --metrics-interval` | Print one metrics line to stderr every N seconds. |
| `[cache].dir_capacity` | `100000` | `daemon --cache-dir-cap` | Directory handle cache entries. |
| `[cache].dir_ttl_secs` | `3600` | `daemon --cache-dir-ttl` | Directory handle cache TTL. |
| `[cache].file_size_capacity` | `10000` | `daemon --cache-file-size` | File size cache entries. |
| `[cache].proc_ttl_secs` | `600` | `daemon --cache-proc-ttl` | Accepted and merged, but no cache uses it; the event-driven tracker keeps a bounded history instead of a TTL. |
| `[cache].buffer_size` | `32768` | `daemon --cache-buffer` | Fanotify read buffer. Must be between 4096 and 1048576 bytes. |
| `[cache].channel_capacity` | unbounded | `daemon --cache-channel` | Reader-to-main-loop channel capacity. A finite value blocks readers when full, leaving the kernel queue as the final backstop. |
| `[cache].subscribe_buf` | `4096` | `daemon --cache-subscribe` | Broadcast buffer for subscribers. A slow subscriber loses the oldest events. |
| `[watchdog].interval_secs` | disabled | `daemon --watchdog-interval` | Send `WATCHDOG=1` every N seconds from the main event loop. |
| `[watchdog].multiplier` | `2` | `daemon --watchdog-multiplier` | `WatchdogSec` is the interval times this value. Must be greater than 1, even when the watchdog is disabled. |

The command-line value wins over the file; the file wins over the code default. Cache, logging, daemon, and watchdog settings are read when the daemon starts; changing them requires a restart. `SIGHUP` reloads the monitored store only. `fsmon init --service` reads `[logging].path`, `[monitored].path`, and the watchdog settings to build the unit; a later configuration change does not rewrite an existing unit.

The store is JSONL, one cmd group per line, written atomically through a temporary file and rename:

```json
{"cmd":"bash","paths":{"/srv/app":{"recursive":true,"types":["MODIFY","CREATE"],"size":">1MB","max_depth":2}}}
{"cmd":"_global","paths":{"/var/www":{"recursive":true}}}
```

Each group has a `cmd` and a `paths` object keyed by absolute path. Per-path keys are optional: `recursive`, `types`, `size`, and `max_depth`. `fsmon add` writes `recursive` explicitly. Hand-editing the store is supported between daemon restarts or before `SIGHUP`; an invalid line fails the load with `Invalid JSON in store <path>`.

## Health and diagnostics

`fsmon health` sends a `Health` command and prints the `Health` response object as pretty JSON. It requires the daemon to be running.

```json
{
  "Health": {
    "uptime_secs": 3600,
    "channel_type": "unbounded",
    "monitored_paths": 3,
    "reader_groups": 2,
    "readers": [
      {"alive": true, "restarts": 1, "fd": 16},
      {"alive": true, "restarts": 1, "fd": 18}
    ],
    "unprivileged": false,
    "dir_cache_misses": 0,
    "factory_alive": true
  }
}
```

`fsmon health` prints the `SocketResponse::Health` enum, so the object sits under the `Health` key. `unprivileged: true` means the fanotify group is unprivileged and pids are degraded to `0`; `factory_alive` reports the factory subprocess; `dir_cache_misses` counts events dropped for lack of a path. The remaining fields are in [Protocol](PROTOCOL.md#healthinfo).

With `--metrics-interval N`, the daemon prints one line to stderr every N seconds:

```text
[metrics] uptime=3600s rss=12.4MB caches(d/p/f)=1200/300/40 dirmiss=0 readers=2/2/0 subs=1 paths=3 pending=0 disk_buf=0 lost(rename/unparsed)=0/0 unpriv=false
```

`caches(d/p/f)` is directory handles, live process entries, and file sizes. `readers` is total, alive, and gave-up counts. `lost(rename/unparsed)` counts renames whose parent handles were both missing and info records fsmon could not interpret. `rss` is read from `/proc/self/statm`.

## Limits

**A short-lived process can have empty `comm` and `cmd`.** The kernel emits a cn_proc `COMM` event when a process renames itself with `prctl(PR_SET_NAME)`, not on `exec`, so a process that spawns, execs, and exits between two drains has no tracker metadata. Its file event still carries `pid`; `tgid`, `ppid`, and `chain` depend on the fork event having reached the tracker before the file event was processed. `comm` and `cmd` fall back to `/proc`, which may already be gone. A named cmd group cannot match such a process because the match uses `comm`. Long-lived processes are covered by the bootstrap `/proc` scan and later `COMM` events. The kernel-side detail is in [Design](DESIGN.md#process-tracking).

**An event whose path cannot be resolved is dropped.** fsmon deliberately does not request `CAP_DAC_READ_SEARCH`, so `open_by_handle_at` is unavailable and the resolver's syscall fallback is turned off. A directory handle missing from the cache means the event has no path, cannot match an entry, and is discarded. `dir_cache_misses` counts the loss.

**The daemon ignores its own events and one fixed path.** Events with the daemon's PID are skipped to prevent a log feedback loop. Events under `/var/log/fsmon` are skipped unconditionally, even when `logging.path` points somewhere else; the subscription path applies the same filter to `_global` subscribers.

**A slow subscriber loses the oldest events.** The broadcast channel has a fixed capacity (`subscribe_buf`, default 4096). A subscriber that cannot keep up receives the newest events after the gap; when the file writer is the receiver that falls behind, it prints `FileLogWriter dropped <n> events (disk too slow)`.

**Fanotify queue overflow loses events at the kernel boundary.** A finite reader channel makes reader tasks block when the channel is full, so the kernel queue absorbs the backlog; when that queue overflows, the daemon prints `fanotify queue overflow - some events may have been lost` and continues.

**The log directory must not overlap a monitored path.** A recursive entry that contains the log directory, or an entry equal to it, is rejected at add time and at daemon startup. The check prevents the daemon from monitoring its own writes.

**Configuration changes need a restart.** `SIGHUP` re-reads the monitored store, not `fsmon.toml`. Changing the log directory, local-time mode, cache sizes, or watchdog settings while the daemon runs has no effect until it restarts.

**The daemon does not clean or rotate logs.** `clean` is a separate command; retention and size limits are applied only when it runs.
