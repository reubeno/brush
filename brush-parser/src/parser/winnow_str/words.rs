use std::borrow::Cow;

use winnow::combinator::{fail, trace};
use winnow::error::ContextError;
use winnow::prelude::*;
use winnow::token::take_while;

use crate::ast;

use super::helpers::{extglob_pattern, parse_balanced_delimiters, peek_char, tilde_expansion};
use super::position::PositionTracker;
use super::types::{ParseContext, StrStream};

// ============================================================================
// Word parsing
// ============================================================================

/// Parse a bare word (literal characters only, no quotes or expansions)
/// Corresponds to the `literal_chars` part of tokenizer's word parsing
///
/// A word character is anything that's NOT:
/// - Whitespace: ' ', '\t', '\n', '\r'
/// - Operators: '|', '&', ';', '<', '>', '(', ')'
/// - Quote/expansion starters: '$', backtick, '\'', '"', '\\'
///
/// Note: '{' and '}' ARE allowed in words for brace expansion (e.g., {1..10}, {a,b,c})
/// Brace groups ({ commands; }) are distinguished by requiring whitespace after '{' and before '}'
///
/// Note: Shell keywords (if, then, fi, etc.) are NOT excluded here because they
/// can be used as regular words in non-keyword contexts (e.g., "echo done").
/// The `command()` parser tries compound commands first, so keywords in keyword
/// positions will be matched by compound command parsers before `bare_word` sees them.
pub(super) fn bare_word<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    take_while(1.., |c: char| {
        !matches!(
            c,
            ' ' | '\t' | '\n' | '\r' |  // Whitespace
            '|' | '&' | ';' | '<' | '>' | '(' | ')' |  // Operators (note: { } removed to allow brace expansion)
            '$' | '`' | '\'' | '"' | '\\' | // Quote/expansion starts
            '@' | '?' | '*' | '+' | '!' // Extglob prefixes — stop so word_part can dispatch
        )
    })
}

/// Parse a bare word including extglob prefix characters (`@`, `?`, `*`, `+`, `!`):
/// a word when extglob is disabled, and a function name, which may hold them.
pub(super) fn bare_word_including_extglob<'a>()
-> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    take_while(1.., |c: char| {
        !matches!(
            c,
            ' ' | '\t' | '\n' | '\r' |  // Whitespace
            '|' | '&' | ';' | '<' | '>' | '(' | ')' |  // Operators
            '$' | '`' | '\'' | '"' | '\\' // Quote/expansion starts
        )
    })
}

/// Parse a non-reserved word (for use as command names)
/// Reserved words cannot be used as command names in simple commands
pub(super) fn non_reserved_word<'a>(
    ctx: &'a ParseContext<'a>,
    tracker: &'a PositionTracker,
) -> impl ModalParser<StrStream<'a>, ast::Word, ContextError> + 'a {
    word_as_ast(ctx, tracker)
        .verify(|word: &ast::Word| !super::helpers::is_reserved_word(&word.value))
}

/// Parse a command word, the first word of a simple command after its prefix.
///
/// Bash's lexer stops treating a word as reserved once it has read an
/// assignment prefix, so `y=1 }` runs a command named `}`. Inside a brace
/// group the reserved word still closes the group: `{ y=1 }` parses as a
/// group, so only there is a reserved word refused as a command name.
pub(super) fn cmd_word<'a>(
    ctx: &'a ParseContext<'a>,
    tracker: &'a PositionTracker,
    in_brace: bool,
) -> impl ModalParser<StrStream<'a>, ast::Word, ContextError> + 'a {
    word_as_ast(ctx, tracker).verify(move |word: &ast::Word| {
        !(in_brace && super::helpers::is_reserved_word(&word.value))
    })
}

// ============================================================================
// Variable Expansions
// ============================================================================

/// Parse a simple variable reference: $VAR
/// Returns the expansion text including the $
pub(super) fn simple_variable<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    (
        '$',
        winnow::token::take_while(1.., |c: char| c.is_alphanumeric() || c == '_'),
    )
        .take()
}

/// Parse a braced variable reference: ${VAR}
/// Returns the expansion text including ${ }
pub(super) fn braced_variable<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    parse_balanced_delimiters("${", Some('{'), '}', 1)
}

