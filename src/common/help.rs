use crate::{green, yellow};

/// Help topic for fsmon commands.
pub enum HelpTopic {
    Root,
    Daemon,
    Init,
    Cd,
    Add,
    Remove,
    Monitored,
    Health,
}

impl std::fmt::Debug for HelpTopic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelpTopic::Root => write!(f, "Root"),
            HelpTopic::Daemon => write!(f, "Daemon"),
            HelpTopic::Init => write!(f, "Init"),
            HelpTopic::Cd => write!(f, "Cd"),
            HelpTopic::Add => write!(f, "Add"),
            HelpTopic::Remove => write!(f, "Remove"),
            HelpTopic::Monitored => write!(f, "Monitored"),
            HelpTopic::Health => write!(f, "Health"),
        }
    }
}

/// Get short description for a help topic.
pub const fn about(topic: HelpTopic) -> &'static str {
    match topic {
        HelpTopic::Root => "Lightweight high-performance file change tracking tool",
        HelpTopic::Daemon => "Run the fsmon daemon (needs CAP_SYS_ADMIN for pid attribution)",
        HelpTopic::Init => "Create the config file (directories created on first use)",
        HelpTopic::Cd => "Open a subshell in the monitored path or log directory",
        HelpTopic::Add => "Add a path to the monitoring list",
        HelpTopic::Remove => "Remove one or more paths from the monitoring list",
        HelpTopic::Monitored => "List all monitored paths with their configuration",
        HelpTopic::Health => "Query daemon health status",
    }
}

