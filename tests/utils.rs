//! Utility function tests (parse_size, parse_size_filter).

use fsmon::common::{SizeOp, parse_size, parse_size_filter};

// ---- parse_size ----

#[test]
fn parse_size_units() {
    assert_eq!(parse_size("1KB").unwrap(), 1024);
    assert_eq!(parse_size("1MB").unwrap(), 1024 * 1024);
    assert_eq!(parse_size("1GB").unwrap(), 1024 * 1024 * 1024);
    assert_eq!(parse_size("1TB").unwrap(), 1024 * 1024 * 1024 * 1024);

    // Bytes (no suffix)
    assert_eq!(parse_size("0").unwrap(), 0);
    assert_eq!(parse_size("1024").unwrap(), 1024);
    assert_eq!(parse_size("1048576").unwrap(), 1048576);
}

#[test]
fn parse_size_case_insensitive() {
    assert_eq!(parse_size("1kb").unwrap(), 1024);
    assert_eq!(parse_size("1Kb").unwrap(), 1024);
    assert_eq!(parse_size("1Mb").unwrap(), 1024 * 1024);
    assert_eq!(parse_size("1gb").unwrap(), 1024 * 1024 * 1024);
}

#[test]
fn parse_size_fractional() {
    assert_eq!(parse_size("1.5KB").unwrap(), 1536);
    assert_eq!(parse_size("0.5MB").unwrap(), 524288);
}

#[test]
fn parse_size_invalid_returns_err() {
    assert!(parse_size("abc").is_err());
    assert!(parse_size("").is_err());
}

// ---- parse_size_filter ----

#[test]
fn size_filter_gt() {
    let f = parse_size_filter(">1MB").unwrap();
    assert_eq!(f.op(), SizeOp::Gt);
    assert_eq!(f.bytes(), 1024 * 1024);
}

#[test]
fn size_filter_ge() {
    let f = parse_size_filter(">=1GB").unwrap();
    assert_eq!(f.op(), SizeOp::Ge);
    assert_eq!(f.bytes(), 1024 * 1024 * 1024);
}

#[test]
fn size_filter_lt() {
    let f = parse_size_filter("<500KB").unwrap();
    assert_eq!(f.op(), SizeOp::Lt);
    assert_eq!(f.bytes(), 500 * 1024);
}

#[test]
fn size_filter_le() {
    let f = parse_size_filter("<=100MB").unwrap();
    assert_eq!(f.op(), SizeOp::Le);
    assert_eq!(f.bytes(), 100 * 1024 * 1024);
}

#[test]
fn size_filter_eq() {
    let f = parse_size_filter("=0").unwrap();
    assert_eq!(f.op(), SizeOp::Eq);
    assert_eq!(f.bytes(), 0);
}

#[test]
fn size_filter_case_insensitive_units() {
    let f = parse_size_filter(">1mb").unwrap();
    assert_eq!(f.bytes(), 1024 * 1024);
}

#[test]
fn size_filter_invalid_returns_err() {
    assert!(parse_size_filter("garbage").is_err());
    assert!(parse_size_filter("1MB").is_err()); // no operator
}