/// Parse an arithmetic expansion: $((expr))
/// Returns the expansion text including $(( ))
pub(super) fn arithmetic_expansion<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    parse_balanced_delimiters("$((", Some('('), ')', 2)
}

/// Parse a legacy arithmetic expansion: $[expr]
/// Returns the expansion text including $[ ]
pub(super) fn legacy_arithmetic_expansion<'a>()
-> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    parse_balanced_delimiters("$[", Some('['), ']', 1)
}

/// Parse a command substitution: $(cmd)
/// Returns the expansion text including $( )
///
/// The tokenizer finds the closing `)`, as it does for the PEG parser, so here-document
/// bodies, quotes and `case` patterns in the command are skipped as in a full script.
pub(super) fn command_substitution<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    move |input: &mut StrStream<'a>| {
        // Need to be careful: $(( is arithmetic, $( is command substitution
        winnow::combinator::peek(winnow::combinator::not("$((")).parse_next(input)?;
        let rest: &str = input.as_ref();
        let Some(command) = rest.strip_prefix("$(") else {
            return fail.parse_next(input);
        };
        let options = super::parse_state::tokenizer_options();
        match crate::tokenizer::command_substitution_body(command, &options) {
            Ok(body) => Ok(input.next_slice(2 + body.len() + 1)),
            Err(_) => fail.parse_next(input),
        }
    }
}

/// Parse a backtick command substitution: `cmd`
/// Returns the expansion text including backticks
pub(super) fn backtick_substitution<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError>
{
    move |input: &mut StrStream<'a>| {
        let rest: &str = input.as_ref();
        match backquoted_len(rest) {
            Some(len) => Ok(input.next_slice(len)),
            None => fail.parse_next(input),
        }
    }
}

/// The length of the backquoted command at the start of `text`, both backquotes included:
/// as in bash, it ends at the first backquote no backslash escapes, whatever quotes are in
/// it. `None` when it does not end.
fn backquoted_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'`') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// Parse special parameter: $0, $1, $?, $@, etc.
/// Returns the expansion text including the $
pub(super) fn special_parameter<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    (
        '$',
        winnow::combinator::alt((
            winnow::token::one_of(['0', '1', '2', '3', '4', '5', '6', '7', '8', '9']),
            winnow::token::one_of(['?', '@', '*', '#', '$', '!', '-', '_']),
        )),
    )
        .take()
}

/// Parse a dollar-prefixed expansion: $VAR, ${...}, $(...), $((...)), $', $"
///
/// This is the central dispatcher for all `$`-initiated constructs.
/// Returns the expansion text including the leading `$`.
///
/// Order matters: more specific patterns must come before more general ones:
/// - `$'` (ANSI-C quote) before `$` followed by anything
/// - `$"` (gettext quote) before `$` followed by anything
/// - `$((` (arithmetic) before `$(` (command substitution)
/// - `${` (braced variable) before `$VAR` (simple variable)
pub(super) fn dollar_expansion<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> + 'a
{
    winnow::combinator::alt((
        ansi_c_quoted_string(),         // $'
        gettext_double_quoted_string(), // $"
        arithmetic_expansion(),         // $((
        legacy_arithmetic_expansion(),  // $[
        command_substitution(),         // $(
        braced_variable(),              // ${
        special_parameter(),            // $1, $?, etc.
        simple_variable(),              // $VAR
    ))
}

/// Parse a dollar-prefixed expansion inside a double-quoted string.
///
/// Unlike `dollar_expansion`, this excludes `$'` and `$"` because those
/// are standalone quote constructs that cannot be nested inside double quotes.
/// In `"..."`, `$'` and `$"` would incorrectly match the closing `"` or `'`.
pub(super) fn dollar_expansion_in_double_quotes<'a>()
-> impl ModalParser<StrStream<'a>, &'a str, ContextError> + 'a {
    winnow::combinator::alt((
        arithmetic_expansion(),        // $((
        legacy_arithmetic_expansion(), // $[
        command_substitution(),        // $(
        braced_variable(),             // ${
        special_parameter(),           // $1, $?, etc.
        simple_variable(),             // $VAR
    ))
}

// ============================================================================
// Quoted Strings
// ============================================================================

