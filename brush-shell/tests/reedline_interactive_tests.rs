//! Interactive behavior tests for the reedline input backend, run over a
//! real pseudo-terminal.
//!
//! `pty_startup_tests.rs` covers *startup* on the default backend and
//! `interactive_tests.rs` covers job control on the `basic` backend; this file
//! is for behavior specific to reedline's line editing (key bindings, its
//! interaction with the terminal).
//!
//! Unlike the basic backend, reedline queries the terminal for the cursor
//! position (DSR, `ESC [ 6 n`) before it paints a prompt. A pty with nothing
//! on the other end never answers, so these tests play the role of the
//! terminal emulator and answer each query themselves (or, for the timeout
//! test, deliberately withhold an answer).

// Only compile this for platforms supported by expectrl's pty backend.
#![cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::time::Duration;

use anyhow::Context;
use expectrl::{
    Expect, Session,
    process::unix::{PtyStream, UnixProcess},
    stream::log::LogStream,
};

const PROMPT: &str = "brush> ";
const DSR_QUERY: &str = "\x1b[6n";
const DSR_REPLY: &str = "\x1b[1;1R";

/// OSC 633 markers bracketing a command: emitted before it runs, and after.
const COMMAND_STARTED: &str = "\x1b]633;C";
const COMMAND_FINISHED: &str = "\x1b]633;D";

