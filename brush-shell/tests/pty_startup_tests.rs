//! Shell startup tests run over a real pseudo-terminal (pty).
//!
//! These tests verify that the shell becomes responsive — prints a prompt and executes
//! a first command — within a bounded amount of time when attached to a controlling
//! terminal, across the invocation modes real terminal environments use: plain
//! invocation, explicit `-i`, explicit `-l`, presence/absence of rc and profile files,
//! and different process topologies (the shell as the direct pty-attached child vs. a
//! descendant of another pty-attached process).
//!
//! They complement `interactive_tests.rs`, which exercises interactive *behavior* (job
//! control, suspension, pipelines) using the simplified `basic` input backend and
//! argv0-based login detection. This file instead focuses on *startup*, uses the
//! default input backend (the one real terminal sessions get), and exercises the
//! explicit `--login` flag. Startup is where terminal-ownership setup happens
//! (process-group creation, `tcsetpgrp`, `SIGTTIN`/`SIGTTOU` handling), and bugs there
//! tend to appear only with a real controlling terminal — piped stdin bypasses the
//! whole path. (See issue #1318 for an example of such a regression.)

// Only compile this for platforms supported by expectrl's pty backend.
#![cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd"
))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use anyhow::Context;
use std::time::Duration;

use expectrl::{
    Expect, Session,
    process::unix::{PtyStream, UnixProcess},
    stream::log::LogStream,
};

/// Bound on how long we wait for the shell to become responsive. A healthy shell prompts
/// in well under a second; the generous margin only accommodates slow CI machines. Kept
/// well under any outer test-harness timeout so a startup hang fails here, with a
/// specific message, rather than stalling the harness.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(8);

const DEFAULT_PROMPT: &str = "brush> ";

/// The shell invoked with no flags, as by `exec brush` or a terminal emulator configured
/// with a bare command line; interactivity is inferred from stdin being a terminal.
#[test]
fn default_backend_plain_starts_promptly() -> anyhow::Result<()> {
    let session = spawn_shell(brush_command(&[]))?;
    expect_responsive_shell(session, /* expect_prompt */ true)
}

/// The shell invoked with an explicit `-i`, as scripts and embedders commonly do to force
/// interactive mode.
#[test]
fn default_backend_interactive_flag_starts_promptly() -> anyhow::Result<()> {
    let session = spawn_shell(brush_command(&["-i"]))?;
    expect_responsive_shell(session, /* expect_prompt */ true)
}

#[cfg(feature = "minimal")]
#[test]
fn noediting_reads_commands_without_starting_the_terminal_editor() -> anyhow::Result<()> {
    let mut session = spawn_shell(brush_command(&["--noediting", "-i"]))?;
    // Answering a cursor-position query would let the editor reach the prompt
    // and hide a regression in backend selection.
    let startup = session
        .expect(expectrl::Any([DEFAULT_PROMPT, "\x1b[6n"]))
        .context("waiting for the unedited prompt")?;
    assert_eq!(startup.get(0), Some(DEFAULT_PROMPT.as_bytes()));
    expect_responsive_shell(session, /* expect_prompt */ false)
}

/// The shell invoked with an explicit `-l`, as terminal emulators configured to start
/// login shells do. This is a distinct code path from argv0-based login detection, which
/// `login_shell_via_argv0_shows_prompt` in `interactive_tests.rs` covers.
#[test]
fn default_backend_login_flag_starts_promptly() -> anyhow::Result<()> {
    let session = spawn_shell(brush_command(&["-l"]))?;
    expect_responsive_shell(session, /* expect_prompt */ true)
}

/// A login shell for a user with no rc/profile files at all (fresh account, minimal
/// container image): startup must not depend on any dotfile existing. Since system-wide
/// profile files may still run and set their own PS1, this asserts on command output
/// rather than a specific prompt string.
#[test]
fn login_flag_with_empty_home_starts_promptly() -> anyhow::Result<()> {
    let empty_home = tempfile::tempdir()?;

    let shell_path = assert_cmd::cargo::cargo_bin!("brush");
    let mut cmd = std::process::Command::new(shell_path);
    cmd.args(["-l", "--disable-bracketed-paste", "--disable-color"]);
    cmd.env("HOME", empty_home.path());
    cmd.env("TERM", "linux");

    let session = spawn_shell(cmd)?;
    expect_responsive_shell(session, /* expect_prompt */ false)
}

