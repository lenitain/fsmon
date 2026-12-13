use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::process;

use fsmon::warning_log;

/// 目标目录类型，用于 `fsmon cd` 命令
#[derive(Debug, Clone, Copy)]
pub enum CdTarget {
    /// 日志目录（默认）
    Log,
    /// 监控路径存储目录
    Monitored,
    /// 配置目录
    Config,
}

impl CdTarget {
    /// 从 bool 参数创建 CdTarget（向后兼容）
    pub fn from_args(monitored: bool, config: bool) -> Self {
        if config {
            CdTarget::Config
        } else if monitored {
            CdTarget::Monitored
        } else {
            CdTarget::Log
        }
    }
}

/// Initialize fsmon configuration and directories.
pub fn cmd_init(service: bool) -> Result<()> {
    fsmon::common::config::Config::init_dirs()?;
    if service {
        eprintln!();
        install_service()?;
    }
    Ok(())
}

/// Build the hardened systemd unit.
///
/// Hardening rationale:
/// - `CAP_SYS_ADMIN` is the *only* capability `fanotify_init()` needs — it
///   clears the group's `FANOTIFY_UNPRIV` flag so pids are not blanked.
/// - `SystemCallFilter=@system-service` covers everything fsmon uses, but
///   `fanotify_init`/`fanotify_mark` live in systemd's `@privileged` group
///   and must be listed explicitly.
/// - `ProtectHome=read-only` also makes `/run/user` read-only, so the
///   runtime socket directory has to be re-opened via `ReadWritePaths=`.
/// - `PrivateTmp=` is deliberately absent: a private /tmp would silently
///   hide monitored paths under /tmp.
fn service_template(
    binary: &str,
    user: &str,
    watchdog_sec: Option<u64>,
    read_write_paths: &[String],
) -> String {
    let watchdog_line = match watchdog_sec {
        Some(secs) => format!("WatchdogSec={}\n", secs),
        None => String::new(),
    };
    let read_write = read_write_paths.join(" ");
    format!(
        r"[Unit]
Description=fsmon - File System Change Monitor
Documentation=man:fsmon(1)
After=local-fs.target
# Must live in [Unit]: systemd has ignored it in [Service] since v229, which
# would silently leave the restart-rate policy at its defaults.
StartLimitIntervalSec=300

[Service]
Type=notify
User={user}
ExecStart={binary} daemon

# fanotify_init() needs CAP_SYS_ADMIN for exactly one thing: clearing the
# group's FANOTIFY_UNPRIV flag. Without it the kernel blanks the pid of
# events caused by other processes. The forked fanotify factory inherits
# this capability; the main process drops it right after startup.
AmbientCapabilities=CAP_SYS_ADMIN
CapabilityBoundingSet=CAP_SYS_ADMIN
NoNewPrivileges=yes

Restart=always
RestartSec=5
RestartPreventExitStatus=2
StartLimitBurst=5
{watchdog_line}
# fsmon only writes its own store, its logs and its runtime socket.
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths={read_write}
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictNamespaces=yes
RestrictRealtime=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes

# fanotify_init/fanotify_mark belong to systemd's @privileged group and are
# NOT part of @system-service, so they must be added explicitly. Everything
# else CAP_SYS_ADMIN could abuse (mount, setns, bpf, open_by_handle_at, ...)
# stays filtered out.
SystemCallFilter=@system-service fanotify_init fanotify_mark
SystemCallArchitectures=native

[Install]
WantedBy=multi-user.target
",
        user = user,
        binary = binary,
        read_write = read_write,
        watchdog_line = if watchdog_line.is_empty() {
            ""
        } else {
            &watchdog_line
        },
    )
}

fn install_service() -> Result<()> {
    // Must be root to write to /etc/systemd/system/
    ensure!(
        nix::unistd::geteuid().is_root(),
        "Installing a systemd service requires root privileges.\n\
         Try: sudo fsmon init --service"
    );

    // Find the binary path
    let binary = std::env::current_exe()
        .context("Failed to determine fsmon binary path")?
        .to_string_lossy()
        .to_string();

    // Resolve the original user's uid/name
    let uid = fsmon::common::config::resolve_uid();

    // `User=` accepts a name or a numeric uid.
    let user_name = users::get_user_by_uid(uid)
        .map(|u| u.name().to_string_lossy().into_owned())
        .unwrap_or_else(|| uid.to_string());

    // Load config to check watchdog settings and resolve store/log paths.
    let mut cfg = fsmon::common::config::Config::load()?;
    cfg.resolve_paths()?;
    let watchdog_cfg = cfg.watchdog.as_ref();
    let watchdog_sec = watchdog_cfg.and_then(|w| {
        w.interval_secs.map(|interval| {
            let multiplier = w.multiplier.unwrap_or(2);
            interval * multiplier
        })
    });

    // Paths the daemon must be able to write: the monitored store directory,
    // the log directory and the runtime directory that holds the sockets.
    let mut read_write_paths: Vec<String> = Vec::new();
    if let Some(parent) = cfg.monitored.path.parent() {
        read_write_paths.push(parent.to_string_lossy().to_string());
    }
    if let Some(ref log_path) = cfg.logging.path {
        read_write_paths.push(log_path.to_string_lossy().to_string());
    }
    let runtime_dir =
        std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", uid));
    if !read_write_paths.iter().any(|p| p == &runtime_dir) {
        read_write_paths.push(runtime_dir);
    }

    let content = service_template(&binary, &user_name, watchdog_sec, &read_write_paths);

    let service_path = Path::new("/etc/systemd/system/fsmon.service");
    if service_path.exists() {
        eprintln!("Exists systemd service: {}", service_path.display());
        eprintln!(
            "  (delete it first if you need to regenerate: sudo rm {})",
            service_path.display()
        );
        return Ok(());
    }

    fsmon::common::config::chown_to_original_user(
        service_path
            .parent()
            .expect("/etc/systemd/system should exist"),
    );

    std::fs::write(service_path, content.as_bytes())
        .with_context(|| format!("Failed to write {}", service_path.display()))?;

    eprintln!("Created systemd service: {}", service_path.display());

    // Run systemctl daemon-reload
    let reload_status = process::Command::new("systemctl")
        .arg("daemon-reload")
        .status()
        .context("Failed to run systemctl daemon-reload")?;

    if !reload_status.success() {
        warning_log!(
            "systemctl daemon-reload exited with status: {}",
            reload_status
        );
    }

    eprintln!();
    eprintln!("Service installed. To start now:");
    eprintln!("  sudo systemctl enable --now fsmon");
    eprintln!();
    eprintln!("To check status:");
    eprintln!("  sudo systemctl status fsmon");
    eprintln!();
    eprintln!("To view logs:");
    eprintln!("  journalctl -u fsmon -f");

    Ok(())
}

