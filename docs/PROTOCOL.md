# fsmon socket protocol

The daemon speaks newline-delimited JSON over a Unix stream socket. A connection carries one `SocketCmd`, and every response except a subscription is a serialized `Result<SocketResponse, SocketError>`. User-facing behavior is in [Specification](SPEC.md); the fanotify topology and event pipeline are in [Design](DESIGN.md).

## Transport

The daemon listens on a Unix stream socket at `$XDG_RUNTIME_DIR/fsmon/daemon.sock`, falling back to `/run/user/<UID>/fsmon/daemon.sock`. The socket directory is mode `0700` and owned by the original user; the socket itself is mode `0666`.

A connection carries exactly one command. The client writes one JSON value followed by a newline, then may half-close its write side. The server accumulates lines until the accumulated text parses as a JSON value, then dispatches the command. For every command except `Subscribe`, the server writes one newline-terminated JSON response and closes the connection.

There is no length prefix, handshake, authentication exchange, or protocol-version field. A client that needs to know whether it is talking to a compatible daemon must match the daemon version; breaking changes to the enum encoding are possible before 1.0.

## Requests

`SocketCmd` is an externally tagged serde enum. Unit variants are JSON strings; data variants are a one-key object.

| Command | Encoding |
| --- | --- |
| List monitored entries | `"List"` |
| Health snapshot | `"Health"` |
| Add a path at runtime | `{"Add":{...}}` |
| Remove a path at runtime | `{"Remove":{...}}` |
| Subscribe to events | `{"Subscribe":{...}}` |

### Add

```json
{"Add":{"path":"/var/www","recursive":true,"types":["MODIFY","CREATE"],"size":">1MB","track_cmd":"nginx","max_depth":2}}
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `path` | string | yes | Path to monitor. The daemon canonicalizes it when it exists. |
| `recursive` | boolean | no | Absent means `false`. |
| `types` | array of strings | no | Event type names. Absent means the default mask with no output-type filter. An empty array selects the default kernel mask but leaves no event type enabled for output, so no records match. |
| `size` | string | no | Size filter, for example `>1MB` or `100MB` (interpreted as `>=100MB`). |
| `track_cmd` | string | no | Cmd group. `"_global"` and absent both mean the global group. |
| `max_depth` | integer | no | Recursive depth limit. `0` marks only the root. |

`Add` changes runtime state only. It does not write the monitored store. A later daemon restart loses the entry unless the client also updated the store, which is what the `fsmon add` CLI does before sending this command.

The daemon validates the path against the `/proc/self` blocklist, rejects a path that is the log directory or a recursive path that contains it, rejects `track_cmd == "fsmon"`, and accepts a path that does not exist by putting it in the pending set. Adding the same `(path, track_cmd)` pair replaces its options and re-marks the path with the union of remaining masks.

### Remove

```json
{"Remove":{"path":"/var/www","track_cmd":"nginx"}}
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `path` | string | yes | Path to stop monitoring. |
| `track_cmd` | string | no | Cmd group to remove. Absent removes the path from every cmd group. |

`Remove` changes runtime state only. The CLI sends one `Remove` per path after rewriting the store. Removing a path that has no remaining cmd group removes its inode mark and may drop the filesystem group when its reference count reaches zero.

### Subscribe

```json
{"Subscribe":{"types":["CREATE","DELETE"],"track_cmd":"nginx"}}
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `types` | array of strings | no | Keep only these event types. Absent means all types. Invalid names are ignored; if no valid name remains, no events match. |
| `track_cmd` | string | no | Keep records whose `group` equals this value. `"_global"` keeps the global group; a named value keeps that group. Absent keeps all records. |

`Subscribe` is the only command whose connection stays open. The server first writes a bare `"Ok"` line, then one JSONL event per line until the client disconnects or the daemon stops. There is no replay: the subscription starts at the current point in the broadcast stream, and a subscriber that falls behind loses the oldest events.

## Responses

A non-subscribe response is a serialized `Result<SocketResponse, SocketError>`, so every response is wrapped in `Ok` or `Err`.

| Outcome | Wire form | Payload |
| --- | --- | --- |
| Success, no payload | `{"Ok":"Ok"}` | Unit response `Ok`. |
| Monitored paths | `{"Ok":{"Paths":[...]}}` | Array of `PathEntry`. |
| Health | `{"Ok":{"Health":{...}}}` | One `HealthInfo`. |
| Permanent error | `{"Err":{"Permanent":"..."}}` | Message that will persist after a daemon restart. |
| Transient error | `{"Err":{"Transient":"..."}}` | Runtime failure, or invalid command. |

A malformed command produces a transient error before any command runs:

```json
{"Err":{"Transient":"Invalid command: expected `:` at line 1 column 8"}}
```

`fsmon health` parses the `Ok` envelope and prints the `SocketResponse::Health` enum as pretty JSON: the outer `Health` key remains, while the wire `Ok` does not. The CLI output and the wire response therefore have different shapes.

### PathEntry

`List` returns the runtime entries, in insertion order. The same path can appear more than once when it belongs to several cmd groups.

```json
{"cmd":"_global","path":"/var/www","recursive":true,"types":null,"size":null}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `cmd` | string | Cmd group. The global group is `_global`. |
| `path` | string | Absolute monitored path. |
| `recursive` | boolean | Whether the entry covers subdirectories. |
| `types` | array or null | Configured event types, or `null` for the default mask. |
| `size` | string or null | Size filter reconstructed as `<op><size>`, or `null`. |
| `max_depth` | integer, omitted | Present only when a depth limit is configured. |
| `symlink_target` | omitted | Never serialized. |

