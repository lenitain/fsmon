use clap::Parser;
use std::path::PathBuf;

/// Arguments for the `fsmon add` command.
#[derive(Parser, Clone)]
pub struct AddArgs {
    /// Process name to track (positional). Use '_global' for global monitoring.
    #[arg(value_name = "CMD")]
    pub cmd: Option<String>,

    /// Path to monitor
    #[arg(long, value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Watch subdirectories recursively
    #[arg(short, long)]
    pub recursive: bool,

    /// Event types to monitor (repeatable; use "all" for all 14 types). Controls kernel mask.
    #[arg(short, long, value_name = "TYPE")]
    pub types: Vec<String>,

    /// Size filter with operator (required: >=, >, <=, <, =). e.g. >1MB, >=500KB, <100MB, =0
    #[arg(short, long, value_name = "SIZE")]
    pub size: Option<String>,

    /// Maximum recursion depth (0 = only root dir, default = unlimited).
    #[arg(long, value_name = "N")]
    pub max_depth: Option<u32>,
}
