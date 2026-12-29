use crate::tokenizer;

/// Represents an error that occurred while parsing tokens.
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum ParseError {
    /// A parsing error occurred near the given position.
    #[error("syntax error at line {} col {}", .0.line, .0.column)]
    ParsingNear(crate::SourcePosition),

    /// A parsing error occurred at the end of the input.
    #[error("syntax error at end of input")]
    ParsingAtEndOfInput,

    /// An error occurred while tokenizing the input stream.
    #[error("{} (detected near {})", .inner, .position.as_ref().map_or_else(|| String::from("<unknown position>"), |p| std::format!("line {} col {}", p.line, p.column)))]
    Tokenizing {
        /// The inner error.
        inner: tokenizer::TokenizerError,
        /// Optionally provides the position of the error.
        position: Option<crate::SourcePosition>,
    },
}

impl ParseError {
    /// Returns whether the input only ended too early (e.g., partway through a command, a quoted
    /// string or a here-document), so that more input could make it valid. A front end that reads a
    /// line at a time can then ask for another line. After any other error, no further input helps.
    ///
    /// This needs whole lines, with their newlines: `echo >` could still be given a file name, but
    /// once a newline follows, it's invalid.
    ///
    /// Some things it can't tell:
    ///
    /// - Input can hold an error that's only found once more follows, as in `echo $(fi`, where a
    ///   command substitution is parsed after its end is found. That's called incomplete until then.
    /// - Likewise, an error before an unterminated token (e.g., `fi 'a`) is called incomplete, since
    ///   all of the input is split into tokens before any is parsed.
    /// - Input ending in a line continuation (a backslash and a newline) may parse without an error,
    ///   as it does at the end of a script, though a reader of lines would go on to the next one.
    /// - The experimental `ParserImpl::Winnow` reports every syntax error as
    ///   [`ParseError::ParsingAtEndOfInput`], so each is called incomplete.
    pub const fn is_incomplete(&self) -> bool {
        // Without a wildcard, so that a new variant has to choose.
        match self {
            Self::ParsingAtEndOfInput => true,
            Self::Tokenizing { inner, position: _ } => inner.is_incomplete(),
            Self::ParsingNear(_) => false,
        }
    }
}

#[cfg(feature = "diagnostics")]
#[allow(clippy::cast_sign_loss)]
#[allow(unused)] // Workaround unused warnings in nightly versions of the compiler
pub mod miette {
    use super::ParseError;
    use miette::SourceOffset;

    impl ParseError {
        /// Convert the original error to one miette can pretty print
        pub fn to_pretty_error(self, input: impl Into<String>) -> PrettyError {
            let input = input.into();
            let location = match self {
                Self::ParsingNear(ref pos) => {
                    Some(SourceOffset::from_location(&input, pos.line, pos.column))
                }
                Self::Tokenizing { ref position, .. } => position
                    .as_ref()
                    .map(|p| SourceOffset::from_location(&input, p.line, p.column)),
                Self::ParsingAtEndOfInput => {
                    Some(SourceOffset::from_location(&input, usize::MAX, usize::MAX))
                }
            };

            PrettyError {
                cause: self,
                input,
                location,
            }
        }
    }

    /// Represents an error that occurred while parsing tokens.
    #[derive(thiserror::Error, Debug, miette::Diagnostic)]
    #[error("Cannot parse the input script")]
    pub struct PrettyError {
        cause: ParseError,
        #[source_code]
        input: String,
        #[label("{cause}")]
        location: Option<SourceOffset>,
    }
}

/// Represents a parsing error with its location information
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ParseErrorLocation {
    #[from]
    inner: peg::error::ParseError<peg::str::LineCol>,
}

/// Represents an error that occurred while parsing a word.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WordParseError {
    /// An error occurred while parsing an arithmetic expression.
    #[error("failed to parse arithmetic expression")]
    ArithmeticExpression(ParseErrorLocation),

    /// An error occurred while parsing a shell pattern.
    #[error("failed to parse pattern")]
    Pattern(ParseErrorLocation),

    /// An error occurred while parsing a prompt string.
    #[error("failed to parse prompt string")]
    Prompt(ParseErrorLocation),

    /// An error occurred while parsing a parameter.
    #[error("failed to parse parameter '{0}'")]
    Parameter(String, ParseErrorLocation),

    /// An error occurred while parsing for brace expansion.
    #[error("failed to parse for brace expansion: '{0}'")]
    BraceExpansion(String, ParseErrorLocation),

    /// An error occurred while parsing a word.
    #[error("failed to parse word '{0}'")]
    Word(String, ParseErrorLocation),

    /// Text isn't the value of a compound assignment.
    #[error("not a compound assignment value: '{0}'")]
    CompoundAssignmentValue(String),
}

