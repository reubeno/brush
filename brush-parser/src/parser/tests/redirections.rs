//! Tests for redirection parsing.

use super::{ParseResult, ParserConfig, parse_with_config, test_with_snapshot};
use crate::assert_snapshot_redacted;
use crate::ast;
use crate::parser::ParserImpl;
use anyhow::{Result, anyhow, bail, ensure};

/// Parses `input` and returns the redirects attached to its only simple command.
fn simple_command_redirects(input: &str) -> Result<Vec<ast::IoRedirect>> {
    let peg = ParserConfig {
        name: "peg",
        parser_impl: ParserImpl::Peg,
    };
    let program = parse_with_config(input, &peg)?;
    let [complete_command] = program.complete_commands.as_slice() else {
        return Err(anyhow!("expected one complete command in {input:?}"));
    };
    let [ast::CompoundListItem(and_or, _)] = complete_command.0.as_slice() else {
        return Err(anyhow!("expected one list item in {input:?}"));
    };
    let [ast::Command::Simple(command)] = and_or.first.seq.as_slice() else {
        return Err(anyhow!("expected one simple command in {input:?}"));
    };

    let prefix = command.prefix.iter().flat_map(|p| p.0.iter());
    let suffix = command.suffix.iter().flat_map(|s| s.0.iter());
    Ok(prefix
        .chain(suffix)
        .filter_map(|item| match item {
            ast::CommandPrefixOrSuffixItem::IoRedirect(r) => Some(r.clone()),
            _ => None,
        })
        .collect())
}

// File redirections

#[test]
fn parse_redirect_output() -> Result<()> {
    let input = "echo hello > file.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_input() -> Result<()> {
    let input = "cat < input.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_append() -> Result<()> {
    let input = "echo hello >> file.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_clobber() -> Result<()> {
    let input = "echo hello >| file.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_read_write() -> Result<()> {
    let input = "cat <> file.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// FD operations

#[test]
fn parse_redirect_stderr_to_stdout() -> Result<()> {
    let input = "command 2>&1";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_stdout_to_stderr() -> Result<()> {
    let input = "command 1>&2";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_fd_close() -> Result<()> {
    let input = "command 2>&-";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_stdin_dup() -> Result<()> {
    let input = "command <&3";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Combined redirections

#[test]
fn parse_redirect_output_and_error() -> Result<()> {
    let input = "command &> file.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_output_and_error_append() -> Result<()> {
    let input = "command &>> file.txt";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_redirect_multiple() -> Result<()> {
    let input = "command < input.txt > output.txt 2>&1";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Process substitution

#[test]
fn parse_process_substitution_read() -> Result<()> {
    let input = "diff <(sort file1) <(sort file2)";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_process_substitution_write() -> Result<()> {
    let input = "tee >(grep error > errors.txt)";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Here string

#[test]
fn parse_here_string() -> Result<()> {
    let input = "cat <<< 'hello world'";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_here_string_with_variable() -> Result<()> {
    let input = "cat <<< $variable";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Out-of-range I/O numbers

#[test]
fn parse_io_number_out_of_range_does_not_panic() -> Result<()> {
    // Regression: the `io_number` rule unwrapped the integer parse, so a run of
    // digits too large for an `IoFd` panicked the parser rather than declining
    // the rule. The digits are reinterpreted as an ordinary word instead.
    let input = "echo 99999999999999999999>&1";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_io_number_in_range_still_recognized() -> Result<()> {
    let input = "echo 2>&1";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Combined stdout/stderr redirects to process substitutions

#[test]
fn parse_output_and_error_to_process_substitution() -> Result<()> {
    for (input, expected_append) in [("cmd &> >(cat)", false), ("cmd &>> >(cat)", true)] {
        let redirects = simple_command_redirects(input)?;
        let [
            ast::IoRedirect::OutputAndErrorProcessSubstitution(
                ast::ProcessSubstitutionKind::Write,
                _,
                append,
            ),
        ] = redirects.as_slice()
        else {
            bail!("unexpected redirects for {input:?}: {redirects:?}");
        };
        ensure!(
            *append == expected_append,
            "wrong append flag for {input:?}"
        );
    }
    Ok(())
}

#[test]
fn parse_output_and_error_to_read_process_substitution() -> Result<()> {
    let input = "cmd &> <(cat)";
    let redirects = simple_command_redirects(input)?;
    ensure!(
        matches!(
            redirects.as_slice(),
            [ast::IoRedirect::OutputAndErrorProcessSubstitution(
                ast::ProcessSubstitutionKind::Read,
                _,
                false,
            )]
        ),
        "unexpected redirects for {input:?}: {redirects:?}"
    );
    Ok(())
}

#[test]
fn parse_output_and_error_to_filename_is_unchanged() -> Result<()> {
    for (input, expected_append) in [("cmd &> out.txt", false), ("cmd &>> out.txt", true)] {
        let redirects = simple_command_redirects(input)?;
        let [ast::IoRedirect::OutputAndError(target, append)] = redirects.as_slice() else {
            bail!("unexpected redirects for {input:?}: {redirects:?}");
        };
        ensure!(
            target.to_string() == "out.txt",
            "wrong target for {input:?}"
        );
        ensure!(
            *append == expected_append,
            "wrong append flag for {input:?}"
        );
    }
    Ok(())
}

#[test]
fn parse_duplicate_output_to_process_substitution() -> Result<()> {
    for (input, expected_fd) in [
        ("cmd >& >(cat)", None),
        ("cmd 1>& >(cat)", Some(1)),
        ("cmd 2>& >(cat)", Some(2)),
    ] {
        let redirects = simple_command_redirects(input)?;
        let [
            ast::IoRedirect::File(
                fd,
                ast::IoFileRedirectKind::DuplicateOutput,
                ast::IoFileRedirectTarget::ProcessSubstitution(
                    ast::ProcessSubstitutionKind::Write,
                    _,
                ),
            ),
        ] = redirects.as_slice()
        else {
            bail!("unexpected redirects for {input:?}: {redirects:?}");
        };
        ensure!(*fd == expected_fd, "wrong fd for {input:?}");
    }
    Ok(())
}

#[test]
fn parse_duplicate_output_to_fd_is_unchanged() -> Result<()> {
    let input = "cmd >&2";
    let redirects = simple_command_redirects(input)?;
    let [
        ast::IoRedirect::File(
            None,
            ast::IoFileRedirectKind::DuplicateOutput,
            ast::IoFileRedirectTarget::Duplicate(word),
        ),
    ] = redirects.as_slice()
    else {
        bail!("unexpected redirects for {input:?}: {redirects:?}");
    };
    ensure!(
        word.to_string() == "2",
        "wrong duplicate source for {input:?}"
    );
    Ok(())
}

#[test]
fn display_output_and_error_process_substitution_round_trips() -> Result<()> {
    for input in ["cmd &> >(cat)", "cmd &>> >(cat)"] {
        let redirects = simple_command_redirects(input)?;
        let [redirect] = redirects.as_slice() else {
            bail!("expected one redirect for {input:?}");
        };
        let rendered = format!("cmd {redirect}");
        let reparsed = simple_command_redirects(&rendered)?;
        ensure!(
            matches!(
                (redirect, reparsed.as_slice()),
                (
                    ast::IoRedirect::OutputAndErrorProcessSubstitution(_, _, a),
                    [ast::IoRedirect::OutputAndErrorProcessSubstitution(_, _, b)],
                ) if a == b
            ),
            "{rendered:?} did not round-trip"
        );
    }
    Ok(())
}
