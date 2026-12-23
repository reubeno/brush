//! Errors printed to a pseudo-terminal (pty) are painted, unless color is turned off.

// Only compile this for platforms supported by expectrl's pty backend.
#![cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd"
))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::time::Duration;

use expectrl::{Expect, Session};

/// The escape sequence that starts red text.
const RED: &str = "\x1b[31m";

/// A script that fails with an error from the shell.
const FAILING_SCRIPT: &str = "cd /nonexistent-dir";

/// Runs `script` with `brush -c` in a terminal and in an empty directory, with
/// the given extra arguments and environment, and returns its output.
fn run_in_terminal(args: &[&str], env: &[(&str, &str)], script: &str) -> anyhow::Result<String> {
    let dir = tempfile::tempdir()?;
    let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("brush"));
    cmd.args(["--norc", "--noprofile", "--no-config"])
        .args(args)
        .args(["-c", script])
        .current_dir(dir.path());
    cmd.env_clear()
        .env("TERM", "xterm")
        .envs(env.iter().copied());

    let mut session = Session::spawn(cmd)?;
    session.set_expect_timeout(Some(Duration::from_secs(8)));
    let output = session.expect(expectrl::Eof)?;
    Ok(String::from_utf8_lossy(output.as_bytes()).into_owned())
}

#[test]
fn an_error_is_painted_on_a_terminal() -> anyhow::Result<()> {
    let output = run_in_terminal(&[], &[], FAILING_SCRIPT)?;
    assert!(output.contains(RED), "{output:?}");
    Ok(())
}

#[test]
fn no_color_leaves_an_error_on_a_terminal_unpainted() -> anyhow::Result<()> {
    let output = run_in_terminal(&[], &[("NO_COLOR", "1")], FAILING_SCRIPT)?;
    assert!(output.contains("cd"), "{output:?}");
    assert!(!output.contains('\x1b'), "{output:?}");
    Ok(())
}

#[test]
fn an_empty_no_color_leaves_an_error_on_a_terminal_painted() -> anyhow::Result<()> {
    let output = run_in_terminal(&[], &[("NO_COLOR", "")], FAILING_SCRIPT)?;
    assert!(output.contains(RED), "{output:?}");
    Ok(())
}

#[test]
fn an_error_is_unpainted_once_exec_sends_standard_error_to_a_file() -> anyhow::Result<()> {
    let script = format!("exec 2>err.txt; {FAILING_SCRIPT}; read -r line <err.txt; echo \"$line\"");
    let output = run_in_terminal(&[], &[], &script)?;
    assert!(output.contains("cd"), "{output:?}");
    assert!(!output.contains('\x1b'), "{output:?}");
    Ok(())
}

#[test]
fn disable_color_leaves_an_error_on_a_terminal_unpainted() -> anyhow::Result<()> {
    let output = run_in_terminal(&["--disable-color"], &[], FAILING_SCRIPT)?;
    assert!(output.contains("cd"), "{output:?}");
    assert!(!output.contains('\x1b'), "{output:?}");
    Ok(())
}

#[test]
fn fatal_expansion_errors_follow_group_and_function_redirections() -> anyhow::Result<()> {
    let script = r#"
        ( { : "${missing:?group diagnostic}"; } 2>group.err )
        f() { : "${missing:?function diagnostic}"; } 2>function.err
        ( f )
        read -r group <group.err
        read -r function <function.err
        printf 'group file: %s\nfunction file: %s\n' "$group" "$function"
    "#;
    let output = run_in_terminal(&["--disable-color"], &[], script)?;
    // Only the explicitly read file contents should reach the terminal.
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), 2, "{output:?}");
    assert!(lines[0].starts_with("group file: error:"), "{output:?}");
    assert!(lines[0].contains("group diagnostic"), "{output:?}");
    assert!(lines[1].starts_with("function file: error:"), "{output:?}");
    assert!(lines[1].contains("function diagnostic"), "{output:?}");
    Ok(())
}
