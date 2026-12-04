//! Parsing for shell instances.

use std::io::Read;

use crate::{Shell, extensions, trace_categories};

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Parses the given reader as a shell program, returning the resulting Abstract Syntax Tree
    /// for the program.
    pub fn parse<R: Read>(
        &self,
        reader: R,
    ) -> Result<brush_parser::ast::Program, brush_parser::ParseError> {
        let mut parser = create_parser(reader, &self.parser_options());

        tracing::debug!(target: trace_categories::PARSE, "Parsing reader as program...");
        parser.parse_program()
    }

    /// Parses the given string as a shell program, returning the resulting Abstract Syntax Tree
    /// for the program.
    ///
    /// # Arguments
    ///
    /// * `s` - The string to parse as a program.
    pub fn parse_string<S: Into<String>>(
        &self,
        s: S,
    ) -> Result<brush_parser::ast::Program, brush_parser::ParseError> {
        let s: String = s.into();
        parse_string_impl(&s, &self.parser_options())
    }

    /// Parses a line-oriented shell input unit.
    ///
    /// Returns `None` if more input could complete it. At end of input, use
    /// [`Self::parse_string`] to report incomplete constructs as parse errors.
    pub fn parse_input_unit(
        &self,
        input: &str,
    ) -> Option<Result<brush_parser::ast::Program, brush_parser::ParseError>> {
        use brush_parser::ParseError;

        let result = self.parse_string(input);
        match &result {
            Err(ParseError::Tokenizing { inner, .. }) if inner.is_incomplete() => None,
            Err(ParseError::ParsingAtEndOfInput) => None,
            // A trailing escaped newline is discarded by the tokenizer.
            // Without the newline, the unclosed escape makes this incomplete.
            Ok(_)
                if input.strip_suffix('\n').is_some_and(|line| {
                    line.ends_with('\\')
                        && matches!(
                            self.parse_string(line),
                            Err(ParseError::Tokenizing { inner, .. }) if inner.is_incomplete()
                        )
                }) =>
            {
                None
            }
            _ => Some(result),
        }
    }

    /// Returns the options that should be used for parsing shell programs; reflects
    /// the current configuration state of the shell and may change over time.
    pub const fn parser_options(&self) -> brush_parser::ParserOptions {
        brush_parser::ParserOptions {
            enable_extended_globbing: self.options.extended_globbing,
            posix_mode: self.options.posix_mode,
            sh_mode: self.options.sh_mode,
            tilde_expansion_at_word_start: true,
            tilde_expansion_after_colon: false,
            parser_impl: self.parser_impl,
        }
    }
}

#[cached::macros::cached(
    max_size = 64,
    key = "(String, brush_parser::ParserOptions)",
    convert = r#"{ (s.to_owned(), parser_options.to_owned()) }"#
)]
fn parse_string_impl(
    s: &str,
    parser_options: &brush_parser::ParserOptions,
) -> Result<brush_parser::ast::Program, brush_parser::ParseError> {
    let mut parser = create_parser(s.as_bytes(), parser_options);

    tracing::debug!(target: trace_categories::PARSE, "Parsing string as program...");
    parser.parse_program()
}

pub(super) fn create_parser<R: Read>(
    r: R,
    parser_options: &brush_parser::ParserOptions,
) -> brush_parser::Parser<std::io::BufReader<R>> {
    let reader = std::io::BufReader::new(r);
    brush_parser::Parser::new(reader, parser_options)
}
