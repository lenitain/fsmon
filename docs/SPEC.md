# fsmon specification

fsmon records one JSONL event per filesystem change into a single **events stream**. Each record names the **cmd group** (`_global` or a process name) that routed it. `add` and `remove` edit the **store**, the JSONL file that lists monitored paths. Privilege separation and the fanotify pipeline are in [Design](DESIGN.md); the socket messages and field-level JSON are in [Protocol](PROTOCOL.md).

| Command | Alias | Purpose |
| --- | --- | --- |
| `daemon` | `d` | Run the monitor. |
| `add` | `a` | Add a path to a cmd group. |
| `remove` | `r` | Remove a path or a cmd group. |
| `monitored` | `m` | List the store. |
| `health` | `h` | Read the running daemon's health. |
| `init` | `i` | Create the config file, service unit, or completions. |
| `cd` | none | Open a subshell in a fsmon directory. |

## Events

An **event** is one filesystem change reported by fanotify: a timestamp, one or more event types, a path, the process that caused it, and the file size fsmon knows at the time. The daemon writes one record per matching cmd group and broadcasts the same record to live subscribers.

A recorded event is one JSON object per line:

```json
{"time":"2026-12-13T10:07:32.55244225Z","time_unix_us":1797156452552442,"event_type":"CREATE","path":"/var/www/index.html","pid":4242,"comm":"nginx","cmd":"nginx: worker process","group":"_global","user":"www-data","file_size":1024,"ppid":4200,"tgid":4242,"chain":[{"pid":4242,"comm":"nginx","cmd":"nginx: worker process","user":"www-data"},{"pid":4200,"comm":"nginx","cmd":"nginx: master process","user":"root"}]}
```