/// A key bound with `bind -x` must run its command and leave the shell
/// alive. Regression test for reedline >= 0.48 delivering such keys as
/// `Signal::HostCommand`, which previously fell through to a fatal
/// "unexpected error occurred reading input".
#[test]
fn bound_key_runs_command_and_shell_survives() -> anyhow::Result<()> {
    let mut session = start_reedline_session()?;
    expect_next_prompt(&mut session, 0)?;

    // The bound command's output is split so the echoed keystrokes of the
    // `bind` line itself can't satisfy the expectation below.
    session.send_line(r#"bind -x '"\C-t": echo BOUND_""FIRED'"#)?;
    expect_next_prompt(&mut session, 0)?;

    // Ctrl+T.
    session.send("\x14")?;
    session
        .expect("BOUND_FIRED")
        .context("bound command did not run")?;
    expect_next_prompt(&mut session, 0).context("no prompt after bound command")?;

    // The shell must still be interactive afterwards.
    session.send_line("echo STILL_$((40+2))")?;
    session
        .expect("STILL_42")
        .context("shell did not survive the bound command")?;

    Ok(())
}

/// A sourced binding searches by the text before the cursor, keeps the
/// search prefix across repeated keys, and leaves a match at the forward boundary.
#[test]
fn sourced_history_prefix_search_bindings_work_in_both_directions() -> anyhow::Result<()> {
    // A host action can trigger more than one cursor query as Reedline
    // resumes its painter. Answer each query instead of waiting for its timeout.
    let expect_output = |session: &mut ShellSession, output: &str| -> anyhow::Result<()> {
        loop {
            let matched = session
                .expect(expectrl::Any([output, DSR_QUERY]))
                .with_context(|| format!("waiting for {output:?}"))?;
            if matched.get(0) == Some(DSR_QUERY.as_bytes()) {
                session.send(DSR_REPLY)?;
            } else {
                return Ok(());
            }
        }
    };

    let scratch = tempfile::tempdir()?;
    let bindings = scratch.path().join("keys.sh");
    std::fs::write(
        &bindings,
        r#"
bind '"\C-g":history-search-backward' || return
bind '"\C-o":history-search-forward' || return
bind -x '"\C-t":printf "history-state:[%s]:%s\n" "$READLINE_LINE" "$READLINE_POINT"' || return
history -c
history -s 'echo key-a'
history -s 'echo aux'
history -s 'echo key-b'
history -s $'echo multi-first\n: multi-second'
bind -x '"\C-r":printf "history-length:%s:%s\n" "${#READLINE_LINE}" "$READLINE_POINT"'
rewrite_line() {
    READLINE_LINE=$'echo replacement\n: second'
    READLINE_POINT=4
}
bind -x '"\C-y":rewrite_line'
"#,
    )?;
    let mut session = start_reedline_session_with(|cmd| {
        cmd.env("HISTFILE", "");
        cmd.env("BINDINGS", &bindings);
    })?;
    expect_output(&mut session, PROMPT)?;
    session.send_line(r#". "$BINDINGS"; printf 'source-status:%s\n' "$?""#)?;
    expect_output(&mut session, "source-status:0")?;
    expect_output(&mut session, PROMPT)?;

    session.send("echo keZZ\x1b[D\x1b[D")?;
    for (key, line, point) in [
        ("\x0f", "echo keZZ", 7),
        ("\x07", "echo key-b", 7),
        ("\x07", "echo key-a", 7),
        ("\x0f", "echo key-b", 7),
        ("\x0f", "echo key-b", 7),
    ] {
        session.send(key)?;
        expect_output(&mut session, PROMPT)?;
        session.send("\x14")?;
        expect_output(&mut session, &format!("history-state:[{line}]:{point}"))?;
        expect_output(&mut session, PROMPT)?;
    }

    session.send("\x03")?;
    expect_output(&mut session, PROMPT)?;
    // Inspect a multiline recall twice. The read-only binding has to return
    // the entire buffer to the editor without adding or dropping a line.
    session.send("echo multi\x07")?;
    expect_output(&mut session, PROMPT)?;
    for _ in 0..2 {
        session.send("\x12")?;
        expect_output(&mut session, "history-length:31:10")?;
        expect_output(&mut session, PROMPT)?;
    }
    session.send("\x19")?;
    expect_output(&mut session, PROMPT)?;
    session.send("\x12")?;
    expect_output(&mut session, "history-length:25:4")?;
    expect_output(&mut session, PROMPT)?;
    session.send("\x03")?;
    expect_output(&mut session, PROMPT)?;
    session.send_line(
        "history -c; history -s 'echo key-a'; history -s 'echo key-apple'; echo seeded_$((6*7))",
    )?;
    expect_output(&mut session, "seeded_42")?;
    expect_output(&mut session, PROMPT)?;

    // Text identical to an old command is still a draft until a history key recalls it.
    session.send("echo key-a\x0f")?;
    expect_output(&mut session, PROMPT)?;
    session.send("\x14")?;
    expect_output(&mut session, "history-state:[echo key-a]:10")?;
    expect_output(&mut session, PROMPT)?;
    session.send("\x03")?;
    expect_output(&mut session, PROMPT)?;

    session.send("\x1b[A\x1b[A\x0f")?;
    expect_output(&mut session, PROMPT)?;
    session.send("\x14")?;
    expect_output(&mut session, "history-state:[echo key-apple]:10")?;
    expect_output(&mut session, PROMPT)?;
    session.send("\x03")?;
    expect_output(&mut session, PROMPT)?;
    session.send_line("exit")?;
    session.expect(expectrl::Eof)?;
    Ok(())
}

/// Like readline, completion sees the whole line, not just the text before the cursor:
/// e.g. `COMP_WORDS` includes words after it.
#[test]
fn completion_sees_text_after_cursor() -> anyhow::Result<()> {
    let mut session = start_reedline_session()?;
    expect_next_prompt(&mut session, 0)?;

    session.send_line(
        r#"_f() { echo "WORDS""=<${COMP_WORDS[*]}> CWORD=$COMP_CWORD" >&2; }; complete -F _f mycmd"#,
    )?;
    expect_next_prompt(&mut session, 0)?;

    // Type the line, move the cursor back before `b`, and press Tab.
    session.send("mycmd a b")?;
    session.send("\x1b[D\t")?;
    session
        .expect("WORDS=<mycmd a b> CWORD=2")
        .context("completion did not see the whole line")?;

    Ok(())
}

/// `preexec` fires for lines the user typed, not for a command a key binding ran. The
/// hooks exist to observe what the user is about to run; bash-preexec has the same split,
/// because a `bind -x` command runs from readline rather than from the command line.
#[test]
fn bound_key_command_does_not_fire_preexec() -> anyhow::Result<()> {
    let mut session = start_reedline_session_with(|cmd| {
        cmd.arg("--enable-zsh-hooks");
    })?;
    expect_next_prompt(&mut session, 0)?;

    // The hook counts its dispatches as well as reporting its argument, so a stray dispatch
    // for the bound command can't hide between the markers below. Markers are split so the
    // echoed keystrokes of the setup lines can't satisfy the expectations.
    session.send_line(r#"preexec() { n=$((n+1)); echo "PRE_""EXEC[$1]"; }"#)?;
    expect_next_prompt(&mut session, 0)?;

    // Dispatch 1, for this line.
    session.send_line(r#"bind -x '"\C-t": echo BOUND_""FIRED'"#)?;
    expect_next_prompt(&mut session, 0)?;

    // Ctrl+T. The bound command runs, but nothing was typed, so no dispatch.
    session.send("\x14")?;
    session
        .expect("BOUND_FIRED")
        .context("bound command did not run")?;
    expect_next_prompt(&mut session, 0).context("no prompt after bound command")?;

    // Dispatch 2, for this line -- `$n` expands after the hook has already run, so a third
    // dispatch anywhere would show up here.
    session.send_line("echo COUNT_$n")?;
    session
        .expect("PRE_EXEC[echo COUNT_$n]")
        .context("preexec did not fire for a typed line")?;
    session
        .expect("COUNT_2")
        .context("preexec fired for something other than the two typed lines")?;

    Ok(())
}

/// A command a key binding runs is bracketed by the same OSC 633 marker pair as a typed one.
/// Terminals track commands by that pair, so emitting only the closing marker -- as this path
/// used to -- leaves one counting a command that never started.
#[test]
fn osc_command_markers_stay_paired_for_a_bound_command() -> anyhow::Result<()> {
    let mut session = start_reedline_session_with(|cmd| {
        cmd.arg("--enable-terminal-integration");
        // OSC 633 is emitted only for terminals known to understand it.
        cmd.env("TERM_PROGRAM", "vscode");
    })?;
    expect_next_prompt(&mut session, 0)?;

    session.send_line(r#"bind -x '"\C-t": echo BOUND_""FIRED'"#)?;
    expect_next_prompt(&mut session, 0)?;

    // Ctrl+T. The bound command runs without the user typing a line, but it is still a
    // command, so it gets both markers around it.
    session.send("\x14")?;
    session
        .expect(COMMAND_STARTED)
        .context("no command-started marker for the bound command")?;
    session
        .expect("BOUND_FIRED")
        .context("bound command did not run")?;
    session
        .expect(COMMAND_FINISHED)
        .context("no command-finished marker for the bound command")?;

    Ok(())
}

/// A single unanswered cursor-position query (a transient terminal hiccup,
/// e.g. right after a full-screen program hands the terminal back) must not
/// terminate the shell; reedline asks again and uses the next answer.
#[test]
fn transient_cursor_query_timeout_is_tolerated() -> anyhow::Result<()> {
    let mut session = start_reedline_session()?;
    expect_next_prompt(&mut session, 0)?;

    // Withhold the answer to the query preceding the next prompt; crossterm
    // gives up on it after ~2s and the shell must carry on rather than exit.
    session.send_line("echo BEFORE_$((7*6))")?;
    session.expect("BEFORE_42")?;
    expect_next_prompt(&mut session, 1)
        .context("shell did not survive one unanswered cursor query")?;

    session.send_line("echo AFTER_$((6*7))")?;
    session
        .expect("AFTER_42")
        .context("shell not interactive after the unanswered query")?;

    Ok(())
}

/// A terminal that never answers cursor-position queries still gets a
/// prompt and a working shell; reedline (>= 0.52) falls back to anchoring
/// the prompt at the bottom of the screen instead of failing the read.
#[test]
fn unanswered_cursor_queries_still_yield_a_prompt() -> anyhow::Result<()> {
    let mut session = start_reedline_session()?;
    expect_next_prompt(&mut session, 0)?;

    session.send_line("echo BEFORE_$((7*6))")?;
    session.expect("BEFORE_42")?;

    // Never answer from here on.
    session
        .expect(PROMPT)
        .context("no prompt without cursor-query answers")?;
    session.send_line("echo AFTER_$((6*7))")?;
    session
        .expect("AFTER_42")
        .context("shell not interactive without cursor-query answers")?;

    Ok(())
}

//
// Helpers
//

type ShellSession = Session<UnixProcess, LogStream<PtyStream, std::io::Stdout>>;

/// Waits for the cursor-position query that precedes a prompt paint, answers
/// it, and then waits for the prompt. The first `withhold` queries are left
/// unanswered instead, so the shell has to re-issue them.
fn expect_next_prompt(session: &mut ShellSession, mut withhold: usize) -> anyhow::Result<()> {
    loop {
        session
            .expect(DSR_QUERY)
            .context("no cursor-position query before prompt")?;
        if withhold > 0 {
            withhold -= 1;
            continue;
        }
        session.send(DSR_REPLY)?;
        session
            .expect(PROMPT)
            .context("no prompt after answered query")?;
        return Ok(());
    }
}

fn start_reedline_session() -> anyhow::Result<ShellSession> {
    start_reedline_session_with(|_| {})
}

fn start_reedline_session_with(
    configure: impl FnOnce(&mut std::process::Command),
) -> anyhow::Result<ShellSession> {
    let shell_path = assert_cmd::cargo::cargo_bin!("brush");

    let mut cmd = std::process::Command::new(shell_path);
    cmd.args([
        "--norc",
        "--noprofile",
        "--no-config",
        "--disable-bracketed-paste",
        "--disable-color",
        "--input-backend=reedline",
    ]);
    cmd.env("PS1", PROMPT);
    cmd.env("TERM", "xterm-256color");
    configure(&mut cmd);

    let session = expectrl::session::Session::spawn(cmd)?;

    // N.B. Replace with `session` directly to disable logging of the session.
    let mut session = expectrl::session::log(session, std::io::stdout())?;

    // The timeout tests deliberately let ~2s crossterm timeouts elapse,
    // several in a row when the terminal never answers.
    session.set_expect_timeout(Some(Duration::from_secs(15)));

    Ok(session)
}
