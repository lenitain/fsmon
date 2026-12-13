# fsmon

Real-time Linux filesystem change monitoring with process attribution.

[![Crates.io](https://img.shields.io/crates/v/fsmon)](https://crates.io/crates/fsmon)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/lenitain/fsmon/actions/workflows/ci.yml/badge.svg)](https://github.com/lenitain/fsmon/actions/workflows/ci.yml)

fsmon watches files and directories through fanotify and writes every change as a JSONL record naming the process behind it: PID, `comm`, `cmd`, user, parent PID, thread-group ID, and the current ancestry chain. A resident daemon owns the fanotify marks and the cn_proc process topology; `fsmon add`, `remove`, `monitored`, `query`, `changes`, `clean`, and `health` edit the store, read the logs, or send commands to that daemon.

## Resident daemon

Fanotify marks and process topology are kernel state that has to outlive one command. The daemon creates one privileged fanotify group per filesystem, keeps subdirectories marked as they appear and disappear, and correlates each event with the process tree at the moment the event is handled. `add` and `remove` update the store whether or not the daemon runs and apply live when it does; `query`, `changes`, `clean`, and `monitored` read the store and logs without contacting it. Recording and live subscriptions need the daemon.

**Process attribution needs `CAP_SYS_ADMIN` for one operation**: creating a privileged fanotify group. Without it the kernel blanks `metadata.pid` for events caused by other processes, so `pid` becomes `0`. The daemon confines that capability to a forked, seccomp-filtered fanotify factory and runs the rest of its work with no capabilities. The factory, its seccomp filter, and the capability drop are in [Design](docs/DESIGN.md#privilege-model); the unit that grants the capability is in [Installation](docs/INSTALL.md#install-the-systemd-unit).

## Quick start

```bash
cargo install fsmon
sudo fsmon init --service
sudo systemctl enable --now fsmon

fsmon add _global --path /var/www -r
fsmon query _global -t '>1h' | jq 'select(.cmd == "nginx")'
```

`fsmon init --service` writes a hardened systemd unit that runs as the invoking user with only `CAP_SYS_ADMIN`. `sudo fsmon daemon` runs the same daemon in the foreground; `FSMON_ALLOW_UNPRIVILEGED=1` accepts degraded attribution (`pid: 0`) instead of refusing to start.

## Current state

Version 0.5.7. Linux only. The crate is pre-1.0, so a minor release may change behavior; the [changelog](docs/CHANGELOG.md) records the changes. The daemon uses fanotify FID marks and event-driven cn_proc tracking; Rust 1.88 or newer builds the crate. What each command records and returns is in [Specification](docs/SPEC.md); the JSONL fields and socket messages are in [Protocol](docs/PROTOCOL.md).

## Documentation

| Document | Reader |
| --- | --- |
| [Specification](docs/SPEC.md) | What is recorded, how paths are added, queried, cleaned, and configured |
| [Installation](docs/INSTALL.md) | Build, install, systemd, verification, upgrade, removal, troubleshooting |
| [Design](docs/DESIGN.md) | Startup order, privilege model, fanotify topology, event pipeline, failures |
| [Protocol](docs/PROTOCOL.md) | Socket commands, responses, event fields, subscription framing |
| [Changelog](docs/CHANGELOG.md) | Version history |

[Extensions](extensions/README.md) has runnable consumers for the JSONL log and the subscription socket. [Benchmark](benchmark/README.md) and [tests](tests/README.md) cover event verification and performance measurement.