/// Parse a single-quoted string: 'text'
/// In single quotes, everything is literal except the closing quote
/// Returns the full string including quotes (e.g., "'text'")
///
/// Once we see the opening quote, we're committed to parsing the string.
/// An unterminated string is a fatal error (Cut), not backtrackable.
pub(super) fn single_quoted_string<'a>()
-> impl ModalParser<StrStream<'a>, &'a str, ContextError> + 'a {
    move |input: &mut StrStream<'a>| {
        let rest: &str = input.as_ref();
        let Some(body) = rest.strip_prefix('\'') else {
            return fail.parse_next(input);
        };
        if let Some(end) = body.find('\'') {
            return Ok(input.next_slice(end + 2));
        }
        // Unterminated: a fatal error at the end of the input, which more input may complete.
        let _ = input.next_slice(rest.len());
        Err(winnow::error::ErrMode::Cut(ContextError::default()))
    }
}

/// Parse an ANSI-C quoted string: $'text'.
/// Returns the full string including the $'...' syntax (e.g., `$'text'`).
/// The body follows C escape rules only: a backslash escapes the next
/// character (including `\'` and `\\`), and no other shell construct exists
/// inside — a `"` is a literal character, so this cannot go through
/// `parse_balanced_delimiters`, whose construct scanner would consume a
/// double-quoted string across the closing `'` (e.g. `$'"\''`).
pub(super) fn ansi_c_quoted_string<'a>() -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    move |input: &mut StrStream<'a>| {
        let start = input.checkpoint();
        winnow::token::literal("$'").parse_next(input)?;
        loop {
            match winnow::token::any::<_, ContextError>.parse_next(input) {
                Ok('\'') => break,
                Ok('\\') => {
                    // Escaped char (may itself be `'`); consume it. A trailing
                    // backslash at end of input fails on the next iteration.
                    let _ = winnow::token::any::<_, ContextError>.parse_next(input);
                }
                Ok(_) => {}
                // Unterminated: fatal, as with single_quoted_string.
                Err(_) => return Err(winnow::error::ErrMode::Cut(ContextError::default())),
            }
        }
        Ok(super::helpers::take_slice_from_checkpoints(input, &start))
    }
}

/// Parse a gettext-style double-quoted string: $"text".
/// Returns the full string including the $"..." syntax (e.g., `$"text"`).
/// This is used for localization in bash.
pub(super) fn gettext_double_quoted_string<'a>()
-> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    parse_balanced_delimiters("$\"", None, '"', 1)
}

/// Parse a double-quoted string: "text".
///
/// Returns the full string including quotes (e.g., `"text"`).
/// Handles backslash escape sequences and dollar expansions
/// (which may span multiple lines for heredocs) inside the string.
///
/// Uses `cut` semantics - once we see the opening quote, we're committed
/// to parsing the string. An unterminated string is a fatal error.
pub(super) fn double_quoted_string<'a>()
-> impl ModalParser<StrStream<'a>, &'a str, ContextError> + 'a {
    move |input: &mut StrStream<'a>| {
        let start = input.checkpoint();

        // Match opening quote
        '"'.parse_next(input)?;

        loop {
            let Ok(ch) = peek_char().parse_next(input) else {
                // Hit end of input without closing quote - this is a fatal error
                // because we're committed to the string once we see the opening quote
                return Err(winnow::error::ErrMode::Cut(ContextError::default()));
            };

            match ch {
                '"' => {
                    '"'.parse_next(input)?; // consume closing quote
                    break;
                }
                '\\' => {
                    '\\'.parse_next(input)?; // consume backslash
                    let _ = winnow::token::any::<_, winnow::error::ErrMode<ContextError>>
                        .parse_next(input); // consume escaped char
                }
                '$' => {
                    // A `$(` whose end is not there yet makes the input incomplete: the
                    // command may hold a quote of its own, in a here-document body.
                    let rest: &str = input.as_ref();
                    if rest.starts_with("$(") && !rest.starts_with("$((") {
                        command_substitution().parse_next(input)?;
                        continue;
                    }
                    // Use dollar_expansion_in_double_quotes which excludes $' and $"
                    // because those would incorrectly match the closing quote.
                    // This handles ${...} with nested quotes, $(...), $((...)), etc.
                    let _ = dollar_expansion_in_double_quotes().parse_next(input);
                }
                '`' => {
                    // Through the first backquote no backslash escapes; an unterminated
                    // one makes the input incomplete.
                    backtick_substitution().parse_next(input)?;
                }
                _ => {
                    winnow::token::any::<_, winnow::error::ErrMode<ContextError>>
                        .parse_next(input)?; // consume regular char
                }
            }
        }

        Ok(super::helpers::take_slice_from_checkpoints(input, &start))
    }
}

