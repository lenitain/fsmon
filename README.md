# fsmon

Real-time Linux filesystem change monitoring with process attribution.

[![Crates.io](https://img.shields.io/crates/v/fsmon)](https://crates.io/crates/fsmon)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/lenitain/fsmon/actions/workflows/ci.yml/badge.svg)](https://github.com/lenitain/fsmon/actions/workflows/ci.yml)

fsmon watches files and directories through fanotify and writes every change as one JSONL record naming the process behind it: PID, `comm`, `cmd`, user, parent PID, thread-group ID, and the ancestry chain. A resident daemon owns the fanotify marks and the cn_proc process topology. `fsmon add`, `remove`, `monitored`, `health`, `init`, and `cd` manage that daemon; `daemon` runs it.

## Resident daemon

Fanotify marks and process topology are kernel state that has to outlive one command. The daemon creates one privileged fanotify group per filesystem, keeps subdirectories marked as they appear and disappear, and correlates each event with the process tree at the moment the event is handled. `add` and `remove` update the store whether or not the daemon runs and apply live when it does; `monitored` and `health` read state without contacting the daemon. Recording and live subscriptions need the daemon.

**Process attribution needs `CAP_SYS_ADMIN` for one operation**: creating a privileged fanotify group. Without it the kernel blanks `metadata.pid` for events caused by other processes, so `pid` becomes `0`. The daemon confines that capability to a forked, seccomp-filtered fanotify factory and runs the rest of its work with no capabilities. The factory, its seccomp filter, and the capability drop are in [Design](docs/DESIGN.md#privilege-model); the unit that grants the capability is in [Installation](docs/INSTALL.md#install-the-systemd-unit).

## Quick start

```bash
cargo install fsmon
sudo fsmon init --service
sudo systemctl enable --now fsmon

fsmon add _global --path /var/www -r
tail -F ~/.local/state/fsmon/events.jsonl \
  | jq 'select(.path | startswith("/var/www"))'
```

Each line is one record. `time` is RFC 3339 UTC; `time_unix_us` is the same instant as microseconds since the epoch, for sorting and filtering:

```bash
# Changes under /srv in the last hour
jq 'select(.path | startswith("/srv"))
    | select(.time_unix_us >= (now * 1000000 - 3600000000))' \
  ~/.local/state/fsmon/events.jsonl

# Who touched this file, and what launched it
jq 'select(.path == "/srv/app/config.yml")
    | {time, event_type, pid, comm, cmd, user, chain}' \
  ~/.local/state/fsmon/events.jsonl

# Latest event per path
jq -n 'reduce inputs as $e ({}; .[$e.path] = $e)
       | [.[]] | sort_by(.time_unix_us) | reverse[]' \
  ~/.local/state/fsmon/events.jsonl
```

`chain` is present for named cmd groups and, by default, for `_global` entries. It is captured when the event is handled and rebuilt after the second proc drain only for the same process generation, so a fork that was already queued still appears, an exit in between keeps the earlier chain, and a reused pid keeps the old generation's chain. Set `[daemon].chain_global = false` to skip chain building for high-volume global watches.

`sudo fsmon init --service` writes a hardened systemd unit that runs as the invoking user with only `CAP_SYS_ADMIN`. `sudo fsmon daemon` runs the same daemon in the foreground; `FSMON_ALLOW_UNPRIVILEGED=1` accepts degraded attribution (`pid: 0`) instead of refusing to start.

## Retention

The daemon appends to `<logging.path>/events.jsonl` and follows rename-based rotation: before each write it compares the path's inode with the open descriptor, so `logrotate` can move the old file and create a new one. There is no `clean` command and no built-in retention. Rotate and delete with the tools that already own that job:

```conf
# /etc/logrotate.d/fsmon
/var/log/fsmon/events.jsonl {
    daily
    rotate 30
    compress
    missingok
    notifempty
    create 0644 user user
}
```

Live consumers can subscribe to the daemon's Unix socket instead of following the file. The subscription and the file receive the same records.

## Current state

The crate version is 0.5.7; the [changelog](docs/CHANGELOG.md) has an Unreleased entry for the stream changes in this checkout. Linux only. The crate is pre-1.0, so a minor release may change behavior. The daemon uses fanotify FID marks and event-driven cn_proc tracking; Rust 1.88 or newer builds the crate. What each command records and returns is in [Specification](docs/SPEC.md); the JSONL fields and socket messages are in [Protocol](docs/PROTOCOL.md).

## Documentation

| Document | Reader |
| --- | --- |
| [Specification](docs/SPEC.md) | What is recorded, how paths are added and configured, how the stream behaves |
| [Installation](docs/INSTALL.md) | Build, install, systemd, verification, upgrade, removal, troubleshooting |
| [Design](docs/DESIGN.md) | Startup order, privilege model, fanotify topology, event pipeline, failures |
| [Protocol](docs/PROTOCOL.md) | Socket commands, responses, event fields, subscription framing |
| [Changelog](docs/CHANGELOG.md) | Version history |

[Extensions](extensions/README.md) has runnable consumers for the JSONL stream and the subscription socket. [Benchmark](benchmark/README.md) and [tests](tests/README.md) cover event verification and performance measurement.