/// The shell started by a wrapper process rather than directly by whatever owns the pty —
/// as happens under `script(1)`, `su`, terminal multiplexers, and nested-shell setups. The
/// shell is then not the pty's session leader and must take terminal ownership from
/// another process group; spawning it directly (as the other tests here and all of
/// `interactive_tests.rs` do) never exercises that transition, since the direct child *is*
/// the session leader and already owns the terminal.
#[test]
fn login_shell_as_grandchild_starts_promptly() -> anyhow::Result<()> {
    let shell_path = assert_cmd::cargo::cargo_bin!("brush");

    let mut cmd = std::process::Command::new("sh");
    // The trailing `exit $?` keeps `sh` from optimizing the command into an exec, so brush
    // really runs as a grandchild of the pty session leader. PS1 is set inline since some
    // `sh` implementations drop it from the environment of non-interactive shells.
    cmd.args([
        "-c",
        "PS1='brush> ' \"$BRUSH_BIN\" -l --norc --noprofile --no-config \
         --disable-bracketed-paste --disable-color; exit $?",
    ]);
    cmd.env("BRUSH_BIN", shell_path);
    cmd.env("HISTFILE", "");
    cmd.env("TERM", "linux");

    let session = spawn_shell(cmd)?;
    expect_responsive_shell(session, /* expect_prompt */ true)
}

/// Closes the actual master, as a terminal emulator would, after a command is
/// recorded. Sending only an EOF would miss terminal-restoration errors on hangup.
#[test]
fn saves_history_when_the_terminal_closes() -> anyhow::Result<()> {
    use std::os::unix::process::ExitStatusExt as _;

    for flags in [
        &[] as &[&str],
        #[cfg(feature = "basic")]
        &["--input-backend=basic"],
        #[cfg(feature = "minimal")]
        &["--noediting"],
    ] {
        use std::io::Write as _;

        let home = tempfile::tempdir()?;
        let history = home.path().join("history");
        let mut cmd = brush_command(flags);
        cmd.env("HOME", home.path()).env("HISTFILE", &history);
        let (mut master, mut child) = spawn_with_closable_master(&mut cmd)?;
        let outcome = (|| -> anyhow::Result<()> {
            let mut pending = Vec::new();
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            let command = r#"trap 'test -s "$HISTFILE" && echo saved > "$HOME/exit-saw-history"; history -s from-exit-trap' EXIT; echo recorded_$((6*7))"#;
            writeln!(master, "{command}")?;
            expect_from_master(&mut master, &mut pending, "recorded_42")?;
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            // Nothing holds the master open after this drop.
            drop(master);

            let deadline = std::time::Instant::now() + STARTUP_TIMEOUT;
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                anyhow::ensure!(
                    std::time::Instant::now() < deadline,
                    "shell with {flags:?} hung after terminal close"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(
                status.signal(),
                Some(nix::libc::SIGHUP),
                "{flags:?}: {status}"
            );
            let saved = std::fs::read_to_string(history)
                .with_context(|| format!("history file after closing terminal with {flags:?}"))?;
            assert!(
                saved.lines().any(|line| line == command),
                "{flags:?}: {saved}"
            );
            assert!(
                !saved.lines().any(|line| line == "from-exit-trap"),
                "{flags:?}: {saved}"
            );
            assert!(home.path().join("exit-saw-history").exists(), "{flags:?}");
            Ok(())
        })();
        // Also clean up a failed probe, including a shell that never recovered its terminal.
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        outcome?;
    }

    Ok(())
}

#[test]
fn open_and_closed_pty_respect_hup_dispositions() -> anyhow::Result<()> {
    use std::io::Write as _;

    fn run(mut command: std::process::Command, action: &str) -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        command
            .env("HOME", home.path())
            .env("HISTFILE", home.path().join("history"));
        command
            .env("PS1", DEFAULT_PROMPT)
            .env("INPUTRC", "/dev/null")
            .env_remove("PROMPT_COMMAND")
            .env_remove("BASH_ENV");
        let (mut master, mut child) = spawn_with_closable_master(&mut command)?;
        let outcome = (|| -> anyhow::Result<()> {
            let mut pending = Vec::new();
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            let setup = format!("trap '{action}' HUP; printf 'recorded_%s\\n' 42; false");
            writeln!(master, "{setup}")?;
            expect_from_master(&mut master, &mut pending, "recorded_42")?;
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            // Deliver a signal while the terminal is still open. Both a caught
            // and an ignored HUP leave this session able to run another command.
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(child.id())?),
                nix::sys::signal::Signal::SIGHUP,
            )?;
            writeln!(master, "printf 'alive_%s\\n' 42")?;
            expect_from_master(&mut master, &mut pending, "alive_42")?;
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            if !action.is_empty() {
                assert!(home.path().join("hup-ran").exists());
            }
            writeln!(master, "printf 'last_%s\\n' 42; false")?;
            expect_from_master(&mut master, &mut pending, "last_42")?;
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            drop(master);
            assert_eq!(wait_for_child_exit(&mut child)?.code(), Some(1));
            assert!(std::fs::read_to_string(home.path().join("history"))?.contains(&setup));
            Ok(())
        })();
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        outcome
    }

    for action in ["", r#"echo ran > "$HOME/hup-ran""#] {
        let bash = std::env::var_os("BASH_PATH").unwrap_or_else(|| "bash".into());
        let mut bash = std::process::Command::new(bash);
        bash.args(["--noprofile", "--norc", "--noediting", "-i"]);
        run(bash, action)?;
        run(brush_command(&["--noediting"]), action)?;
    }

    Ok(())
}