/// Get detailed description for a help topic.
pub const fn long_about(topic: HelpTopic) -> &'static str {
    match topic {
        HelpTopic::Root => {
            concat!(
                "Lightweight high-performance file change tracking tool.\n\n",
                yellow!("Privileges:"),
                " fsmon needs CAP_SYS_ADMIN for exactly one thing: creating a\n",
                "privileged fanotify group. Without it the kernel blanks the pid of\n",
                "events caused by other processes, so attribution silently becomes pid=0.\n",
                "The recommended setup grants that single capability to the daemon only:\n",
                "  ",
                green!("sudo fsmon init --service"),
                "\n\nConfig:  ~/.config/fsmon/fsmon.toml (created by 'fsmon init')",
                "\nMonitor: ~/.local/share/fsmon/monitored.jsonl",
                "\nEvents:  ~/.local/state/fsmon/events.jsonl",
                "\nSocket:  /run/user/<UID>/fsmon/daemon.sock\n\n",
                yellow!("Setup (no sudo needed):"),
                "\n  ",
                green!("fsmon init"),
                "                        Create config file\n  ",
                green!("sudo fsmon init --service"),
                "         Install hardened systemd service\n  ",
                green!("fsmon cd -l"),
                "                       Open subshell in log directory\n  ",
                green!("fsmon cd -m"),
                "                       Open subshell in monitored store directory\n  ",
                green!("fsmon cd -c"),
                "                       Open subshell in config directory\n\n",
                yellow!("Daemon (needs CAP_SYS_ADMIN):"),
                "\n  ",
                green!("sudo fsmon init --service"),
                "        Install + start via systemd (recommended)\n  ",
                green!("sudo fsmon daemon &"),
                "               Start daemon manually in background\n  ",
                green!("journalctl -u fsmon -f"),
                "           View daemon logs\n  ",
                green!("kill %1"),
                "                           Stop daemon (or Ctrl+C)\n\n",
                yellow!("Management (no sudo needed):"),
                "\n  ",
                green!("fsmon add <cmd> --path /home -r"),
                "   Track cmd on /home (recursive)\n  ",
                green!("fsmon add _global --path /home"),
                "   Monitor /home (all processes)\n  ",
                green!("fsmon remove <cmd>"),
                "                Remove cmd group\n  ",
                green!("fsmon monitored"),
                "                   List monitored paths\n\n",
                yellow!("Consume (JSONL, pipe to jq):"),
                "\n  ",
                green!("tail -F ~/.local/state/fsmon/events.jsonl | jq '.'"),
                "   Follow events\n  ",
                green!("jq 'select(.event_type == \"MODIFY\")' events.jsonl"),
                "   Filter event types\n  ",
                green!("jq 'select(.time_unix_us >= (now * 1000000 - 3600000000))' events.jsonl"),
                "   Last hour"
            )
        }
        HelpTopic::Daemon => {
            "Run the fsmon daemon (needs CAP_SYS_ADMIN for pid attribution)\n\n\
            Monitors all configured paths via fanotify and writes one JSONL stream.\n\
            Use 'fsmon add'/'fsmon remove' to manage paths dynamically without restarting.\n\n\
            fsmon needs CAP_SYS_ADMIN to create a *privileged* fanotify group. Without\n\
            it the kernel blanks the pid of events caused by other processes\n\
            (fanotify_user.c: metadata.pid = 0), so process attribution degrades to\n\
            pid=0. The recommended setup installs a hardened systemd unit that grants\n\
            exactly this one capability, keeps it only in a tiny forked factory\n\
            subprocess, and runs the daemon itself with CapEff=0.\n\n\
            Examples:\n\
              sudo fsmon init --service              Install hardened systemd service\n\
              sudo systemctl start fsmon             Start via systemd\n\
              sudo fsmon daemon --debug              Run manually with debug output\n\
              FSMON_ALLOW_UNPRIVILEGED=1 fsmon daemon\n\
                                                     Accept degraded mode (pid=0)\n\n\
            Config: ~/.config/fsmon/fsmon.toml\n\
            Events: ~/.local/state/fsmon/events.jsonl"
        }
        HelpTopic::Init => {
            "Create the config file (directories created on first use)\n\n\
            Directories are created on first use:\n\
              - Monitored dir: by 'fsmon add' on first run\n\
              - Log dir: by 'fsmon daemon' or 'fsmon cd -l' on first run\n\n\
            With --service, also installs a hardened systemd unit that runs the\n\
            daemon as your user with only CAP_SYS_ADMIN (AmbientCapabilities),\n\
            SystemCallFilter=@system-service plus the two fanotify syscalls, and\n\
            write access limited to the store/event-stream/runtime directories:\n\
              sudo fsmon init --service"
        }
        HelpTopic::Cd => {
            "Open a subshell in the monitored path or log directory\n\n\
            Spawns a new shell (using $SHELL, fallback /bin/sh) in the target directory.\n\
            Type 'exit' to return to the original directory.\n\n\
            Options:\n\
              -m, --monitored    cd to the monitored store directory\n\
              -l, --logging      cd to the log directory\n\
              -c, --config       cd to the config directory (~/.config/fsmon/)\n\n\
            Examples:\n\
              fsmon cd -l                       Open subshell in log directory\n\
              fsmon cd -m                       Open subshell in monitored store directory\n\
              fsmon cd -c                       Open subshell in config directory"
        }
        HelpTopic::Add => {
            "Add a path to the monitoring list\n\n\
            The entry is added immediately if the daemon is running, and persisted\n\
            in the monitored paths database for automatic monitoring on daemon restart.\n\n\
            No sudo needed — store is updated immediately.\n\n\
            <CMD> enables process tree filtering: fork/exec children are auto-included.\n\
            Use '_global' to monitor every process on a path; ancestry is recorded\n\
            for both named groups and _global."
        }
        HelpTopic::Remove => {
            "Remove one or more paths from the monitoring list\n\n\
            Without --path, removes the entire cmd group.\n\
            With --path, removes only the specified paths. Multiple paths are atomic:\n\
            all must exist, or nothing is removed."
        }
        HelpTopic::Monitored => {
            "List all monitored paths with their configuration\n\n\
            Displays each path with its recursive flag, event type filters,\n\
            size threshold, path/cmd exclusion patterns."
        }
        HelpTopic::Health => {
            "Query daemon health status\n\n\
            Queries the running daemon's health status via the Unix socket.\n\n\
            Returns daemon uptime, memory usage, and monitored path count.\n\
            Requires the daemon to be running."
        }
    }
}