/// Parse an escape sequence: `\c`, or `\<extglob_prefix>(…)` when extglob is
/// enabled.
///
/// The tokenizer enters extglob mode whenever the last consumed character can
/// start an extglob and the next character is `(`, even when the prefix was
/// escaped.  We mirror that here: `\@(pattern)` is returned as a single slice
/// `\@(pattern)` so it stays in the same word.
///
/// Returns the full consumed slice including the leading backslash.
pub(super) fn escape_sequence<'a>(
    extglob_enabled: bool,
) -> impl ModalParser<StrStream<'a>, &'a str, ContextError> {
    move |input: &mut StrStream<'a>| {
        let start = input.checkpoint();
        '\\'.parse_next(input)?;
        let c = winnow::token::any::<_, winnow::error::ErrMode<ContextError>>.parse_next(input)?;

        // If the escaped char is an extglob prefix and '(' follows, consume
        // the balanced parens so the whole construct stays in this word.
        if extglob_enabled && matches!(c, '@' | '?' | '*' | '+' | '!') {
            let _ = winnow::combinator::opt(parse_balanced_delimiters("(", Some('('), ')', 1))
                .parse_next(input)?;
        }

        Ok(super::helpers::take_slice_from_checkpoints(input, &start))
    }
}

/// Parse a word part (bare text, single quote, double quote, escape, or expansion)
/// Returns the string value of the part
/// The `last_char` parameter helps detect tilde-after-colon
pub(super) fn word_part<'a>(
    ctx: &'a ParseContext<'a>,
    last_char: Option<char>,
) -> impl ModalParser<StrStream<'a>, Cow<'a, str>, ContextError> + 'a {
    move |input: &mut StrStream<'a>| {
        // Fast path: dispatch on first character
        let ch = peek_char().parse_next(input)?;

        match ch {
            '\'' => single_quoted_string().map(Cow::Borrowed).parse_next(input),
            '"' => double_quoted_string().map(Cow::Borrowed).parse_next(input),
            '$' => {
                // Try dollar expansion; if it fails, treat $ as a literal
                if let Some(expansion) =
                    winnow::combinator::opt(dollar_expansion()).parse_next(input)?
                {
                    Ok(Cow::Borrowed(expansion))
                } else {
                    // Lone $ or invalid expansion - treat as literal
                    winnow::token::take(1usize)
                        .map(Cow::Borrowed)
                        .parse_next(input)
                }
            }
            '`' => backtick_substitution().map(Cow::Borrowed).parse_next(input),
            '\\' => escape_sequence(ctx.options.enable_extended_globbing)
                .map(Cow::Borrowed)
                .parse_next(input),
            // Tilde after colon: ~user or ~ expansion
            '~' if ctx.options.tilde_expansion_after_colon && last_char == Some(':') => {
                // `opt` gives back what a failed tilde expansion consumed.
                if let Some(tilde_expr) =
                    winnow::combinator::opt(tilde_expansion()).parse_next(input)?
                {
                    Ok(Cow::Borrowed(tilde_expr))
                } else {
                    bare_word().map(Cow::Borrowed).parse_next(input)
                }
            }
            // Extended glob patterns start with ?, *, +, @, or ! followed by (
            '?' | '*' | '+' | '@' | '!' if ctx.options.enable_extended_globbing => {
                if let Some(pattern) =
                    winnow::combinator::opt(extglob_pattern()).parse_next(input)?
                {
                    Ok(Cow::Borrowed(pattern))
                } else {
                    // Not an extglob — consume just the prefix char as a literal.
                    // bare_word() stops at these chars, so the next word_part
                    // iteration will continue with whatever follows.
                    winnow::token::take(1usize)
                        .map(Cow::Borrowed)
                        .parse_next(input)
                }
            }
            // When extglob is disabled, treat ?, *, +, @, ! as regular word characters
            '?' | '*' | '+' | '@' | '!' => bare_word_including_extglob()
                .map(Cow::Borrowed)
                .parse_next(input),
            // Default: parse as bare word (most common case)
            _ => bare_word().map(Cow::Borrowed).parse_next(input),
        }
    }
}

