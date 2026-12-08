//! Help printed to a pseudo-terminal (pty) is wrapped to the terminal's width.

// Only compile this for platforms supported by rexpect's pty backend.
#![cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd"
))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::os::fd::AsRawFd as _;

use rexpect::session::{PtySession, spawn_command};

/// Runs `script` with `brush -c` in a terminal `cols` wide and returns its
/// output. `$BRUSH` names the shell.
fn run_in_terminal(cols: u16, script: &str) -> anyhow::Result<String> {
    let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("brush"));
    cmd.args(["--norc", "--noprofile", "--no-config", "-c", script]);
    // No COLUMNS, NO_COLOR or COLORTERM from the caller: only the terminal decides.
    cmd.env_clear().env("TERM", "xterm");
    cmd.env("BRUSH", assert_cmd::cargo::cargo_bin!("brush"));

    let mut session = spawn_command(cmd, Some(8_000))?;
    // The script reads a line first, so it runs only once the size is set.
    set_window_size(&session, cols, 24)?;
    session.send_line("")?;
    Ok(session.exp_eof()?)
}

/// Sets the size of the terminal on the other end of the session's pty.
fn set_window_size(session: &PtySession, cols: u16, rows: u16) -> anyhow::Result<()> {
    let fd = session.process().get_file_handle()?;
    let size = nix::libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `fd` is a valid pty master, and `TIOCSWINSZ` reads a `winsize`.
    let result = unsafe { nix::libc::ioctl(fd.as_raw_fd(), nix::libc::TIOCSWINSZ, &size) };
    anyhow::ensure!(
        result == 0,
        "failed to set terminal size: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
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
