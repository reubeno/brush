//! Errors printed to a pseudo-terminal (pty) are painted, unless color is turned off.

// Only compile this for platforms supported by rexpect's pty backend.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::process::Stdio;

use brush_test_harness::util::decode_pty_output;
use rexpect::session::{Options, StreamSession};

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

    let pty = nix::pty::openpty(None, None)?;
    let master = std::fs::File::from(pty.master);
    let slave = std::fs::File::from(pty.slave);
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));

    let mut child = cmd.spawn()?;
    // Close the parent's copy of the slave, or the master never sees EOF.
    drop(cmd);

    let result = (|| -> anyhow::Result<String> {
        let mut session = StreamSession::new(
            master.try_clone()?,
            master,
            Options::new().timeout_ms(Some(8_000)),
        );
        let output = session.exp_eof()?;
        Ok(decode_pty_output(&output))
    })();

    match result {
        Ok(output) => {
            let _status = child.wait()?;
            Ok(output)
        }
        Err(err) => {
            // Don't leave the child running (or a zombie) if the session fails.
            let _ = child.kill();
            let _ = child.wait();
            Err(err)
        }
    }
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
