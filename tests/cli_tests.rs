//! CLI argument parsing tests.
//!
//! These tests verify clap argument parsing for all CLI subcommands.
//! Moved from src/bin/fsmon/main.rs to reduce binary file size.

use clap::Parser;
use fsmon::common::AddArgs;
use std::path::PathBuf;

// ---- AddArgs CLI parsing ----

#[test]
fn test_add_positional_cmd() {
    let args = AddArgs::try_parse_from(["add", "openclaw", "--path", "/home"]).unwrap();
    assert_eq!(args.cmd, Some("openclaw".to_string()));
    assert_eq!(args.path, Some(PathBuf::from("/home")));
}

#[test]
fn test_add_positional_cmd_only() {
    let args = AddArgs::try_parse_from(["add", "nginx"]).unwrap();
    assert_eq!(args.cmd, Some("nginx".to_string()));
    assert!(args.path.is_none());
}

#[test]
fn test_add_path_only() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp"]).unwrap();
    assert_eq!(args.path, Some(PathBuf::from("/tmp")));
    assert!(args.cmd.is_none());
    assert!(args.types.is_empty());
    assert!(!args.recursive);
    assert!(args.size.is_none());
}

#[test]
fn test_add_types_long() {
    let args = AddArgs::try_parse_from([
        "add", "--path", "/tmp", "--types", "MODIFY", "--types", "CREATE",
    ])
    .unwrap();
    assert_eq!(args.types, vec!["MODIFY", "CREATE"]);
}

#[test]
fn test_add_types_short() {
    let args =
        AddArgs::try_parse_from(["add", "--path", "/tmp", "-t", "MODIFY", "-t", "CREATE"]).unwrap();
    assert_eq!(args.types, vec!["MODIFY", "CREATE"]);
}

#[test]
fn test_add_types_all_long() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "--types", "all"]).unwrap();
    assert_eq!(args.types, vec!["all"]);
}

#[test]
fn test_add_types_mixed() {
    let args =
        AddArgs::try_parse_from(["add", "--path", "/tmp", "-t", "MODIFY", "--types", "CREATE"])
            .unwrap();
    assert_eq!(args.types, vec!["MODIFY", "CREATE"]);
}

#[test]
fn test_add_recursive_short() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "-r"]).unwrap();
    assert!(args.recursive);
    assert!(args.cmd.is_none());
}

#[test]
fn test_add_size_short() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "-s", "1GB"]).unwrap();
    assert_eq!(args.size, Some("1GB".into()));
}

#[test]
fn test_add_size_long() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "--size", "100MB"]).unwrap();
    assert_eq!(args.size, Some("100MB".into()));
}

#[test]
fn test_add_size_with_operator() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "-s", ">=1MB"]).unwrap();
    assert_eq!(args.size, Some(">=1MB".into()));

    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "--size", "<500KB"]).unwrap();
    assert_eq!(args.size, Some("<500KB".into()));

    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "-s", "=0"]).unwrap();
    assert_eq!(args.size, Some("=0".into()));
}

#[test]
fn test_add_size_decimal_and_negative() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "-s", "1.5KB"]).unwrap();
    assert_eq!(args.size, Some("1.5KB".into()));

    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "--size", ">-1KB"]).unwrap();
    assert_eq!(args.size, Some(">-1KB".into()));
}

#[test]
fn test_add_size_case_insensitive_unit() {
    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "-s", "1mb"]).unwrap();
    assert_eq!(args.size, Some("1mb".into()));

    let args = AddArgs::try_parse_from(["add", "--path", "/tmp", "--size", "100Kb"]).unwrap();
    assert_eq!(args.size, Some("100Kb".into()));
}

#[test]
fn test_add_all_flags() {
    let args = AddArgs::try_parse_from([
        "add", "nginx", "--path", "/tmp", "-r", "-t", "MODIFY", "--types", "CREATE", "-s", "1KB",
    ])
    .unwrap();
    assert_eq!(args.cmd, Some("nginx".to_string()));
    assert_eq!(args.path, Some(PathBuf::from("/tmp")));
    assert!(args.recursive);
    assert_eq!(args.types, vec!["MODIFY", "CREATE"]);
    assert_eq!(args.size, Some("1KB".into()));
}

#[test]
fn test_add_positional_cmd_with_recursive() {
    let args = AddArgs::try_parse_from(["add", "openclaw", "--path", "/home", "-r"]).unwrap();
    assert_eq!(args.cmd, Some("openclaw".to_string()));
    assert_eq!(args.path, Some(PathBuf::from("/home")));
    assert!(args.recursive);
}