/// Represents an error that occurred while parsing a (non-extended) test command.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct TestCommandParseError(#[from] peg::error::ParseError<usize>);

/// Represents an error that occurred while parsing a key-binding specification.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BindingParseError {
    /// An unknown error occurred while parsing a key-binding specification.
    #[error("unknown error while parsing key-binding: '{0}'")]
    Unknown(String),

    /// A key code was missing from the key-binding specification.
    #[error("missing key code in key-binding")]
    MissingKeyCode,
}

pub(crate) fn convert_peg_parse_error(
    err: &peg::error::ParseError<usize>,
    tokens: &[crate::Token],
) -> ParseError {
    let approx_token_index = err.location;

    if approx_token_index < tokens.len() {
        let token = &tokens[approx_token_index];
        ParseError::ParsingNear((*token.location().start).clone())
    } else {
        ParseError::ParsingAtEndOfInput
    }
}

#[cfg(test)]
mod tests {
    use crate::{Parser, ParserOptions};

    /// Returns whether the input is incomplete, or `None` if it's valid.
    fn incomplete(input: &str) -> Option<bool> {
        Parser::new(input.as_bytes(), &ParserOptions::default())
            .parse_program()
            .err()
            .map(|err| err.is_incomplete())
    }

    #[test]
    fn input_ending_inside_a_command_is_incomplete() {
        // Each is incomplete after every line but its last.
        for program in [
            "if true\nthen\n:\nelif\n:\nthen\n:\nelse\n:\nfi\n",
            "for x\nin a\ndo\n:\ndone\n",
            "for x in a; {\n(:)\n}\n",
            "for ((i = 0;\ni < 3;\ni++))\ndo\n:\ndone\n",
            "while\n:\ndo\n:\ndone\n",
            "case x\nin\n(a)\n:\n;;\nb | c) :\nesac\n",
            "f()\n{\n(\n:\n)\n}\n",
            "a=(\n1\n[2]=3\n)\n",
            "[[\n( -n x\n) &&\nx == y\n]]\n",
            "((1 +\n2))\n",
            "a |\nb &&\nc ||\nd\n",
            "echo 'a\nb' \"c\nd\" $'e\nf' `g\nh`\n",
            "echo $(a\nb) $((1 +\n2)) ${x:-\ny} @(a\n)\n",
            "cat <<A <<-'B'\na\nA\nb\n\tB\n",
            // An empty tag's body ends at the first empty line.
            "cat <<''\na\n\n",
        ] {
            let lines: Vec<_> = program.split_inclusive('\n').collect();
            for count in 1..=lines.len() {
                let start = lines[..count].concat();
                let expected = (count < lines.len()).then_some(true);
                assert_eq!(incomplete(&start), expected, "for {start:?}");
            }
        }

        // A line can't end like this, but a front end can ask about a backslash on its own.
        assert_eq!(incomplete("echo a\\"), Some(true));
    }

    #[test]
    fn invalid_input_is_not_incomplete() {
        for input in [
            "echo ;;\n",
            "( (echo ;;\n",
            "for x in a; done\n",
            "a | |\n",
            // The newline is what's invalid.
            "echo >\n",
            "cat <<\n",
            // A reserved word where a command should start, even without a newline.
            "fi\n",
            "fi",
            // A word before a parenthesis that isn't the start of an array assignment.
            "echo (hi\n",
            "a=b (hi\n",
            "echo --f=(hi\n",
            "if ( fi\n",
            "[[ ( a\n",
        ] {
            assert_eq!(incomplete(input), Some(false), "for {input:?}");
        }

        let too_deep = "$(".repeat(10_000);
        assert_eq!(incomplete(&too_deep), Some(false));
    }
}