`time` is RFC 3339 UTC, `time_unix_us` is the same instant as microseconds since the epoch, `chain` starts with the event process and walks the immutable creation lineage, and `fs_error` appears only on `FS_ERROR` records as `[negative errno, merged count]`. An ancestor that exited after the fork remains in the chain while proc-tree retains its tombstone; `ppid` still reports the current parent, so the two can differ after reparenting. The field table, omission rules, and old-log defaults are in [Protocol](PROTOCOL.md#event-records).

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

The same path can appear in several cmd groups. Each group has its own filters and process-tree match; the daemon keeps one inode mark per path with the union of the requested masks. An event that matches several groups is recorded once per group, each with the group's `group` value; `_global` and a named group can therefore both hold a record for the same change.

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

The store is written before the daemon is contacted. If the daemon returns a permanent error, `fsmon add` removes the new store entry again and reports the error; if the daemon is not running, or returns a transient error, the entry stays in the store and is picked up on the next daemon start. Re-adding the same `(path, cmd)` pair replaces its options; the daemon receives no new entry, only the changed mask, and applies the delta so a narrower replacement actually narrows the kernel mark.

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

## Event stream

Events are appended to one file, `<logging.path>/events.jsonl`. The daemon owns a single writer task; it does not create one file per cmd group. Each record carries `group` so a consumer can separate `_global` from a named group.

The writer calls `fdatasync` once per second and flushes its buffer when the broadcast stream closes. Before each write it compares the path's `(dev, ino)` with the open descriptor. A `logrotate` rename-and-create therefore moves subsequent events to the new file, and a log file deleted externally is recreated on the next write. The check is one `stat` per event; file logging is optional.

When writing fails, for example because the filesystem is full, the writer keeps up to 10,000 events in memory and retries every 10 seconds. Once that queue is full, further events are dropped; the metrics line reports `disk_buf=<n>`. A writer that falls behind the broadcast channel loses the oldest events and prints `EventLogWriter dropped <n> events (disk too slow)`.

Removing the `[logging]` section, or omitting `path`, disables file logging. Events are still recorded and broadcast to live subscribers.

### Consuming the stream

The daemon does not ship a query language or a retention policy. The stream is JSONL, so use the tools that already do those jobs.

```bash
# Everything, pretty-printed
jq . ~/.local/state/fsmon/events.jsonl

# One cmd group
jq 'select(.group == "nginx")' ~/.local/state/fsmon/events.jsonl

# A path prefix and the last hour
jq 'select(.path | startswith("/srv"))
    | select(.time_unix_us >= (now * 1000000 - 3600000000))' \
  ~/.local/state/fsmon/events.jsonl

# The ancestry that caused a change
jq 'select(.path == "/srv/app/config.yml")
    | {time, event_type, pid, comm, cmd, user, chain}' \
  ~/.local/state/fsmon/events.jsonl

# Latest event per path, newest first
jq -n 'reduce inputs as $e ({}; .[$e.path] = $e)
       | [.[]] | sort_by(.time_unix_us) | reverse[]' \
  ~/.local/state/fsmon/events.jsonl
```

`time_unix_us` is a JSON integer within jq's exact range. `time` is the same instant in RFC 3339 UTC and is intended for people, not for string comparisons: `jiff` prints the shortest exact fraction, so `...56.5Z` and `...56Z` do not sort lexicographically.

### Rotation and retention

The daemon appends; it does not rotate or delete. A `logrotate` rule with `rename` and `create` works because the writer follows the inode change. `copytruncate` also works, with the usual race between the copy and the truncate. A `.bak` or `.tmp` name is not special to fsmon.

```conf
/var/log/fsmon/events.jsonl {
    daily
    rotate 30
    compress
    missingok
    notifempty
    create 0644 user user
}
```

## Live subscription

A process can subscribe to the daemon's event stream over the Unix socket. The client sends one JSON command, receives a JSON `"Ok"`, and then reads JSONL events until it disconnects. Subscriptions see the same records as the event writer, including events for cmd groups whose file logging is disabled.

```bash
extensions/examples/subscribe.sh | jq 'select(.event_type == "CREATE")'
```

`Subscribe` accepts an optional `types` list and an optional `track_cmd`. `track_cmd` keeps records whose `group` equals the requested value: `_global` keeps the global group, and a named value keeps that group. The filter uses the record's routing group, not the ancestry chain, so a `_global` record with a chain still matches `_global`. The full wire format, including how to frame requests and what filters do to each message, is in [Protocol](PROTOCOL.md#subscribe).

## Configuration

The configuration file is `$XDG_CONFIG_HOME/fsmon/fsmon.toml`, falling back to `~/.config/fsmon/fsmon.toml`; a root process ignores `XDG_CONFIG_HOME` and uses `$HOME/.config`. `fsmon init` writes a reference file with the two path keys set and every other option commented out. A missing file, an empty file, or a file containing only comments loads the defaults.

Monitored entries live in the store, not here. This file holds the store path, logging settings, daemon options, cache sizes, and watchdog settings.

| Key | Default | CLI override | Effect |
| --- | --- | --- | --- |
| `[monitored].path` | `~/.local/share/fsmon/monitored.jsonl` | none | Store file. Its parent is created by `add` on first use. |
| `[logging].path` | `~/.local/state/fsmon` | none | Directory for `events.jsonl`. Absent or section removed disables file logging. |
| `[logging].disk_min_free` | none | `daemon --logging-disk-free` | Warn at startup when the log filesystem has less free space than this. Accepts `10%` or `5GB`. |
| `[daemon].debug` | `false` | `daemon --debug` | Print event matching and routing decisions to stderr. |
| `[daemon].chain_global` | `true` | none | Build the ancestry chain for `_global` entries as well as named groups. Set false to trade attribution detail for fewer `/proc` reads. |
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
    "reader_decoded": 0,
    "events_dropped_no_path": 0,
    "fanotify_overflows": 0,
    "rename_sides_missing": 0,
    "writer_lagged": 0,
    "disk_dropped": 0,
    "factory_alive": true
  }
}
```

`fsmon health` prints the `SocketResponse::Health` enum, so the object sits under the `Health` key. `unprivileged: true` means the fanotify group is unprivileged and pids are degraded to `0`; `factory_alive` reports the factory subprocess; `dir_cache_misses` counts path-cache lookup failures, while `events_dropped_no_path` counts the events actually lost to them. `fanotify_overflows` counts overflow records, each representing an unknown number of lost events. The remaining fields are in [Protocol](PROTOCOL.md#healthinfo).

With `--metrics-interval N`, the daemon prints one line to stderr every N seconds:

```text
[metrics] uptime=3600s rss=12.4MB caches(d/p/f)=1200/300/40 dirmiss=0 readers=2/2/0 subs=1 paths=3 pending=0 disk_buf=0 decoded=120 lost(path/overflow/rename/side/unparsed)=0/0/0/0/0 writer_lost=0 disk_lost=0 unpriv=false
```

`caches(d/p/f)` is directory handles, live process entries, and file sizes. `readers` is total, alive, and gave-up counts. `decoded` is raw events that produced a usable record. `lost(path/overflow/rename/side/unparsed)` is pathless drops, overflow records, renames with no placeable side, renames with one missing side, and unread info records. `writer_lost` and `disk_lost` are output records lost to broadcast lag and a full disk-retry buffer. `rss` is read from `/proc/self/statm`.

## Limits

**A short-lived process can have empty `comm` and `cmd`.** The kernel emits a cn_proc `COMM` event when a process renames itself with `prctl(PR_SET_NAME)` or writes `/proc/<pid>/comm`, not on `exec`, so a process that spawns, execs, and exits between two drains has no tracker metadata. Its file event still carries `pid`; `tgid`, `ppid`, and `chain` depend on the fork event having reached the tracker before the record is published. The chain follows immutable creation lineage through retained tombstones and is rebuilt after the second drain only for the same process generation: a fork that was already queued is included, an exited ancestor stays visible while its tombstone is retained, and a pid reused after the reader took the event is left unattributable instead of inheriting the newer process. A fork that never reached the tracker leaves the chain empty. `comm` prefers a live `/proc` read, then tracker metadata, then the retired attribution snapshot; `cmd` falls back to `/proc`, which may already be gone. A named cmd group cannot match such a process because the match uses `comm`. Long-lived processes are covered by the bootstrap `/proc` scan and later `COMM` events. The kernel-side detail is in [Design](DESIGN.md#process-tracking).

**An event whose path cannot be resolved is dropped.** fsmon deliberately does not request `CAP_DAC_READ_SEARCH`, so `open_by_handle_at` is unavailable and the resolver's syscall fallback is turned off. A directory handle missing from the cache means the event has no path, cannot match an entry, and is discarded. `dir_cache_misses` counts lookup failures; `events_dropped_no_path` counts the events, which can be fewer because one event may query more than one handle.

**The daemon ignores its own events and one fixed path.** Events with the daemon's PID are skipped to prevent a log feedback loop. Events under `/var/log/fsmon` are skipped unconditionally, even when `logging.path` points somewhere else; the subscription path applies the same filter to `_global` subscribers.

**A slow subscriber loses the oldest events.** The broadcast channel has a fixed capacity (`subscribe_buf`, default 4096). A subscriber that cannot keep up receives the newest events after the gap; when the event writer is the receiver that falls behind, it prints `EventLogWriter dropped <n> events (disk too slow)` and adds `n` to `writer_lagged`.

**Fanotify queue overflow loses events at the kernel boundary.** A finite reader channel makes reader tasks block when the channel is full, so the kernel queue absorbs the backlog; when that queue overflows, the reader counts the overflow record, prints `fanotify queue overflow - N overflow record(s); an unknown number of events were lost`, and continues. `fanotify_overflows` is an episode count, not an event count.

**The log directory must not overlap a monitored path.** A recursive entry that contains the log directory, or an entry equal to it, is rejected at add time and at daemon startup. The check prevents the daemon from monitoring its own writes.

**Configuration changes need a restart.** `SIGHUP` re-reads the monitored store, not `fsmon.toml`. Changing the log directory, chain mode, cache sizes, or watchdog settings while the daemon runs has no effect until it restarts.

**The daemon appends; it does not rotate or delete.** `logrotate`, `systemd-tmpfiles`, or another consumer owns retention. The writer follows a rename-and-create rotation by comparing the path's `(dev, ino)` before each write.
