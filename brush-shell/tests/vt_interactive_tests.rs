//! Syntax highlighting options on the VT backend, over a real pseudo-terminal.
//!
//! Like the other pty tests, these run from a cargo target directory rather than
//! as prebuilt compatibility-test artifacts.

#![cfg(test)]
#![cfg(vt_backend)]
#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(clippy::panic_in_result_fn)]

use anyhow::Context;
use brush_test_harness::util::{decode_pty_output, encode_pty_needle};
use rexpect::session::spawn_command;

#[test]
fn vt_highlighting_respects_cli_and_config() -> anyhow::Result<()> {
    for (config_enabled, flags, expected) in [
        (Some(false), vec![], false),
        (None, vec!["--enable-highlighting"], true),
        (Some(true), vec![], true),
        (Some(true), vec!["--disable-color"], false),
        (
            None,
            vec!["--enable-highlighting", "--disable-color"],
            false,
        ),
    ] {
        let config_dir = tempfile::tempdir()?;
        let config_path = config_dir.path().join("config.toml");
        std::fs::write(
            &config_path,
            config_enabled.map_or_else(
                || "[ui]\n".to_owned(),
                |enabled| format!("[ui]\nsyntax-highlighting = {enabled}\n"),
            ),
        )?;
        let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin!("brush"));
        cmd.args(["--norc", "--noprofile", "--input-backend=vt", "--config"])
            .arg(&config_path)
            .args(&flags)
            .env("PS1", "brush> ")
            .env("TERM", "xterm-256color");
        let mut session = spawn_command(cmd, Some(8_000))?;
        session
            .exp_string(&encode_pty_needle("brush> "))
            .context("VT prompt missing")?;
        // Discard the typed line and end input: the captured bytes contain the
        // redraws but no command output that could supply its own color sequences.
        // (The pty does not echo input, so an interrupt's caret notation is not in
        // the stream; Ctrl-U and Ctrl-D are handled by the editor itself.)
        session.send("echo 'color' $HOME")?;
        session.flush()?;
        session.send("\x15")?;
        session.flush()?;
        session.send("\x04")?;
        session.flush()?;
        let output = decode_pty_output(&session.exp_eof()?);
        assert_eq!(
            output.contains("\x1b[33m"),
            expected,
            "config={config_enabled:?}, flags={flags:?}: {output:?}"
        );
    }
    Ok(())
}