#[test]
fn closing_the_pty_signals_the_foreground_job_and_saves_history() -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::process::ExitStatusExt as _;

    fn run(mut cmd: std::process::Command) -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let histfile = home.path().join("history");
        cmd.env("HOME", home.path()).env("HISTFILE", &histfile);
        cmd.env("PS1", DEFAULT_PROMPT)
            .env("INPUTRC", "/dev/null")
            .env_remove("PROMPT_COMMAND")
            .env_remove("BASH_ENV");
        let (mut master, mut child) = spawn_with_closable_master(&mut cmd)?;
        let outcome = (|| -> anyhow::Result<()> {
            let mut pending = Vec::new();
            expect_from_master(&mut master, &mut pending, DEFAULT_PROMPT)?;
            let command = r#"sh -c 'trap "echo got > \"$HOME/job-hup\"; exit" HUP; printf "worker_%s\n" ready; while [ ! -e "$HOME/release" ]; do sleep .02; done'"#;
            writeln!(master, "{command}")?;
            expect_from_master(&mut master, &mut pending, "worker_ready")?;
            let deadline = std::time::Instant::now() + STARTUP_TIMEOUT;
            let shell = i32::try_from(child.id())?;
            while nix::unistd::tcgetpgrp(&master)?.as_raw() == shell {
                anyhow::ensure!(std::time::Instant::now() < deadline, "no foreground job");
                std::thread::sleep(Duration::from_millis(10));
            }
            drop(master);
            assert_eq!(
                wait_for_child_exit(&mut child)?.signal(),
                Some(nix::libc::SIGHUP)
            );
            while !home.path().join("job-hup").exists() {
                anyhow::ensure!(
                    std::time::Instant::now() < deadline,
                    "foreground job did not receive HUP"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(std::fs::read_to_string(histfile)?.contains(command));
            Ok(())
        })();
        std::fs::write(home.path().join("release"), "")?;
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
        outcome
    }

    let bash = std::env::var_os("BASH_PATH").unwrap_or_else(|| "bash".into());
    let mut bash = std::process::Command::new(bash);
    bash.args(["--noprofile", "--norc", "--noediting", "-i"]);
    run(bash)?;
    run(brush_command(&["--noediting"]))
}