/// Open a subshell in the monitored path, log directory,
/// 或配置目录。
pub fn cmd_cd(target: CdTarget) -> Result<()> {
    let mut cfg = fsmon::common::config::Config::load()?;
    cfg.resolve_paths()?;

    let dir = match target {
        CdTarget::Config => {
            // cd to the config directory (~/.config/fsmon/)
            fsmon::common::config::Config::user_path()
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| {
                    let home = fsmon::common::config::guess_home();
                    PathBuf::from(format!("{}/.config/fsmon", home))
                })
        }
        CdTarget::Monitored => {
            // cd to the monitored store directory (where monitored.jsonl lives).
            // Mirror of -l which cds to the log directory.
            let store_file = cfg.monitored.path.clone();

            store_file
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| store_file.clone())
        }
        CdTarget::Log => {
            // -l: cd to log directory (identical to old `fsmon cd`)
            cfg.logging.path.unwrap_or_else(|| {
                let home = fsmon::common::config::guess_home();
                PathBuf::from(format!("{}/.local/state/fsmon", home))
            })
        }
    };

    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create directory: {}", dir.display()))?;
        fsmon::common::config::chown_to_original_user(&dir);
        eprintln!("Created directory: {}", dir.display());
    }

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());

    let label = match target {
        CdTarget::Config => "config",
        CdTarget::Monitored => "monitored path",
        CdTarget::Log => "log",
    };
    eprintln!(
        "Entering fsmon {} directory (type 'exit' to return)...",
        label
    );
    eprintln!("  {}", dir.display());
    eprintln!();

    let status = process::Command::new(&shell)
        .current_dir(&dir)
        .status()
        .with_context(|| format!("Failed to start shell: {}", shell))?;

    if !status.success() {
        let code = status.code().unwrap_or(-1);
        process::exit(code);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit() -> String {
        service_template(
            "/usr/local/bin/fsmon",
            "lenitain",
            Some(30),
            &[
                "/home/lenitain/.local/share/fsmon".to_string(),
                "/home/lenitain/.local/state/fsmon".to_string(),
                "/run/user/1000".to_string(),
            ],
        )
    }

    #[test]
    fn hardened_unit_has_capability_and_seccomp() {
        let u = unit();
        assert!(u.contains("User=lenitain"), "unit must run as the user");
        assert!(u.contains("AmbientCapabilities=CAP_SYS_ADMIN"));
        assert!(u.contains("CapabilityBoundingSet=CAP_SYS_ADMIN"));
        assert!(u.contains("NoNewPrivileges=yes"));
        assert!(
            u.contains("SystemCallFilter=@system-service fanotify_init fanotify_mark"),
            "fanotify syscalls must be added explicitly (not in @system-service)"
        );
        assert!(!u.contains("PrivateTmp"), "private /tmp must stay off");
    }

    #[test]
    fn hardened_unit_writes_only_expected_paths() {
        let u = unit();
        assert!(u.contains("ProtectSystem=strict"));
        assert!(u.contains("ProtectHome=read-only"));
        assert!(u.contains("ReadWritePaths=/home/lenitain/.local/share/fsmon"));
        assert!(
            u.contains("/run/user/1000"),
            "runtime socket dir must be writable"
        );
        assert!(u.contains("WatchdogSec=30"));

        // `StartLimitIntervalSec` must live in [Unit]: systemd has silently
        // ignored it in [Service] since v229, so a unit that puts it there
        // loses the restart-rate policy without reporting anything.
        //
        // Grouped by walking section headers rather than by splitting on the
        // literal "[Service]" — a comment inside [Unit] may legitimately
        // mention that section name, and splitting would truncate there.
        let mut section = String::new();
        let mut by_section: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for line in u.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed.to_string();
                continue;
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            by_section
                .entry(section.clone())
                .or_default()
                .push(trimmed.to_string());
        }

        let unit_lines = by_section.get("[Unit]").expect("unit has a [Unit] section");
        let service_lines = by_section
            .get("[Service]")
            .expect("unit has a [Service] section");
        assert!(
            unit_lines.iter().any(|l| l == "StartLimitIntervalSec=300"),
            "StartLimitIntervalSec must be in [Unit]"
        );
        assert!(
            !service_lines
                .iter()
                .any(|l| l.starts_with("StartLimitIntervalSec")),
            "StartLimitIntervalSec in [Service] is ignored by systemd"
        );
        assert!(service_lines.iter().any(|l| l == "StartLimitBurst=5"));
        // HOME is provided by systemd once User= is set.
        assert!(!u.contains("Environment=HOME="));
    }
}
