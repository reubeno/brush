//! Tests for compound command parsing.

use super::{ParseResult, test_with_snapshot};
use crate::{assert_snapshot_redacted, ast};
use anyhow::Result;

// Arithmetic commands

#[test]
fn parse_arithmetic_simple() -> Result<()> {
    let input = "(( 1 + 2 ))";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_arithmetic_increment() -> Result<()> {
    let input = "(( x++ ))";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_arithmetic_complex() -> Result<()> {
    let input = "(( x = 5 + 3 * 2 ))";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_arithmetic_open_with_line_continuations() -> Result<()> {
    // Line continuations are removed, so the parentheses still touch.
    let input = "(\\\n(\\\n10+3))";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

/// Returns the text of each arithmetic expression in the program's commands: that of an arithmetic
/// command, and the three of an arithmetic for clause.
fn arithmetic_texts(program: &ast::Program) -> Vec<String> {
    let commands = program.complete_commands.iter().flat_map(|list| &list.0);
    commands
        .flat_map(|item| match item.0.first.seq.first() {
            Some(ast::Command::Compound(ast::CompoundCommand::Arithmetic(command), _)) => {
                vec![command.expr.value.clone()]
            }
            Some(ast::Command::Compound(ast::CompoundCommand::ArithmeticForClause(clause), _)) => {
                [&clause.initializer, &clause.condition, &clause.updater]
                    .into_iter()
                    .flatten()
                    .map(|expr| expr.value.clone())
                    .collect()
            }
            _ => vec![],
        })
        .collect()
}

#[test]
fn parse_arithmetic_text_as_written() {
    let peg = &super::parser_configs()[0];
    for (input, expected) in [
        ("((x+1))", &["x+1"][..]),
        ("(())", &[""]),
        ("((  ))", &["  "]),
        ("(( ( x )  ))", &[" ( x )  "]),
        // Newlines stay, along with the blanks next to them; line continuations don't.
        ("((\n  x +\n\t1\n))", &["\n  x +\n\t1\n"]),
        ("(( \\\n x\\\n+ \\\n1))", &["  x+ 1"]),
        // A `#` doesn't start a comment (although one that hides the `))` still does).
        ("(( 1 #é  2\n))", &[" 1 #é  2\n"]),
        // The text is taken from the right place after chars of several bytes, and after
        // here-documents, whose bodies aren't read in order.
        ("echo é #é\n((  é  ))", &["  é  "]),
        (
            "cat <<A $(cat <<B); ((  1  ))\nb\nB\na\nA\n((  2  ))",
            &["  1  ", "  2  "],
        ),
        // Only spaces and tabs are dropped from the start of the parts of a for loop's header.
        (
            "for (( \ti = 0 ; \n i<2\t;  )); do :; done",
            &["i = 0 ", "\n i<2\t", ""],
        ),
        ("for ((a;;  b )); do :; done", &["a", "", "b "]),
    ] {
        let program = super::parse_with_config(input, peg).unwrap();
        assert_eq!(arithmetic_texts(&program), expected, "for {input:?}");
    }

    // Nor does it take a whole program.
    let options = crate::ParserOptions::default();
    let mut parser = crate::Parser::new(&b"() { ((\t1 )); }"[..], &options);
    let body = parser.parse_function_parens_and_body().unwrap();
    assert!(body.to_string().contains("((\t1 ))"), "{body}");
}

#[test]
fn parse_arithmetic_text_from_tokens_alone() {
    // The blanks themselves aren't known without the source, only where there are some.
    for (input, expected) in [
        ("((\tx  +1  ))", " x +1 "),
        ("((a<b))", "a<b"),
        ("((a<\\\nb #c\n))", "a<b \n"),
    ] {
        let tokens = crate::tokenize_str(input).unwrap();
        let program = crate::parse_tokens(&tokens, &crate::ParserOptions::default()).unwrap();
        assert_eq!(arithmetic_texts(&program), [expected], "for {input:?}");
    }
}

// Arithmetic for clause

#[test]
fn parse_arithmetic_for() -> Result<()> {
    let input = "for (( i = 0; i < 10; i++ )); do echo $i; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_arithmetic_for_empty_parts() -> Result<()> {
    let input = "for (( ; ; )); do echo loop; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_arithmetic_for_adjacent_semicolons() -> Result<()> {
    let input = "for ((;;)); do echo loop; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_arithmetic_for_empty_condition() -> Result<()> {
    let input = "for ((i = 0;;i++)); do echo $i; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Brace group

#[test]
fn parse_brace_group() -> Result<()> {
    let input = "{ echo hello; }";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_brace_group_multiline() -> Result<()> {
    let input = r"{
    echo hello
    echo world
}";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Subshell

#[test]
fn parse_subshell() -> Result<()> {
    let input = "( echo hello )";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_subshell_multiple_commands() -> Result<()> {
    let input = "( echo hello; echo world )";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_nested_subshell() -> Result<()> {
    let input = "( ( echo nested ) )";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_nested_subshell_split_open() -> Result<()> {
    let input = "( (sleep 6))";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_nested_subshell_split_close() -> Result<()> {
    let input = "((sleep 6) )";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// For clause

#[test]
fn parse_for_in() -> Result<()> {
    let input = "for x in a b c; do echo $x; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_for_in_multiline() -> Result<()> {
    let input = r"for x in a b c
do
    echo $x
done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_for_no_in() -> Result<()> {
    let input = "for x; do echo $x; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_for_with_empty_list() {
    // Without an `in`, the loop is over the positional parameters; with one, it's over the words
    // after it, even if there are none.
    let peg = &super::parser_configs()[0];
    for (head, expected_listing) in [
        ("for x in; ", "for x in ;"),
        ("for x in\n", "for x in ;"),
        ("for x\nin; ", "for x in ;"),
        ("for x; ", "for x in \"$@\";"),
        ("for x\n", "for x in \"$@\";"),
    ] {
        for body in ["do echo $x; done", "{ echo $x; }"] {
            let input = std::format!("{head}{body}");
            let listing = super::parse_with_config(&input, peg).unwrap().to_string();
            assert_eq!(
                listing.lines().next(),
                Some(expected_listing),
                "for {input:?}"
            );
        }
    }
}

#[test]
fn parse_for_with_body_in_braces() {
    // The body in braces parses to the same as one between `do` and `done`.
    let peg = &super::parser_configs()[0];
    let listing = |input: &str| {
        super::parse_with_config(input, peg)
            .map(|program| program.to_string())
            .unwrap()
    };
    for head in [
        "for x in a b; ",
        "for x in a b\n",
        "for x in; ",
        "for x;\n\n",
        "for x\n",
        "for ((;;)) ",
        "for ((;;)); ",
        "for ((;;))\n",
    ] {
        assert_eq!(
            listing(&std::format!("{head}{{ echo $x; }}")),
            listing(&std::format!("{head}do echo $x; done")),
            "for {head:?}"
        );
    }
}

#[test]
fn parse_for_with_misplaced_body_in_braces() {
    let peg = &super::parser_configs()[0];
    for input in [
        // As in bash, a `{` needs a separator before it (a `do` doesn't, without an `in`).
        "for x { echo $x; }",
        "for x in a b { echo $x; }",
        // Only braces will do.
        "for x in a b; ( echo $x )",
        "for x in a b; echo $x",
    ] {
        assert!(super::parse_with_config(input, peg).is_err(), "for {input}");
    }

    // Not in sh mode.
    let options = crate::parser::ParserOptions {
        sh_mode: true,
        ..Default::default()
    };
    let mut parser = crate::parser::Parser::new(&b"for x in a b; { echo $x; }"[..], &options);
    assert!(parser.parse_program().is_err());
}

// Case clause

#[test]
fn parse_case_simple() -> Result<()> {
    let input = "case x in a) echo a;; esac";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_case_multiple_patterns() -> Result<()> {
    let input = r"case x in
    a|b) echo ab;;
    c) echo c;;
    *) echo default;;
esac";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_case_fallthrough() -> Result<()> {
    let input = "case x in a) echo a;& b) echo b;; esac";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_case_continue() -> Result<()> {
    let input = "case x in a) echo a;;& b) echo b;; esac";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_case_items_without_terminator() {
    // An item right before `esac` may go without `;;`, with or without commands.
    let peg = &super::parser_configs()[0];
    let listing = |input: &str| {
        super::parse_with_config(input, peg)
            .map(|program| program.to_string())
            .unwrap()
    };
    for (input, with_terminators) in [
        ("case x in a) b; esac", "case x in a) b;; esac"),
        ("case x in a) b\nesac", "case x in a) b;; esac"),
        ("case x in a) esac", "case x in a) ;; esac"),
        ("case x in (a)\n\nesac", "case x in (a) ;; esac"),
        ("case x in a) b;; c) esac", "case x in a) b;; c) ;; esac"),
        (
            "case x in a) b;& c|d) e & esac",
            "case x in a) b;& c|d) e & ;; esac",
        ),
    ] {
        assert_eq!(listing(input), listing(with_terminators), "for {input:?}");
    }
    for input in [
        "case x in a) b; c) d;; esac",
        "case x in a) (b) c) d;; esac",
        "case x in a) b",
        "case x in a) b esac",
    ] {
        assert!(
            super::parse_with_config(input, peg).is_err(),
            "for {input:?}"
        );
    }
}

#[test]
fn parse_case_item_locations() {
    use crate::ast::{Command, CompoundCommand};

    // An item runs from its `(` or first pattern to its terminator or, without one, to the end of
    // its commands or to its `)`.
    for (item, expected) in [
        ("a) b;;", "a) b;;"),
        ("(a) b;;", "(a) b;;"),
        ("a) ;;", "a) ;;"),
        ("(a|b) ;&", "(a|b) ;&"),
        ("a) b\n", "a) b"),
        ("(a) b\n", "(a) b"),
        ("a)", "a)"),
        ("(a)\n\n", "(a)"),
    ] {
        let input = std::format!("case x in {item} esac");
        let program = super::parse_with_config(&input, &super::parser_configs()[0]).unwrap();
        let Command::Compound(CompoundCommand::CaseClause(case), _) =
            &program.complete_commands[0].0[0].0.first.seq[0]
        else {
            unreachable!("not a case command");
        };
        let loc = case.cases[0].loc.as_ref().unwrap();
        assert_eq!(
            input.get(loc.start.byte_offset..loc.end.byte_offset),
            Some(expected),
            "for {input:?}"
        );
    }
}

#[test]
fn parse_nested_case_without_terminators_quickly() {
    // If the last item were parsed once with and once without a terminator, each of these would take
    // time exponential in the nesting depth.
    let peg = &super::parser_configs()[0];
    let nested = |depth, close: &str| {
        std::format!("{}:{}", "case a in a) ".repeat(depth), close.repeat(depth))
    };
    assert!(super::parse_with_config(&nested(30, "; esac"), peg).is_ok());
    assert!(super::parse_with_config(&nested(30, " ;; esac )"), peg).is_err());
    assert!(super::parse_with_config(&nested(30, ""), peg).is_err());
}

#[test]
fn parse_case_ended_by_esac_before_paren() {
    // Where an item could start, `esac` ends the command, even if a `)` follows.
    let peg = &super::parser_configs()[0];
    for input in [
        "( case x in x) echo x;; esac )",
        "( case x in (x) echo x;; esac)",
        "( case x in x) echo x;& y) ;; esac )",
        "( case x in esac )",
        // `esac` is still a pattern after a `(` or a `|`.
        "case x in (esac) echo x;; esac",
        "case x in x|esac) echo x;; esac",
    ] {
        assert!(super::parse_with_config(input, peg).is_ok(), "for {input}");
    }
    assert!(super::parse_with_config("case x in esac) echo x;; esac", peg).is_err());
}

// If clause

#[test]
fn parse_if_simple() -> Result<()> {
    let input = "if true; then echo yes; fi";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_if_else() -> Result<()> {
    let input = "if true; then echo yes; else echo no; fi";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_if_elif() -> Result<()> {
    let input = "if false; then echo one; elif true; then echo two; else echo three; fi";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_if_multiline() -> Result<()> {
    let input = r"if true
then
    echo yes
else
    echo no
fi";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// While/Until

#[test]
fn parse_while() -> Result<()> {
    let input = "while true; do echo loop; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_until() -> Result<()> {
    let input = "until false; do echo loop; done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

#[test]
fn parse_while_multiline() -> Result<()> {
    let input = r"while true
do
    echo loop
    break
done";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Mixed/nested

#[test]
fn parse_arith_and_non_arith_parens() -> Result<()> {
    let input = "( : && ( (( 0 )) || : ) )";
    let result = test_with_snapshot(input)?;
    assert_snapshot_redacted!(ParseResult {
        input,
        result: &result
    });
    Ok(())
}

// Runs of parentheses that turn out not to be arithmetic (or not to be closed)

#[test]
fn parse_nested_parens_quickly() {
    // A `(` is tried as the start of an arithmetic command or group before it's read as anything
    // else. Unless each is read as arithmetic only once, a run of them takes time exponential in
    // its length.
    let peg = &super::parser_configs()[0];

    // Never closed.
    for (open, n) in [
        ("(", 40),
        ("( ", 40),
        ("{ ((", 13),
        ("for ((", 40),
        ("[[ a =~ ((", 40),
        ("[[ a =~ ( (", 40),
    ] {
        let input = open.repeat(n);
        assert!(
            matches!(
                super::parse_with_config(&input, peg),
                Err(crate::error::ParseError::ParsingAtEndOfInput)
            ),
            "for {input}"
        );
    }

    // Closed, but not arithmetic: read as nested subshells.
    for (open, close, n) in [("(", ";:)", 40), ("( ", " )", 40), ("{ (( ", " )); }", 13)] {
        let input = std::format!("{}:{}", open.repeat(n), close.repeat(n));
        assert!(super::parse_with_config(&input, peg).is_ok(), "for {input}");
    }
}

#[test]
fn parse_error_in_nested_subshells_is_reported_where_it_is() {
    // `( (` can't start an arithmetic command, so what's in it isn't read as one: the error is at
    // the `;;`, and not at the end of the input, which would suggest that more input is needed.
    let result = super::parse_with_config("( (echo ;;", &super::parser_configs()[0]);
    assert!(
        matches!(&result, Err(crate::error::ParseError::ParsingNear(position)) if position.column == 9),
        "{result:?}"
    );
}