fn wait_for_child_exit(
    child: &mut std::process::Child,
) -> anyhow::Result<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + STARTUP_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "shell hung after terminal close"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[allow(
    clippy::multiple_unsafe_ops_per_block,
    reason = "the fork hook and its controlling-terminal ioctl are one setup step"
)]
fn spawn_with_closable_master(
    command: &mut std::process::Command,
) -> anyhow::Result<(std::fs::File, std::process::Child)> {
    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use std::os::unix::process::CommandExt as _;

    let pty = nix::pty::openpty(None, None)?;
    fcntl(&pty.master, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    fcntl(&pty.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    let slave = std::fs::File::from(pty.slave);
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);

    // SAFETY: the fork hook only uses async-signal-safe calls to attach the slave
    // as the shell's controlling terminal in a new session.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid()?;
            #[cfg(not(target_os = "macos"))]
            let request = nix::libc::TIOCSCTTY;
            #[cfg(target_os = "macos")]
            let request = nix::libc::TIOCSCTTY.into();
            if nix::libc::ioctl(0, request, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    Ok((pty.master.into(), command.spawn()?))
}

fn expect_from_master(
    master: &mut std::fs::File,
    pending: &mut Vec<u8>,
    needle: &str,
) -> anyhow::Result<()> {
    use std::io::{Read as _, Write as _};

    let deadline = std::time::Instant::now() + STARTUP_TIMEOUT;
    let query = b"\x1b[6n";
    loop {
        if let Some(index) = pending
            .windows(query.len())
            .position(|bytes| bytes == query)
        {
            pending.drain(index..index + query.len());
            master.write_all(b"\x1b[1;1R")?;
        }
        if let Some(index) = pending
            .windows(needle.len())
            .position(|bytes| bytes == needle.as_bytes())
        {
            pending.drain(..index + needle.len());
            return Ok(());
        }
        let mut chunk = [0; 4096];
        match master.read(&mut chunk) {
            Ok(0) => anyhow::bail!("terminal closed while waiting for {needle:?}"),
            Ok(size) => pending.extend_from_slice(&chunk[..size]),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => return Err(err.into()),
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "waiting for {needle:?}, terminal output: {:?}",
            String::from_utf8_lossy(pending)
        );
    }
}

//
// Helpers
//

type PtySession = Session<UnixProcess, LogStream<PtyStream, std::io::Stdout>>;

/// Builds a hermetic brush invocation that, unlike the sessions in `interactive_tests.rs`,
/// leaves the input backend at its default (reedline/crossterm) — the backend real
/// terminal sessions use.
fn brush_command(extra_args: &[&str]) -> std::process::Command {
    let shell_path = assert_cmd::cargo::cargo_bin!("brush");

    let mut cmd = std::process::Command::new(shell_path);
    cmd.args([
        "--norc",
        "--noprofile",
        "--no-config",
        "--disable-bracketed-paste",
        "--disable-color",
    ]);
    cmd.args(extra_args);
    cmd.env("PS1", DEFAULT_PROMPT);
    cmd.env("HISTFILE", "");
    cmd.env("TERM", "linux");

    cmd
}

fn spawn_shell(cmd: std::process::Command) -> anyhow::Result<PtySession> {
    let session = Session::spawn(cmd)?;
    let mut session = expectrl::session::log(session, std::io::stdout())?;

    // Enforce a bounded expect timeout so a startup hang fails fast with a clear error
    // instead of relying on the outer test-harness timeout.
    session.set_expect_timeout(Some(STARTUP_TIMEOUT));

    Ok(session)
}

/// Asserts the shell comes up and responds to input within `STARTUP_TIMEOUT`.
fn expect_responsive_shell(mut session: PtySession, expect_prompt: bool) -> anyhow::Result<()> {
    if expect_prompt {
        expect_answering_queries(&mut session, DEFAULT_PROMPT)
            .context("No prompt appeared within the startup timeout")?;
    }

    session.send_line("echo marker $((6*7))")?;
    expect_answering_queries(&mut session, "marker 42")
        .context("Shell did not respond to input within the startup timeout")?;

    session.send_line("exit")?;
    session
        .expect(expectrl::Eof)
        .context("Shell did not exit cleanly")?;

    Ok(())
}

/// Waits for `needle`, answering any cursor-position (DSR) queries the shell's terminal
/// backend emits along the way, as a real terminal emulator would. Without a response the
/// default input backend fails on its own query timeout, which would mask whatever this
/// test is actually trying to observe.
fn expect_answering_queries(session: &mut PtySession, needle: &str) -> anyhow::Result<()> {
    const CURSOR_POSITION_QUERY: &str = "\x1b[6n";

    loop {
        let captures = session.expect(expectrl::Any::boxed(vec![
            Box::new(needle.to_owned()),
            Box::new(CURSOR_POSITION_QUERY.to_owned()),
        ]))?;

        if captures.get(0) == Some(CURSOR_POSITION_QUERY.as_bytes()) {
            // Report the cursor as being at row 1, column 1.
            session.send("\x1b[1;1R")?;
        } else {
            return Ok(());
        }
    }
}
