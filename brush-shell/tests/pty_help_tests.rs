//! Help printed to a pseudo-terminal (pty) is wrapped to the terminal's width.

// Only compile this for platforms supported by rexpect's pty backend.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::process::Stdio;

use brush_test_harness::util::decode_pty_output;
use rexpect::session::{Options, StreamSession};

/// Runs `script` with `brush -c` in a terminal `cols` wide and returns its
/// output. `$BRUSH` names the shell.
fn run_in_terminal(cols: u16, script: &str) -> anyhow::Result<String> {
    let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("brush"));
    cmd.args(["--norc", "--noprofile", "--no-config", "-c", script]);
    // No COLUMNS, NO_COLOR or COLORTERM from the caller: only the terminal decides.
    cmd.env_clear().env("TERM", "xterm");
    cmd.env("BRUSH", assert_cmd::cargo::cargo_bin!("brush"));

    // Make the pty with the size already set: on macOS the size can't be set
    // through the master afterwards.
    let size = nix::pty::Winsize {
        ws_row: 24,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = nix::pty::openpty(&size, None)?;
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
        // The script reads a line first, so it runs only once the size is set.
        session.send_line("")?;
        let output = session.exp_eof()?;
        Ok(decode_pty_output(&output))
    })();

    match result {
        Ok(output) => {
            // `brushctl --help` exits with a usage status, as the help is what the tests inspect.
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

/// The width of the widest line, without escape sequences.
fn widest_line(output: &str) -> usize {
    strip_ansi_escapes::strip_str(output)
        .lines()
        .map(|line| line.trim_end().chars().count())
        .max()
        .unwrap_or(0)
}

#[test]
fn builtin_help_wraps_to_the_terminal() -> anyhow::Result<()> {
    let output = run_in_terminal(40, "read; brushctl --help")?;
    assert!(
        strip_ansi_escapes::strip_str(&output).contains("Usage: brushctl"),
        "{output}"
    );
    assert!(widest_line(&output) <= 40, "{output}");
    Ok(())
}

#[test]
fn shell_help_has_brush_colors_and_wraps_to_the_terminal() -> anyhow::Result<()> {
    // Wide enough for the usage lines, which are never wrapped.
    let output = run_in_terminal(60, r#"read; "$BRUSH" --help"#)?;
    assert!(output.contains("\x1b[1;4;33mOptions:\x1b[0m"), "{output:?}");
    assert!(output.contains("\x1b[1;35m--version\x1b[0m"), "{output:?}");
    assert!(widest_line(&output) <= 60, "{output}");
    Ok(())
}
