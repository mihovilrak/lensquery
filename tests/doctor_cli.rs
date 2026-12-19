//! `lq doctor --install` must never run a package manager without consent.

use std::process::{Command, Output, Stdio};

fn lq(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lq"))
        .args(args)
        // A path that cannot load, so the install path is taken on any machine.
        .env("LENSQUERY_TESSERACT_LIB", "/nonexistent/libtesseract.so.5")
        .stdin(Stdio::null())
        .output()
        .expect("run lq")
}

#[test]
fn install_without_a_terminal_or_yes_refuses_and_runs_nothing() {
    let out = lq(&["doctor", "--install"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("pass --yes") || stderr.contains("no supported package manager"),
        "{stderr}"
    );
    assert!(!stderr.contains("running:"), "{stderr}");
}

#[test]
fn install_and_json_are_mutually_exclusive() {
    let out = lq(&["doctor", "--install", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}

#[test]
fn yes_requires_install() {
    let out = lq(&["doctor", "--yes"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn doctor_hints_mention_install_when_the_library_is_missing() {
    let out = lq(&["doctor"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success());
    assert!(stdout.contains("lq doctor --install"), "{stdout}");
}