### HealthInfo

```json
{
  "uptime_secs": 3600,
  "channel_type": "unbounded",
  "monitored_paths": 3,
  "reader_groups": 2,
  "readers": [
    {"alive": true, "restarts": 1, "fd": 16}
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
```

| Field | Type | Meaning |
| --- | --- | --- |
| `uptime_secs` | integer | Seconds since the monitor was constructed. |
| `channel_type` | string | `unbounded`, or `bounded(<capacity>)` when `channel_capacity` is set. A capacity of `0` is reported as configured but runs as unbounded. |
| `monitored_paths` | integer | Number of runtime `(path, cmd)` entries; duplicates across cmd groups count separately. |
| `reader_groups` | integer | Number of filesystem groups. |
| `readers` | array | One entry per filesystem group, index-aligned with the group map. |
| `readers[].alive` | boolean | False only after the restart budget was exhausted. |
| `readers[].restarts` | integer | Spawn count, including the initial spawn. |
| `readers[].fd` | integer | Fanotify fd number in the daemon process. |
| `unprivileged` | boolean | The group is `FANOTIFY_UNPRIV`; PID attribution is degraded to `0`. |
| `dir_cache_misses` | integer | Directory-handle lookups that produced no path. One event can cause more than one lookup. |
| `reader_decoded` | integer | Raw events that produced at least one usable record. |
| `events_dropped_no_path` | integer | Events dropped because no path could be recovered. |
| `fanotify_overflows` | integer | Overflow records; each represents an unknown number of lost events. |
| `rename_sides_missing` | integer | Renames where exactly one half could be placed; the other half was recorded. |
| `writer_lagged` | integer | Output records missed by the log writer's lagging receiver. |
| `disk_dropped` | integer | Output records dropped because the disk-retry buffer was full. |
| `factory_alive` | boolean | The privileged fanotify factory subprocess is running. |

The loss counters and `unprivileged`, `dir_cache_misses`, and `factory_alive` carry `#[serde(default)]`, so an older daemon's response can be parsed without them.

## Event records

Subscribers receive the same `FileEvent` shape that the event writer writes to `events.jsonl`. Event construction is in [Design](DESIGN.md#event-pipeline); user-visible limits are in [Specification](SPEC.md#limits); this table defines the wire names and types.

| Field | Type | Notes |
| --- | --- | --- |
| `time` | string | RFC 3339 UTC with `Z`. |
| `time_unix_us` | integer | Microseconds since the Unix epoch. Missing in records written before this field existed. |
| `event_type` | string | One of the values below. |
| `path` | string | Absolute path. |
| `pid` | integer | Causing process; `0` when attribution is degraded. |
| `comm` | string | Process name, possibly empty. |
| `cmd` | string | Command line, possibly empty. |
| `group` | string | Cmd group that routed the record: `_global` or a named group. Missing in old records means `_global`. |
| `user` | string | User name, or the file owner when the process is gone. |
| `file_size` | integer | Size at recording time, possibly `0` when unknown. |
| `ppid` | integer | Parent thread-group ID; missing in old logs means `0`. |
| `tgid` | integer | Thread-group ID; missing in old logs means `0`. |
| `chain` | array | Immutable creation-lineage links; missing in old logs means `[]`. Each link has `pid`, `comm`, `cmd`, and `user`; a retired ancestor's names may be empty, but its PID remains. |
| `fs_error` | array, omitted | `FS_ERROR` only: `[negative errno, merged count]`. |

`event_type` values are `ACCESS`, `MODIFY`, `CLOSE_WRITE`, `CLOSE_NOWRITE`, `OPEN`, `OPEN_EXEC`, `ATTRIB`, `CREATE`, `DELETE`, `DELETE_SELF`, `MOVED_FROM`, `MOVED_TO`, `MOVE_SELF`, `FS_ERROR`, and `RENAME`. `RENAME` is the kernel's fused rename bit and is not emitted as a record: the daemon expands it into `MOVED_FROM` and `MOVED_TO`. `FS_ERROR` is parsed but not requested on inode marks.

A subscription filter by type compares `event_type` after that expansion. Selecting `RENAME` in `Subscribe.types` therefore matches no delivered record.

## Command effects

| Command | Reaches | Persists | Visible to `fsmon monitored` |
| --- | --- | --- | --- |
| `Add` | Running daemon's marks | no | no |
| `Remove` | Running daemon's marks | no | no |
| `List` | Runtime `monitored_entries` | no | n/a |
| `Health` | Runtime snapshot | no | n/a |
| `Subscribe` | Broadcast stream | no | n/a |

The CLI is the layer that makes `Add` and `Remove` persistent: it rewrites the store first, then sends the socket command. A raw socket client owns that ordering itself.

## Security

The socket has no authentication, no user check, and no per-command authorization. Any process that can open the socket can add or remove runtime monitoring, list paths, read health, and subscribe to all events. The access boundary is the runtime directory: `$XDG_RUNTIME_DIR` is normally mode `0700` and owned by the user, and the daemon creates its `fsmon` subdirectory with mode `0700`. The socket's `0666` mode is what lets a daemon started as root serve the user who owns the runtime directory.

The daemon validates an `Add` path against the built-in `/proc/self` block, the log-directory overlap rule, and the `fsmon` cmd name. It does not authenticate the peer beyond filesystem access. `List` reveals every monitored path; `Subscribe` reveals every event and its process metadata; `Health` reveals the daemon's uptime, fds, and loss counters.

The singleton lock is a separate file (`$XDG_RUNTIME_DIR/fsmon/lock`, mode `0666`) and is not part of this protocol. It carries no data; only the `flock(2)` state matters.