/// Parse a word (one or more word parts combined)
/// Handles quoted strings, escapes, and bare text
/// Corresponds to: the tokenizer's word parsing
pub(super) fn word_as_ast<'a>(
    ctx: &'a ParseContext<'a>,
    tracker: &'a PositionTracker,
) -> impl ModalParser<StrStream<'a>, ast::Word, ContextError> + 'a {
    trace("word_as_ast", move |input: &mut StrStream<'a>| {
        let start_offset = tracker.offset_from_locating(input);

        // Check for tilde at word start if enabled
        let mut value: Cow<'_, str> = Cow::Borrowed("");
        let mut last_char = None;

        if ctx.options.tilde_expansion_at_word_start {
            if peek_char().parse_next(input).ok() == Some('~') {
                // `opt` gives back what a failed tilde expansion consumed: a tilde that
                // doesn't start one (`~)` in a case pattern) is read as text.
                if let Some(tilde_expr) =
                    winnow::combinator::opt(tilde_expansion()).parse_next(input)?
                {
                    last_char = tilde_expr.chars().last();
                    value = Cow::Borrowed(tilde_expr);
                }
            }
        }

        // Parse remaining word parts, tracking last character for tilde-after-colon detection
        loop {
            let result = word_part(ctx, last_char).parse_next(input);
            match result {
                Ok(part) => {
                    // Update last_char efficiently - just get the last char of the new part
                    last_char = part.chars().last().or(last_char);

                    // Optimize: avoid allocation if this is the first and only part
                    if value.is_empty() {
                        value = part;
                    } else {
                        // Need to combine parts - must allocate
                        value.to_mut().push_str(&part);
                    }
                }
                Err(winnow::error::ErrMode::Cut(e)) => {
                    // Cut errors are fatal - propagate them
                    return Err(winnow::error::ErrMode::Cut(e));
                }
                Err(_) => {
                    // Backtrack errors are not fatal - just stop parsing word parts
                    break;
                }
            }
        }

        // Must have at least one character
        if value.is_empty() {
            return fail.parse_next(input);
        }

        let end_offset = tracker.offset_from_locating(input);
        let loc = tracker.range_to_span(start_offset..end_offset);

        Ok(ast::Word {
            value: value.into_owned(),
            loc: Some(loc),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::winnow_str::types::StrStream;

    #[test]
    fn test_ansi_c_quoted_string_simple() {
        let input = StrStream::new("$'hello'");
        let result = super::ansi_c_quoted_string().parse_next(&mut input.clone());
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "$'hello'");
    }

    #[test]
    fn test_ansi_c_quoted_string_with_escape() {
        let input = StrStream::new("$'\\n'");
        let result = super::ansi_c_quoted_string().parse_next(&mut input.clone());
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "$'\\n'");
    }

    #[test]
    fn test_ansi_c_quoted_string_escaped_quote() {
        let input = StrStream::new("$'a\\'b'");
        let result = super::ansi_c_quoted_string().parse_next(&mut input.clone());
        assert_eq!(result.unwrap(), "$'a\\'b'");
    }

    #[test]
    fn test_ansi_c_quoted_string_double_quote_is_literal() {
        // bash `declare -p COMP_WORDBREAKS` emits this shape; the `"` must not
        // open a construct that swallows the closing `'`.
        let input = StrStream::new("$'\"\\''");
        let result = super::ansi_c_quoted_string().parse_next(&mut input.clone());
        assert_eq!(result.unwrap(), "$'\"\\''");
    }

    #[test]
    fn test_ansi_c_quoted_string_unterminated_is_fatal() {
        let input = StrStream::new("$'oops");
        let result = super::ansi_c_quoted_string().parse_next(&mut input.clone());
        assert!(matches!(result, Err(winnow::error::ErrMode::Cut(_))));
    }
}
