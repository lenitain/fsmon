# Installation

Install fsmon from crates.io or build the checkout against its sibling crates, then create the config file and the systemd unit that grants the fanotify factory its capability. Command behavior is in [Specification](SPEC.md); the factory and capability drop are in [Design](DESIGN.md#privilege-model).

## Requirements

- Linux with fanotify. The daemon uses FID marks with `FAN_REPORT_DIR_FID` and `FAN_REPORT_NAME` (Linux 5.9), and the default event mask includes `FAN_RENAME` (Linux 5.17). Use Linux 5.17 or newer for the default mask; the daemon's group-creation error names Linux 5.9 as its floor.
- `CAP_SYS_ADMIN` for the daemon's fanotify factory. Nothing else in the daemon needs a capability.
- Rust 1.88 or newer to build from source. `cargo install fsmon` uses the published crate and its crates.io dependencies.
- systemd is optional. The unit is the recommended way to grant the capability; a foreground `sudo fsmon daemon` works without it.

Process tracking uses the kernel's cn_proc connector. If the connector cannot be created, the daemon prints `[WARNING] Failed to create proc connector` and continues with whatever the one-shot `/proc` baseline provided; file events still arrive, but the process tree is not maintained.

## Install from crates.io

```bash
cargo install fsmon
```

The binary is installed into Cargo's bin directory, usually `~/.cargo/bin/fsmon`. The installed binary is the one `fsmon init --service` writes into the unit, so install first and generate the unit second. If `sudo` cannot find `fsmon` because its `secure_path` excludes `~/.cargo/bin`, pass the resolved path: `sudo "$(command -v fsmon)" init --service`.

## Build from a checkout

The checkout declares sibling checkouts as path dependencies. Clone those repositories next to `fsmon`:

```bash
git clone https://github.com/lenitain/fsmon.git
cd ..
git clone https://github.com/lenitain/fanotify-fid.git
git clone https://github.com/lenitain/proc-connector.git
git clone https://github.com/lenitain/proc-tree.git
git clone https://github.com/lenitain/sizefilter.git
git clone https://github.com/lenitain/timefilter.git
cd fsmon
cargo build --release
```

The resulting binary is `target/release/fsmon`. `.github/scripts/fetch-path-deps.sh` materializes the same layout for CI: it downloads the exact crate version from crates.io when it is published, otherwise clones the matching tag, and finally `main`; it then checks that the checkout's `Cargo.toml` version matches the required version.

## Create the configuration

```bash
fsmon init
```

This creates `$XDG_CONFIG_HOME/fsmon/fsmon.toml`, falling back to `~/.config/fsmon/fsmon.toml`. The file is a reference: the two path keys are active with their default values, and every other option is commented out. An unmodified file loads those defaults. `fsmon init` creates only the config file and its parent directory. The store directory is created by `fsmon add` on first use; the event stream's directory and file are created by `fsmon daemon` or `fsmon cd -l`.

If the file already exists, the command prints `Exists config: <path>` and leaves it alone. The default locations are:

| Data | Path |
| --- | --- |
| Configuration | `~/.config/fsmon/fsmon.toml` |
| Monitored store | `~/.local/share/fsmon/monitored.jsonl` |
| Event stream | `~/.local/state/fsmon/events.jsonl` |
| Socket | `$XDG_RUNTIME_DIR/fsmon/daemon.sock`, or `/run/user/<UID>/fsmon/daemon.sock` |
| Singleton lock | `$XDG_RUNTIME_DIR/fsmon/lock`, or `/run/user/<UID>/fsmon/lock` |

The `fsmon` runtime subdirectory is created with mode `0700`; the socket is mode `0666`, so the daemon's own user can connect to a daemon that was started as root. The lock file is also `0666` and carries no data; it exists only to be locked with `flock(2)`.

## Install the systemd unit

```bash
sudo fsmon init --service
```

This writes `/etc/systemd/system/fsmon.service`, runs `systemctl daemon-reload`, and prints the commands to start and inspect the service. It requires root and uses the path of the running `fsmon` binary as `ExecStart`, the invoking user as `User=`, and the current configuration to compute `ReadWritePaths=` and `WatchdogSec=`.

The generated unit has these properties:

| Setting | Value and reason |
| --- | --- |
| `Type=notify` | The daemon sends `READY=1` after initialization; `fsmon init --service` also supplies `WatchdogSec=` when `[watchdog].interval_secs` is configured. |
| `User=` | The user resolved through `SUDO_UID` when the installer ran under sudo, otherwise the invoking user. |
| `ExecStart=` | The absolute path of the `fsmon` binary that ran `init --service`, followed by `daemon`. |
| `AmbientCapabilities=`, `CapabilityBoundingSet=` | `CAP_SYS_ADMIN` only. The forked fanotify factory inherits it; the main process drops it after the initial marks exist. |
| `NoNewPrivileges=yes` | Prevents the daemon or its children from regaining privilege through exec. |
| `Restart=always`, `RestartSec=5`, `StartLimitBurst=5`, `StartLimitIntervalSec=300` | Restart a failed daemon, but not without bound. |
| `RestartPreventExitStatus=2` | Exit code 2 means a configuration or permanent startup error that a restart cannot fix. |
| `ProtectSystem=strict`, `ProtectHome=read-only` | The filesystem is read-only except for `ReadWritePaths=`. |
| `ReadWritePaths=` | The store's parent directory, the configured log directory, and the runtime directory. A configuration change to those paths requires regenerating the unit. |
| `SystemCallFilter=@system-service fanotify_init fanotify_mark` | The two fanotify syscalls are in systemd's `@privileged` set and are not part of `@system-service`, so they are listed explicitly. |
| `PrivateTmp=` | Deliberately absent. A private `/tmp` would hide monitored paths under `/tmp`. |

The unit file is not overwritten. If it already exists, `fsmon init --service` prints `Exists systemd service: /etc/systemd/system/fsmon.service` and the command to delete it. Regenerate it after changing `[monitored].path`, `[logging].path`, or the watchdog settings:

```bash
sudo rm /etc/systemd/system/fsmon.service
sudo fsmon init --service
```

`WatchdogSec` comes from the configuration file, not from `fsmon daemon --watchdog-interval`. A command-line watchdog interval is not visible to `fsmon init --service`.

## Start and stop

```bash
sudo systemctl enable --now fsmon
sudo systemctl status fsmon
journalctl -u fsmon -f
sudo systemctl stop fsmon
```

`enable --now` starts the unit immediately and enables it at boot. `journalctl -u fsmon -f` follows the daemon's stderr, including the configuration summary, privilege warnings, and the metrics line.

## Run in the foreground

```bash
sudo fsmon daemon
```

The daemon prints the resolved store, log, lock, and socket paths, creates the fanotify groups, prints the active entries, and then runs until Ctrl+C or `SIGTERM`. `SIGTERM` and Ctrl+C drain the event channel before exiting.

`sudo` gives the daemon every capability, including `CAP_NET_ADMIN` and `CAP_DAC_READ_SEARCH`; it drops all of them after startup. If you do not need the systemd unit and want to test attribution, this is the simplest path.

Without `CAP_SYS_ADMIN`, the daemon refuses to start:

```text
fsmon requires CAP_SYS_ADMIN to create a privileged fanotify group.
Without it the kernel blanks the pid of events caused by other processes
(fanotify_user.c: `metadata.pid = 0`), so process attribution silently fails.
Start fsmon through the hardened systemd unit
(`AmbientCapabilities=CAP_SYS_ADMIN`, see 'fsmon init --service'),
or set FSMON_ALLOW_UNPRIVILEGED=1 to accept the degraded mode.
```

`FSMON_ALLOW_UNPRIVILEGED=1` accepts that mode deliberately; any value other than `0` enables it. `fsmon health` then reports `"unprivileged": true`, and events caused by other processes carry `pid: 0`.

## Add and remove paths

No root is needed for path management. `fsmon add` writes the store directly and tells the running daemon to apply the change:

```bash
fsmon add _global --path /var/www -r
fsmon add nginx --path /var/log/nginx -t MODIFY -t CREATE
fsmon remove nginx --path /var/log/nginx
```

The store is `~/.local/share/fsmon/monitored.jsonl` by default; change `[monitored].path` to move it. The daemon reloads the store on `SIGHUP`. Removing an entire group with `fsmon remove <CMD>` updates only the store; send `SIGHUP` or restart the daemon to stop monitoring its active paths. `SIGHUP` adds paths that are not active and removes active paths that disappeared, but it does not apply changed options to a path that is already active; use `fsmon add` with the new options for that.

## User and path resolution

The daemon may run as root through sudo or as the target user through systemd. It resolves the **original user** with this order:

| Order | Source | Condition |
| --- | --- | --- |
| 1 | `SUDO_UID` / `SUDO_GID` | `SUDO_USER` exists and its passwd entry matches the UID. A mismatched pair falls through to `loginuid`. |
| 2 | Owner of `$HOME` | Effective UID is 0 and `HOME` is not `/root`. |
| 3 | `/proc/self/loginuid` | The value is set and is not `4294967295`; the UID has a passwd entry. |
| 4 | Effective UID / GID | The normal unprivileged case. |

The home directory comes from the passwd entry for the resolved UID when `SUDO_UID` is the source; otherwise `~` expands from `HOME`, which systemd sets to the service user's home. `SUDO_UID` without `SUDO_USER` is accepted when the UID has a passwd entry. `SUDO_UID` is verified against `SUDO_USER` and the passwd database before it is trusted; a mismatch falls through to `loginuid`.

Path resolution uses the same user:

- `XDG_CONFIG_HOME` is honored for a normal user and ignored for root, which uses `$HOME/.config`.
- `~` in `[monitored].path` and `[logging].path` expands to the resolved home directory.
- The runtime directory is `$XDG_RUNTIME_DIR` when set, otherwise `/run/user/<UID>`; the daemon and CLI derive the socket and lock paths from the same rule.

## Verify that it works

```bash
fsmon health | jq '.Health | {unprivileged, factory_alive, dir_cache_misses}'
fsmon add _global --path /tmp/fsmon-check -r
mkdir -p /tmp/fsmon-check
touch /tmp/fsmon-check/probe
tail -n 50 ~/.local/state/fsmon/events.jsonl \
  | jq 'select(.path == "/tmp/fsmon-check/probe")'
```

A working daemon has `unprivileged: false` and `factory_alive: true`. The stream should contain a `CREATE` record for `/tmp/fsmon-check/probe` with a nonzero `pid`; `comm` and `cmd` may be empty for this short-lived process, which is a kernel limitation rather than a setup failure. The record's `group` is `_global`, and its `chain` is built from whatever fork events reached the tracker.

If no record appears, check `[logging].path` and whether the daemon was started with a different configuration. The daemon appends to `<logging.path>/events.jsonl`; it does not answer queries itself.

## Man pages and shell completions

```bash
fsmon init --completions
```

This writes:

| Shell | Path |
| --- | --- |
| Man pages | `~/.local/share/man/man1/fsmon.1` and `fsmon-<command>.1` |
| Fish | `~/.config/fish/completions/fsmon.fish` |
| Bash | `~/.local/share/bash-completion/completions/fsmon` |
| Zsh | `~/.local/share/zsh/site-functions/_fsmon` |
| Nushell | `~/.local/share/nushell/completions/fsmon.nu` |

Existing files are skipped. The man-page step returns early when `fsmon.1` already exists, so delete the file to regenerate it. `fsmon init --completions` also creates the config file when it is missing. Restart the shell or follow the message printed by the command to activate the completions.

## Upgrade

```bash
sudo systemctl stop fsmon
cargo install fsmon --force
sudo systemctl start fsmon
```

`cargo install` refuses to overwrite an existing binary without `--force`. The unit keeps the absolute binary path recorded when it was generated; if the new installation lives somewhere else, edit `ExecStart=` or delete the unit and run `sudo fsmon init --service` again. Configuration files, the store, and logs are not touched by an upgrade.

The crate follows semantic versioning; before crossing a minor version, read the [changelog](CHANGELOG.md).

## Uninstall

```bash
sudo systemctl disable --now fsmon
sudo rm /etc/systemd/system/fsmon.service
sudo systemctl daemon-reload
cargo uninstall fsmon
```

The data directories are separate from the binary and are not removed by Cargo:

```bash
rm -rf ~/.config/fsmon ~/.local/share/fsmon ~/.local/state/fsmon
```

`~/.local/state/fsmon` contains the event history; delete it only when the history is no longer needed. The runtime socket is unlinked and recreated the next time a daemon starts in that runtime directory; the lock file is reused and its `flock(2)` is released when the daemon exits. Man pages and shell completions generated by `fsmon init --completions` live under `~/.local/share/man`, `~/.config/fish`, and the other shell data directories; `cargo uninstall` does not remove them.

## Replace another file monitor

fsmon does not import another monitor's configuration or history. Stop the old agent first, then add the paths to fsmon. Two fanotify consumers can coexist, but they duplicate event capture and log storage. Stopping the old service also prevents two processes from attributing the same changes.

## Troubleshooting

| Symptom | Cause | Action |
| --- | --- | --- |
| `Installing a systemd service requires root privileges.` | `init --service` ran as an unprivileged user. | Run it through `sudo`. |
| `Another fsmon daemon is already running` | The `flock(2)` singleton lock is held by another daemon in the same runtime directory. | Stop the other daemon, or use a different `XDG_RUNTIME_DIR`. |
| `fsmon requires CAP_SYS_ADMIN ...` and exit code 2 | The daemon cannot create a privileged fanotify group. | Run it through the systemd unit, or set `FSMON_ALLOW_UNPRIVILEGED=1` to accept `pid: 0`. |
| `fsmon health` prints `Failed to connect to daemon` | No daemon is listening at the socket path. | Start the service, or check `XDG_RUNTIME_DIR` and the daemon's startup output. |
| `fsmon health` reports `"unprivileged": true` | The process lacks `CAP_SYS_ADMIN`. | Use the unit with `AmbientCapabilities=CAP_SYS_ADMIN`; confirm the unit file was generated from the current config. |
| `No entries configured. Waiting for socket commands` | The store is empty. | Run `fsmon add <cmd> --path <path>`. |
| `Cannot monitor '<path>': this path is the log directory itself` | `add` or the daemon rejected a path that overlaps `[logging].path`. | Choose a path outside the log directory, or move the logs. |
| `Path '...' does not exist yet — will start monitoring when created.` | The path is pending. | Create it, or verify the parent exists; the daemon retries when the path appears. |
| `events.jsonl` is missing | File logging is disabled, the log directory is missing, or the daemon has not written an event yet. | Check `[logging].path`; file logging is created on the first event. |
| `comm` or `cmd` is empty for a `touch`-like process | The process exited before `/proc` could be read, and the kernel does not emit `COMM` on `exec`. | Expected; `pid` is still recorded. `tgid`, `ppid`, and `chain` depend on the fork event having reached the tracker. |
| `dir_cache_misses` grows | An event's parent directory handle was not in the cache, so its path was dropped. | Increase `[cache].dir_capacity` or `[cache].dir_ttl_secs`; check for a rename-heavy workload. |
| `EventLogWriter dropped <n> events (disk too slow)` | The event writer fell behind the broadcast channel. | Check disk latency and `disk_buf`; raising `[cache].subscribe_buf` gives the writer more buffer at the cost of memory. |
| `fanotify queue overflow` | The kernel event queue overflowed. | Reduce the event rate, raise the read buffer, or set a finite `[cache].channel_capacity` to cap memory; blocking readers leaves the kernel queue as the final backstop. |
| `Exists systemd service` after a config change | The installer never overwrites an existing unit. | Delete the unit, then run `sudo fsmon init --service` again. |
| Man pages or completions are stale | Generation skips files that already exist. | Delete the specific file under `~/.local/share/man` or the shell completion directory, then rerun `fsmon init -c`. |
