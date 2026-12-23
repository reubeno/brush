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
fn command_scoped_redirection_leaves_errors_in_files_and_pipes_unpainted() -> anyhow::Result<()> {
    for script in [
        format!("{FAILING_SCRIPT} 2>err.txt; read -r line <err.txt; printf '%s\\n' \"$line\""),
        format!("{FAILING_SCRIPT} 2>&1 | {{ read -r line; printf '%s\\n' \"$line\"; }}"),
        format!("out=$({FAILING_SCRIPT} 2>&1); printf '%s\\n' \"$out\""),
        "missing_brush_command 2>err.txt; read -r line <err.txt; printf '%s\\n' \"$line\"".into(),
    ] {
        let output = run_in_terminal(&[], &[], &script)?;
        assert!(output.contains("error:"), "{output:?}");
        assert!(!output.contains('\x1b'), "{output:?}");
    }
    Ok(())
}

#[test]
fn command_can_redirect_errors_back_to_the_terminal() -> anyhow::Result<()> {
    let script = format!("exec 3>&2 2>err.txt; {FAILING_SCRIPT} 2>&3; {FAILING_SCRIPT}");
    let output = run_in_terminal(&[], &[], &script)?;
    assert_eq!(output.matches(RED).count(), 1, "{output:?}");
    Ok(())
}

#[test]
fn color_policy_observes_shell_variable_changes() -> anyhow::Result<()> {
    let script = format!(
        "NO_COLOR=0; {FAILING_SCRIPT}; unset NO_COLOR; {FAILING_SCRIPT}; TERM=dumb; {FAILING_SCRIPT}"
    );
    let output = run_in_terminal(&[], &[], &script)?;
    let lines: Vec<_> = output
        .lines()
        .filter(|line| line.contains("error:"))
        .collect();
    assert_eq!(lines.len(), 3, "{output:?}");
    assert!(!lines[0].contains('\x1b'), "{output:?}");
    assert!(lines[1].contains(RED), "{output:?}");
    assert!(!lines[2].contains('\x1b'), "{output:?}");
    Ok(())
}

#[test]
fn command_environment_controls_error_color_without_leaking() -> anyhow::Result<()> {
    let script = format!(
        "NO_COLOR=1 {FAILING_SCRIPT}; {FAILING_SCRIPT}; TERM=dumb missing_brush_command; \
         NO_COLOR=1; NO_COLOR= {FAILING_SCRIPT}; {FAILING_SCRIPT}"
    );
    let output = run_in_terminal(&[], &[], &script)?;
    let colors: Vec<_> = output
        .lines()
        .filter(|line| line.contains("error:"))
        .map(|line| line.contains(RED))
        .collect();
    assert_eq!(colors, [false, true, false, true, false], "{output:?}");
    Ok(())
}

#[test]
fn subshell_errors_use_child_color_settings() -> anyhow::Result<()> {
    let output = run_in_terminal(
        &[],
        &[],
        r#"(NO_COLOR=1; : "${missing:?required variable}"); cd /nonexistent-dir"#,
    )?;
    let colors: Vec<_> = output
        .lines()
        .filter(|line| line.contains("error:"))
        .map(|line| line.contains(RED))
        .collect();
    assert_eq!(colors, [false, true], "{output:?}");
    Ok(())
}

#[test]
fn errors_respect_scoped_settings_in_pipelines_and_functions() -> anyhow::Result<()> {
    let script = format!(
        "NO_COLOR=1 missing_brush_command | :; missing_brush_command | :; \
         NO_COLOR=1 {FAILING_SCRIPT} | :; {FAILING_SCRIPT} | :; \
         fail() {{ {FAILING_SCRIPT}; }}; NO_COLOR=1 fail; fail"
    );
    let output = run_in_terminal(&[], &[], &script)?;
    let colors: Vec<_> = output
        .lines()
        .filter(|line| line.contains("error:"))
        .map(|line| line.contains(RED))
        .collect();
    assert_eq!(
        colors,
        [false, true, false, true, false, true],
        "{output:?}"
    );
    Ok(())
}

#[test]
fn subshell_errors_follow_persistent_redirection_in_the_child() -> anyhow::Result<()> {
    let script = r#"(exec 2>err.txt; : "${missing:?required variable}"); read -r line <err.txt; printf '%s\n' "$line"; cd /nonexistent-dir"#;
    let output = run_in_terminal(&[], &[], script)?;
    let colors: Vec<_> = output
        .lines()
        .filter(|line| line.contains("error:"))
        .map(|line| line.contains(RED))
        .collect();
    assert_eq!(colors, [false, true], "{output:?}");
    Ok(())
}
