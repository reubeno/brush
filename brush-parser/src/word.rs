//! Parser for shell words, used in expansion and other contexts.
//!
//! Implements support for:
//!
//! - Text quoting (single, double, ANSI C).
//! - Escape sequences.
//! - Tilde prefixes.
//! - Parameter expansion expressions.
//! - Command substitution expressions.
//! - Arithmetic expansion expressions.

use std::fmt::Debug;
use std::fmt::Display;

use crate::ParserOptions;
use crate::SourceSpan;
use crate::ast;
use crate::error;
use crate::tokenizer;

/// Encapsulates a `WordPiece` together with its position in the string it came from.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub struct WordPieceWithSource {
    /// The word piece.
    pub piece: WordPiece,
    /// The start index of the piece in the source string.
    pub start_index: usize,
    /// The end index of the piece in the source string.
    pub end_index: usize,
}

/// Represents a piece of a word.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum WordPiece {
    /// A simple unquoted, unescaped string.
    Text(String),
    /// A string that is single-quoted.
    SingleQuotedText(String),
    /// A string that is ANSI-C quoted.
    AnsiCQuotedText(String),
    /// A sequence of pieces that are embedded in double quotes.
    DoubleQuotedSequence(Vec<WordPieceWithSource>),
    /// Gettext enabled variant of [`WordPiece::DoubleQuotedSequence`].
    GettextDoubleQuotedSequence(Vec<WordPieceWithSource>),
    /// A tilde expansion.
    TildeExpansion(TildeExpr),
    /// A parameter expansion.
    ParameterExpansion(ParameterExpr),
    /// A command substitution.
    CommandSubstitution(String),
    /// A backquoted command substitution.
    BackquotedCommandSubstitution(String),
    /// An escape sequence.
    EscapeSequence(String),
    /// An arithmetic expression.
    ArithmeticExpression(ast::UnexpandedArithmeticExpr),
}

/// Represents an expandable tilde expression (e.g., ~).
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum TildeExpr {
    /// `~`
    Home,
    /// `~<user>`
    UserHome(String),
    /// `~+`
    WorkingDir,
    /// `~-`
    OldWorkingDir,
    /// Represents a tilde expansion of the form `~+N`, referring to the Nth directory in
    /// the shell's directory stack, starting at the top of the stack. Note that the directory
    /// stack is expected to contains the current working directory as its topmost entry.
    NthDirFromTopOfDirStack {
        /// Index into the directory stack (zero-based: 0 is the top of the stack).
        n: usize,
        /// Whether the '+' prefix was explicitly used.
        plus_used: bool,
    },
    /// Represents a tilde expansion of the form `~-N`, referring to the Nth directory in
    /// the shell's directory stack, starting at the bottom of the stack.
    NthDirFromBottomOfDirStack {
        /// Index into the directory stack (zero-based: 0 is the bottom of the stack).
        n: usize,
    },
}

/// Type of a parameter test.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum ParameterTestType {
    /// Check for unset or null.
    UnsetOrNull,
    /// Check for unset.
    Unset,
}

/// A parameter, used in a parameter expansion.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum Parameter {
    /// A 0-indexed positional parameter.
    Positional(u32),
    /// A special parameter.
    Special(SpecialParameter),
    /// A named variable.
    Named(String),
    /// An index into a named variable.
    NamedWithIndex {
        /// Variable name.
        name: String,
        /// Index.
        index: String,
    },
    /// A named array variable with all indices.
    NamedWithAllIndices {
        /// Variable name.
        name: String,
        /// Whether to concatenate the values.
        concatenate: bool,
    },
}

impl Display for Parameter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Positional(n) => write!(f, "${n}"),
            Self::Special(s) => write!(f, "${s}"),
            Self::Named(name) => write!(f, "${{{name}}}"),
            Self::NamedWithIndex { name, index } => {
                write!(f, "${{{name}[{index}]}}")
            }
            Self::NamedWithAllIndices { name, concatenate } => {
                if *concatenate {
                    write!(f, "${{{name}[*]}}")
                } else {
                    write!(f, "${{{name}[@]}}")
                }
            }
        }
    }
}

/// A special parameter, used in a parameter expansion.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum SpecialParameter {
    /// All positional parameters.
    AllPositionalParameters {
        /// Whether to concatenate the values.
        concatenate: bool,
    },
    /// The count of positional parameters.
    PositionalParameterCount,
    /// The last exit status in the shell.
    LastExitStatus,
    /// The current shell option flags.
    CurrentOptionFlags,
    /// The current shell process ID.
    ProcessId,
    /// The last background process ID managed by the shell.
    LastBackgroundProcessId,
    /// The name of the shell.
    ShellName,
}

impl Display for SpecialParameter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AllPositionalParameters { concatenate } => {
                if *concatenate {
                    write!(f, "*")
                } else {
                    write!(f, "@")
                }
            }
            Self::PositionalParameterCount => write!(f, "#"),
            Self::LastExitStatus => write!(f, "?"),
            Self::CurrentOptionFlags => write!(f, "-"),
            Self::ProcessId => write!(f, "$"),
            Self::LastBackgroundProcessId => write!(f, "!"),
            Self::ShellName => write!(f, "0"),
        }
    }
}

/// A parameter expression, used in a parameter expansion.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum ParameterExpr {
    /// A parameter, with optional indirection.
    Parameter {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
    },
    /// Conditionally use default values.
    UseDefaultValues {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// The type of test to perform.
        test_type: ParameterTestType,
        /// Default value to conditionally use.
        default_value: Option<String>,
    },
    /// Conditionally assign default values.
    AssignDefaultValues {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// The type of test to perform.
        test_type: ParameterTestType,
        /// Default value to conditionally assign.
        default_value: Option<String>,
    },
    /// Indicate error if null or unset.
    IndicateErrorIfNullOrUnset {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// The type of test to perform.
        test_type: ParameterTestType,
        /// Error message to conditionally yield.
        error_message: Option<String>,
    },
    /// Conditionally use an alternative value.
    UseAlternativeValue {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// The type of test to perform.
        test_type: ParameterTestType,
        /// Alternative value to conditionally use.
        alternative_value: Option<String>,
    },
    /// Compute the length of the given parameter.
    ParameterLength {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
    },
    /// Remove the smallest suffix from the given string matching the given pattern.
    RemoveSmallestSuffixPattern {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Remove the largest suffix from the given string matching the given pattern.
    RemoveLargestSuffixPattern {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Remove the smallest prefix from the given string matching the given pattern.
    RemoveSmallestPrefixPattern {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Remove the largest prefix from the given string matching the given pattern.
    RemoveLargestPrefixPattern {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Extract a substring from the given parameter.
    Substring {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Arithmetic expression that will be expanded to compute the offset
        /// at which the substring should be extracted.
        offset: ast::UnexpandedArithmeticExpr,
        /// Optionally provides an arithmetic expression that will be expanded
        /// to compute the length of substring to be extracted; if left
        /// unspecified, the remainder of the string will be extracted.
        length: Option<ast::UnexpandedArithmeticExpr>,
    },
    /// Transform the given parameter.
    Transform {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Type of transformation to apply.
        op: ParameterTransformOp,
    },
    /// Uppercase the first character of the given parameter.
    UppercaseFirstChar {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Uppercase the portion of the given parameter matching the given pattern.
    UppercasePattern {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Lowercase the first character of the given parameter.
    LowercaseFirstChar {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Lowercase the portion of the given parameter matching the given pattern.
    LowercasePattern {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Optionally provides a pattern to match.
        pattern: Option<String>,
    },
    /// Replace occurrences of the given pattern in the given parameter.
    ReplaceSubstring {
        /// The parameter.
        parameter: Parameter,
        /// Whether to treat the expanded parameter as an indirect
        /// reference, which should be subsequently dereferenced
        /// for the expansion.
        indirect: bool,
        /// Pattern to match.
        pattern: String,
        /// Replacement string.
        replacement: Option<String>,
        /// Kind of match to perform.
        match_kind: SubstringMatchKind,
    },
    /// Select variable names from the environment with a given prefix.
    VariableNames {
        /// The prefix to match.
        prefix: String,
        /// Whether to concatenate the results.
        concatenate: bool,
    },
    /// Select member keys from the named array.
    MemberKeys {
        /// Name of the array variable.
        variable_name: String,
        /// Whether to concatenate the results.
        concatenate: bool,
    },
}

/// Kind of substring match.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum SubstringMatchKind {
    /// Match the prefix of the string.
    Prefix,
    /// Match the suffix of the string.
    Suffix,
    /// Match the first occurrence in the string.
    FirstOccurrence,
    /// Match all instances in the string.
    Anywhere,
}

/// Kind of operation to apply to a parameter.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum ParameterTransformOp {
    /// Capitalizate initials.
    CapitalizeInitial,
    /// Expand escape sequences.
    ExpandEscapeSequences,
    /// Possibly quote with arrays expanded.
    PossiblyQuoteWithArraysExpanded {
        /// Whether or not to yield separate words.
        separate_words: bool,
    },
    /// Apply prompt expansion.
    PromptExpand,
    /// Quote the parameter.
    Quoted,
    /// Translate to a format usable in an assignment/declaration.
    ToAssignmentLogic,
    /// Translate to the parameter's attribute flags.
    ToAttributeFlags,
    /// Translate to lowercase.
    ToLowerCase,
    /// Translate to uppercase.
    ToUpperCase,
}

/// Represents a sub-word that is either a brace expression or some other word text.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum BraceExpressionOrText {
    /// A brace expression.
    Expr(BraceExpression),
    /// Other word text.
    Text(String),
}

/// Represents a brace expression to be expanded.
pub type BraceExpression = Vec<BraceExpressionMember>;

/// Member of a brace expression.
#[derive(Clone, Debug)]
#[cfg_attr(
    any(test, feature = "serde"),
    derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)
)]
pub enum BraceExpressionMember {
    /// An inclusive numerical sequence.
    NumberSequence {
        /// Start of the sequence.
        start: i64,
        /// Inclusive end of the sequence.
        end: i64,
        /// Increment value.
        increment: i64,
        /// Width to zero pad each member out to, set when either bound was
        /// written with a leading zero.
        zero_padded_width: Option<usize>,
    },
    /// An inclusive character sequence.
    CharSequence {
        /// Start of the sequence.
        start: char,
        /// Inclusive end of the sequence.
        end: char,
        /// Increment value.
        increment: i64,
    },
    /// Child text or expressions.
    Child(Vec<BraceExpressionOrText>),
}

/// Parse a word into its constituent pieces.
///
/// # Arguments
///
/// * `word` - The word to parse.
/// * `options` - The parser options to use.
pub fn parse(
    word: &str,
    options: &ParserOptions,
) -> Result<Vec<WordPieceWithSource>, error::WordParseError> {
    cacheable_parse(word, options)
}

#[cached::macros::cached(
    max_size = 64,
    key = "(String, ParserOptions)",
    convert = r#"{ (word.to_owned(), options.to_owned()) }"#
)]
fn cacheable_parse(
    word: &str,
    options: &ParserOptions,
) -> Result<Vec<WordPieceWithSource>, error::WordParseError> {
    tracing::debug!(target: "expansion", "Parsing word '{}'", word);

    let pieces = expansion_parser::unexpanded_word(word, options)
        .map_err(|err| error::WordParseError::Word(word.to_owned(), err.into()))?;

    tracing::debug!(target: "expansion", "Parsed word '{}' => {{{:?}}}", word, pieces);

    Ok(pieces)
}

/// Parse a heredoc body, treating `"` and `'` as literal characters. The same as
/// [`parse_double_quoted_text`] with [`DoubleQuotedTextKind::HereDoc`].
///
/// # Arguments
///
/// * `word` - The heredoc body to parse.
/// * `options` - The parser options to use.
pub fn parse_heredoc(
    word: &str,
    options: &ParserOptions,
) -> Result<Vec<WordPieceWithSource>, error::WordParseError> {
    parse_double_quoted_text(word, DoubleQuotedTextKind::HereDoc, options)
}

/// A kind of double-quoted text whose quotes are elsewhere.
///
/// See [`parse_double_quoted_text`]. In all of them only `$`, `` ` `` and `\` are
/// special and `'` is an ordinary character. They differ in what else a backslash
/// escapes, whether `"` is text, and whether `$'...'` and `$"..."` are quotes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DoubleQuotedTextKind {
    /// The body of a here document: a backslash escapes only `$`, `` ` `` and `\`, and
    /// `"`, `$'...'` and `$"..."` are text.
    HereDoc,
    /// A prompt string (`PS1` and its like): as a here document body, except that `\"`
    /// stands for `"` and a backslash and the newline after it yield nothing.
    Prompt,
    /// The word of a parameter expansion (`${param:-word}` and its like) within a here
    /// document body or a prompt: as a prompt, except that its own `"` are removed
    /// rather than being text, `\}` stands for `}`, and between a pair of its quotes a
    /// backslash escapes any character.
    WordInHereDocOrPrompt,
    /// The word of such a parameter expansion within double quotes
    /// (`"${param:-word}"`): as [`Self::WordInHereDocOrPrompt`], except that outside
    /// the word's own quotes `$'...'` is ANSI-C quoted text and `$"..."` a
    /// double-quoted string to translate.
    WordInDoubleQuotes,
}

/// The rules the grammar applies to a kind of double-quoted text; see
/// [`DoubleQuotedTextKind`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DoubleQuotedTextRules {
    /// Whether `\"` stands for `"`.
    escaped_quotes: bool,
    /// Whether a backslash and the newline after it yield nothing.
    line_continuations: bool,
    /// Whether an unescaped `"` is removed instead of being text, `\}` stands for `}`,
    /// and between a pair of quotes a backslash escapes any character.
    quotes_removed: bool,
    /// Whether, outside a pair of quotes, `$'...'` is ANSI-C quoted text and `$"..."`
    /// a double-quoted string to translate.
    dollar_quotes: bool,
}

impl DoubleQuotedTextKind {
    pub(crate) const fn rules(self) -> DoubleQuotedTextRules {
        match self {
            Self::HereDoc => DoubleQuotedTextRules {
                escaped_quotes: false,
                line_continuations: false,
                quotes_removed: false,
                dollar_quotes: false,
            },
            Self::Prompt => DoubleQuotedTextRules {
                escaped_quotes: true,
                line_continuations: true,
                quotes_removed: false,
                dollar_quotes: false,
            },
            Self::WordInHereDocOrPrompt => DoubleQuotedTextRules {
                escaped_quotes: true,
                line_continuations: true,
                quotes_removed: true,
                dollar_quotes: false,
            },
            Self::WordInDoubleQuotes => DoubleQuotedTextRules {
                escaped_quotes: true,
                line_continuations: true,
                quotes_removed: true,
                dollar_quotes: true,
            },
        }
    }
}

/// Parse double-quoted text that doesn't include the quotes enclosing it.
///
/// Such text is a here document body, a prompt, or the word of a parameter expansion
/// nested in either of those or in double quotes. The kind says how its backslashes
/// and quotes are read.
///
/// The pieces returned are of the kinds [`parse`] finds between a pair of double quotes.
///
/// # Arguments
///
/// * `text` - The text to parse.
/// * `kind` - The kind of text.
/// * `options` - The parser options to use.
pub fn parse_double_quoted_text(
    text: &str,
    kind: DoubleQuotedTextKind,
    options: &ParserOptions,
) -> Result<Vec<WordPieceWithSource>, error::WordParseError> {
    expansion_parser::unexpanded_double_quoted_text(text, options, &kind.rules())
        .map_err(|err| error::WordParseError::Word(text.to_owned(), err.into()))
}

impl DoubleQuotedTextKind {
    /// Quotes text so that [`parse_double_quoted_text`] reads it, as text of this kind,
    /// as exactly the text given: a backslash goes before each character that is
    /// special in text of this kind.
    ///
    /// # Arguments
    ///
    /// * `text` - The text to quote.
    pub fn quote(self, text: &str) -> String {
        let rules = self.rules();
        let mut quoted = String::with_capacity(text.len());
        for c in text.chars() {
            if matches!(c, '$' | '`' | '\\') || (c == '"' && rules.escaped_quotes) {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted
    }
}

/// Parse the given word into a parameter expression.
///
/// # Arguments
///
/// * `word` - The word to parse.
/// * `options` - The parser options to use.
pub fn parse_parameter(
    word: &str,
    options: &ParserOptions,
) -> Result<Parameter, error::WordParseError> {
    expansion_parser::parameter(word, options)
        .map_err(|err| error::WordParseError::Parameter(word.to_owned(), err.into()))
}

/// Parse brace expansion from a given word .
///
/// # Arguments
///
/// * `word` - The word to parse.
/// * `options` - The parser options to use.
pub fn parse_brace_expansions(
    word: &str,
    options: &ParserOptions,
) -> Result<Option<Vec<BraceExpressionOrText>>, error::WordParseError> {
    expansion_parser::brace_expansions(word, options)
        .map_err(|err| error::WordParseError::BraceExpansion(word.to_owned(), err.into()))
}

/// Parses a scalar assignment from a given word.
///
/// A parenthesized value is treated as scalar text.
///
/// # Arguments
///
/// * `word` - The word to parse.
/// * `options` - The parser options to use.
pub fn parse_scalar_assignment(
    word: &str,
    options: &ParserOptions,
) -> Result<ast::Assignment, error::WordParseError> {
    expansion_parser::name_equals_scalar_value(word, options)
        .map_err(|err| error::WordParseError::Word(word.to_owned(), err.into()))
}

/// Parses text such as `(a "$b" [k]=c)`, the value of an array assignment, and returns the words
/// in it as they're written. It's an error if the text is anything else.
///
/// Which of these have a key isn't decided here; see [`ast::AssignmentValue::Array`].
///
/// # Arguments
///
/// * `value` - The text, including its parentheses.
/// * `options` - The parser options to use.
pub fn parse_list(
    value: &str,
    options: &ParserOptions,
) -> Result<Vec<ast::Word>, error::WordParseError> {
    crate::parser::parse_list(value, options)
        .ok_or_else(|| error::WordParseError::CompoundAssignmentValue(value.to_owned()))
}

/// Splits text that starts with a subscript into what's between the brackets and what follows them.
///
/// The text is like the `[k]=v` in `a[k]=v` or `a=([k]=v)`. Returns `None` if it doesn't start with a
/// bracket, or if that's never closed.
///
/// The subscript ends at the `]` that pairs with the opening `[`. Brackets don't count if they're
/// quoted or in an expansion.
///
/// # Arguments
///
/// * `text` - The text.
/// * `options` - The parser options to use.
pub fn split_subscript<'a>(text: &'a str, options: &ParserOptions) -> Option<(&'a str, &'a str)> {
    let text = text.strip_prefix('[')?;
    if let Some(end) = simple_subscript_end(text) {
        let (subscript, rest) = text.split_at_checked(end)?;
        return Some((subscript, rest.strip_prefix(']')?));
    }
    let subscript = tokenizer::subscript_body(text, &options.tokenizer_options()).ok()?;
    let rest = text.strip_prefix(subscript)?.strip_prefix(']')?;
    Some((subscript, rest))
}

/// Returns where a subscript ends, given the text after its opening bracket, if it only has quoted
/// strings and expansions that are simple to skip. That's most of them, and spares starting a tokenizer.
///
/// Returns `None` for any other text, whether or not the subscript ends.
fn simple_subscript_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut in_double_quotes = false;
    let mut i = 0;
    loop {
        i = match bytes.get(i)? {
            b']' if !in_double_quotes => return Some(i),
            b'\\' | b'`' => return None,
            b'[' if !in_double_quotes => return None,
            b'\'' if !in_double_quotes => i + 2 + text.get(i + 1..)?.find('\'')?,
            b'"' => {
                in_double_quotes = !in_double_quotes;
                i + 1
            }
            b'$' => simple_expansion_end(bytes, i)?,
            _ => i + 1,
        };
    }
}

/// Returns where the expansion that starts with the `$` at an index ends, or for one without braces or
/// parentheses, an index within it. It's `None` unless it's like `$name`, `${name}`, or `$((1 + $name))`.
fn simple_expansion_end(bytes: &[u8], start: usize) -> Option<usize> {
    let is_in_name = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    match bytes.get(start + 1)? {
        b'{' => {
            let name = start + 2;
            let end = name
                + bytes
                    .get(name..)?
                    .iter()
                    .take_while(|b| is_in_name(b))
                    .count();
            (end > name && bytes.get(end) == Some(&b'}')).then_some(end + 1)
        }
        b'(' if bytes.get(start + 2) == Some(&b'(') => {
            let mut open_parens = 0;
            let mut i = start + 3;
            loop {
                match bytes.get(i)? {
                    b'(' => open_parens += 1,
                    b')' if open_parens > 0 => open_parens -= 1,
                    b')' => return (bytes.get(i + 1) == Some(&b')')).then_some(i + 2),
                    b'$' if bytes.get(i + 1).is_some_and(is_in_name) => (),
                    b' ' | b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'<' | b'>' | b'!' | b'?'
                    | b':' => (),
                    byte if is_in_name(byte) => (),
                    _ => return None,
                }
                i += 1;
            }
        }
        byte if is_in_name(byte) => Some(start + 1),
        _ => None,
    }
}

/// Parses the part of an array assignment before its `(`, i.e. a name and equals sign (e.g., `a=`,
/// `a+=` or `a[1]=`). Returns the name and whether the assignment appends, or `None` if the word
/// can't start an array assignment.
///
/// # Arguments
///
/// * `word` - The word to parse.
/// * `options` - The parser options to use.
pub(crate) fn parse_array_assignment_name(
    word: &str,
    options: &ParserOptions,
) -> Option<(ast::AssignmentName, bool)> {
    // Most words can be told apart by their end, without parsing them.
    word.ends_with('=')
        .then(|| expansion_parser::name_equals(word, options).ok())
        .flatten()
}

/// Parses one bound of a numeric brace sequence, e.g. `-007`, or its increment.
///
/// Returns `None` when the number does not fit in an `i64`, which lets the sequence
/// rule decline rather than panic on something like `{99999999999999999999..1}`.
///
/// The sign goes to the parser along with the digits, so `i64::MIN` is accepted even
/// though its digits alone are one past `i64::MAX`.
///
/// # Arguments
///
/// * `text` - The bound as it was written, sign included.
fn parse_sequence_bound(text: &str) -> Option<i64> {
    text.parse().ok()
}

/// Returns the width the members of a numeric brace sequence should be zero
/// padded out to, or `None` if they should be written as plain numbers.
///
/// A leading zero in either bound asks for padding, and the width is then the
/// longer of the two bounds as they were written, sign included. A lone `0` is
/// not a leading zero, and neither is a zero that follows a `+`.
///
/// # Arguments
///
/// * `start` - The start bound as it was written.
/// * `end` - The end bound as it was written.
fn zero_padded_width(start: &str, end: &str) -> Option<usize> {
    fn has_leading_zero(bound: &str) -> bool {
        let digits = bound.strip_prefix('-').unwrap_or(bound);
        digits.len() > 1 && digits.starts_with('0')
    }

    (has_leading_zero(start) || has_leading_zero(end)).then(|| start.len().max(end.len()))
}

peg::parser! {
    grammar expansion_parser(parser_options: &ParserOptions) for str {
        // Helper rule that enables pegviz to be used to visualize debug peg traces.
        rule traced<T>(e: rule<T>) -> T =
            &(input:$([_]*) {
                #[cfg(feature = "debug-tracing")]
                println!("[PEG_INPUT_START]\n{input}\n[PEG_TRACE_START]");
            })
            e:e()? {?
                #[cfg(feature = "debug-tracing")]
                println!("[PEG_TRACE_STOP]");
                e.ok_or("")
            }

        pub(crate) rule unexpanded_word() -> Vec<WordPieceWithSource> = traced(<word(<![_]>)>)

        rule word<T>(stop_condition: rule<T>) -> Vec<WordPieceWithSource> =
            tilde:tilde_expr_prefix_with_source()? pieces:word_piece_with_source(<stop_condition()>)* {
                let mut all_pieces = Vec::new();
                if let Some(tilde) = tilde {
                    all_pieces.push(tilde);
                }
                all_pieces.extend(pieces);
                all_pieces
            }

        // Takes a word as input.
        pub(crate) rule brace_expansions() -> Option<Vec<BraceExpressionOrText>> =
            pieces:(brace_expansion_piece(<![_]>)+) { Some(pieces) } /
            [_]* { None }

        // Returns either a complete brace expression (without any prefix or suffix), or a
        // non-brace-expression string.
        rule brace_expansion_piece<T>(stop_condition: rule<T>) -> BraceExpressionOrText =
            expr:brace_expr() {
                BraceExpressionOrText::Expr(expr)
            } /
            text:$(non_brace_expr_text(<stop_condition()>)+) { BraceExpressionOrText::Text(text.to_owned()) }

        // Parses text that is not considered to contain a brace expression.
        rule non_brace_expr_text<T>(stop_condition: rule<T>) -> () =
            !"{" word_piece(<['{'] {} / stop_condition() {}>) {} /
            !brace_expr() !stop_condition() "{" {}

        // Parses a complete brace expression, with no prefix or suffix.
        // Cached: each `{` is tried both as the start of a brace expression and as plain text,
        // and every attempt re-parses the rest of the word, so a run of unterminated `{`
        // would otherwise take time exponential in its length.
        #[cache]
        pub(crate) rule brace_expr() -> BraceExpression =
            "{" inner:brace_expr_inner() "}" { inner }

        // Parses the text inside a complete brace expression; basically the complete brace
        // expression without the opening and closing brace characters.
        pub(crate) rule brace_expr_inner() -> BraceExpression =
            brace_text_list_expr() /
            seq:brace_sequence_expr() { vec![seq] }

        // Parses a list of brace expression members, including the separating commas; does
        // not include the opening and closing braces.
        pub(crate) rule brace_text_list_expr() -> BraceExpression =
            brace_text_list_member() **<2,> ","

        // Parses an element that can occur in a brace expression member list, not including the
        // terminating comma or closing brace.
        pub(crate) rule brace_text_list_member() -> BraceExpressionMember =
            // Matches an empty-string member, without consuming the comma or closing brace that terminates it.
            &[',' | '}'] { BraceExpressionMember::Child(vec![BraceExpressionOrText::Text(String::new())]) } /
            // Matches a nested string that may include some combination of concatenated textual strings
            // and brace expressions.
            child_pieces:(brace_expansion_piece(<[',' | '}']>)+) {
                BraceExpressionMember::Child(child_pieces)
            }

        // As in bash 5.3, a sequence with an increment of `i64::MIN` is left as text,
        // whichever way it goes: its magnitude can't be taken without overflowing.
        pub(crate) rule brace_sequence_expr() -> BraceExpressionMember =
            start:sequence_bound() ".." end:sequence_bound() increment:(".." n:number() { n })? {?
                if increment == Some(i64::MIN) {
                    Err("increment out of range")
                } else {
                    Ok(BraceExpressionMember::NumberSequence {
                        start: start.0,
                        end: end.0,
                        increment: increment.unwrap_or(1),
                        zero_padded_width: zero_padded_width(start.1, end.1),
                    })
                }
            } /
            start:character() ".." end:character() increment:(".." n:number() { n })? {?
                if increment == Some(i64::MIN) {
                    Err("increment out of range")
                } else {
                    Ok(BraceExpressionMember::CharSequence { start, end, increment: increment.unwrap_or(1) })
                }
            }

        // A bound of a numeric sequence, kept alongside the text it was written as.
        // Whether the members come out zero padded is decided by that text and not
        // by the value, so `{01..3}` and `{1..3}` have to stay distinguishable.
        rule sequence_bound() -> (i64, &'input str) = text:$(number_sign()? ['0'..='9']+) {?
            parse_sequence_bound(text).map(|n| (n, text)).ok_or("number out of range")
        }

        // The increment of a brace sequence. One that does not fit in an `i64` makes
        // the sequence rule decline, so the expression is left as text, as bash does.
        rule number() -> i64 = text:$(number_sign()? ['0'..='9']+) {?
            parse_sequence_bound(text).ok_or("number out of range")
        }

        rule number_sign() -> i64 =
            ['-'] { -1 } /
            ['+'] { 1 }

        rule character() -> char = ['a'..='z' | 'A'..='Z']

        pub(crate) rule is_arithmetic_word() =
            arithmetic_word(<![_]>)

        // N.B. We don't bother returning the word pieces, as all users of this rule
        // only try to extract the consumed input string and not the parse result.
        rule arithmetic_word<T>(stop_condition: rule<T>) =
            arithmetic_word_piece(<stop_condition()>)* {}

        pub(crate) rule is_arithmetic_word_piece() =
            arithmetic_word_piece(<![_]>)

        // This rule matches an individual "piece" of an arithmetic expression. It needs to handle
        // matching nested parenthesized expressions as well. We stop consuming the input when
        // we reach the provided stop condition, which typically denotes the end of the containing
        // arithmetic expression.
        rule arithmetic_word_piece<T>(stop_condition: rule<T>) =
            // This branch matches a parenthesized piece; we consume the opening parenthesis and
            // delegate the rest to a helper rule. We don't worry about the stop condition passed
            // into us, because if we see an opening parenthesis then we *must* find its closing
            // partner.
            "(" arithmetic_word_plus_right_paren() {} /
            // An array subscript may contain the stop condition. Other brackets are left
            // as text, so malformed arithmetic doesn't fall back to command substitution.
            array_element_name() {} /
            // This branch matches any standard piece of a word, stopping as soon as we reach
            // either the overall stop condition *OR* an opening parenthesis. We add this latter
            // condition to ensure that *we* handle matching parentheses.
            !"(" word_piece(<param_rule_or_open_paren(<stop_condition()>)>) {}

        // This is a helper rule that matches either the provided stop condition or an opening parenthesis.
        rule param_rule_or_open_paren<T>(stop_condition: rule<T>) -> () =
            stop_condition() {} /
            "(" {}

        // This rule matches an arithmetic word followed by a right parenthesis. It must consume the right parenthesis.
        rule arithmetic_word_plus_right_paren() =
            arithmetic_word(<[')']>) ")"

        rule word_piece_with_source<T>(stop_condition: rule<T>) -> WordPieceWithSource =
            start_index:position!() piece:word_piece(<stop_condition()>) end_index:position!() {
                WordPieceWithSource { piece, start_index, end_index }
            }

        rule word_piece<T>(stop_condition: rule<T>) -> WordPiece =
            // Rules that match quoted text.
            s:double_quoted_sequence() { WordPiece::DoubleQuotedSequence(s) } /
            s:single_quoted_literal_text() { WordPiece::SingleQuotedText(s.to_owned()) } /
            s:ansi_c_quoted_text() { WordPiece::AnsiCQuotedText(s.to_owned()) } /
            s:gettext_double_quoted_sequence() { WordPiece::GettextDoubleQuotedSequence(s) } /
            // Rules that match pieces starting with a dollar sign ('$').
            dollar_sign_word_piece() /
            // Rules that match unquoted text that doesn't start with an unescaped dollar sign.
            normal_escape_sequence() /
            // Allow tilde expression to be matched as a word piece (for tilde-after-colon expansion)
            enabled_tilde_expr_after_colon() /
            // Finally, match unquoted literal text.
            unquoted_literal_text(<stop_condition()>)

        rule dollar_sign_word_piece() -> WordPiece =
            arithmetic_expansion() /
            legacy_arithmetic_expansion() /
            command_substitution() /
            parameter_expansion()

        rule double_quoted_word_piece() -> WordPiece =
            arithmetic_expansion() /
            legacy_arithmetic_expansion() /
            command_substitution() /
            parameter_expansion() /
            double_quoted_escape_sequence() /
            double_quoted_text()

        rule double_quoted_sequence() -> Vec<WordPieceWithSource> =
            "\"" i:double_quoted_sequence_inner()* "\"" { i }

        rule gettext_double_quoted_sequence() -> Vec<WordPieceWithSource> =
            "$\"" i:double_quoted_sequence_inner()* "\"" { i }

        rule double_quoted_sequence_inner() -> WordPieceWithSource =
            start_index:position!() piece:double_quoted_word_piece() end_index:position!() {
                WordPieceWithSource {
                    piece,
                    start_index,
                    end_index
                }
            }

        rule single_quoted_literal_text() -> &'input str =
            "\'" inner:$([^'\'']*) "\'" { inner }

        rule ansi_c_quoted_text() -> &'input str =
            r"$'" inner:$((r"\\" / r"\'" / [^'\''])*) r"'" { inner }

        rule unquoted_literal_text<T>(stop_condition: rule<T>) -> WordPiece =
            s:$(unquoted_literal_text_piece(<stop_condition()>)+) { WordPiece::Text(s.to_owned()) }

        rule unquoted_literal_text_piece<T>(stop_condition: rule<T>) =
            !stop_condition() !normal_escape_sequence() !enabled_tilde_expr_after_colon() [^'\'' | '\"' | '$' | '`'] {}

        rule enabled_tilde_expr_after_colon() -> WordPiece =
            tilde_exprs_after_colon_enabled() last_char_is_colon() piece:tilde_expression_piece() { piece }

        // An escaped colon doesn't count.
        rule last_char_is_colon() = #{|input, pos| {
            let escaped = input.as_bytes()[..pos].strip_suffix(b":").map(|before| {
                before.iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1
            });
            if escaped == Some(false) {
                peg::RuleResult::Matched(pos, ())
            } else {
                peg::RuleResult::Failed
            }
        }}

        rule double_quoted_text() -> WordPiece =
            s:double_quote_body_text() { WordPiece::Text(s.to_owned()) }

        rule double_quote_body_text() -> &'input str =
            $((!double_quoted_escape_sequence() !dollar_sign_word_piece() !expansion_opener() [^'\"'])+)

        // Double-quoted text that doesn't include the quotes enclosing it (a heredoc body, a
        // prompt, a word nested in a parameter expansion that is itself double-quoted).
        pub(crate) rule unexpanded_double_quoted_text(o: &DoubleQuotedTextRules) -> Vec<WordPieceWithSource> =
            runs:quoted_text_run(o)* ![_] { runs.into_iter().flatten().collect() }

        // Either the text between a pair of quotes that are themselves removed, or one piece.
        // (A pair left open runs to the end of the text.)
        rule quoted_text_run(o: &DoubleQuotedTextRules) -> Vec<WordPieceWithSource> =
            quotes_removed(o) "\"" pieces:quoted_text_piece_with_source(o, true)* "\""? {
                pieces.into_iter().flatten().collect()
            } /
            piece:quoted_text_piece_with_source(o, false) { piece.into_iter().collect() }

        rule quoted_text_piece_with_source(o: &DoubleQuotedTextRules, between_quotes: bool) -> Option<WordPieceWithSource> =
            start_index:position!() piece:quoted_text_piece(o, between_quotes) end_index:position!() {
                piece.map(|piece| WordPieceWithSource { piece, start_index, end_index })
            }

        // Yields `None` for text that is consumed without contributing a piece.
        rule quoted_text_piece(o: &DoubleQuotedTextRules, between_quotes: bool) -> Option<WordPiece> =
            line_continuation(o) { None } /
            piece:arithmetic_expansion() { Some(piece) } /
            piece:legacy_arithmetic_expansion() { Some(piece) } /
            piece:command_substitution() { Some(piece) } /
            piece:quoted_text_dollar_quoted(o, between_quotes) { Some(piece) } /
            piece:parameter_expansion() { Some(piece) } /
            piece:quoted_text_escape_sequence(o, between_quotes) { Some(piece) } /
            piece:quoted_text_literal(o, between_quotes) { Some(piece) }

        rule quoted_text_escape_sequence(o: &DoubleQuotedTextRules, between_quotes: bool) -> WordPiece =
            s:$("\\" ['$' | '`' | '\\']) { WordPiece::EscapeSequence(s.to_owned()) } /
            escaped_quotes(o) s:$("\\\"") { WordPiece::EscapeSequence(s.to_owned()) } /
            quotes_removed(o) s:$("\\}") { WordPiece::EscapeSequence(s.to_owned()) } /
            s:$("\\" [_]) {? if between_quotes { Ok(WordPiece::EscapeSequence(s.to_owned())) } else { Err("escape between quotes") } }

        rule quoted_text_dollar_quoted(o: &DoubleQuotedTextRules, between_quotes: bool) -> WordPiece =
            dollar_quotes(o, between_quotes) s:ansi_c_quoted_text() { WordPiece::AnsiCQuotedText(s.to_owned()) } /
            dollar_quotes(o, between_quotes) s:gettext_double_quoted_sequence() { WordPiece::GettextDoubleQuotedSequence(s) }

        rule quoted_text_literal(o: &DoubleQuotedTextRules, between_quotes: bool) -> WordPiece =
            s:$((!quoted_text_special(o, between_quotes) [^'`'])+) { WordPiece::Text(s.to_owned()) }

        // What ends a run of literal text.
        rule quoted_text_special(o: &DoubleQuotedTextRules, between_quotes: bool) =
            line_continuation(o) {} /
            quoted_text_escape_sequence(o, between_quotes) {} /
            quoted_text_dollar_quoted(o, between_quotes) {} /
            dollar_sign_word_piece() {} /
            expansion_opener() {} /
            quotes_removed(o) "\"" {}

        rule line_continuation(o: &DoubleQuotedTextRules) =
            line_continuations(o) "\\\n"

        rule line_continuations(o: &DoubleQuotedTextRules) =
            &[_] {? if o.line_continuations { Ok(()) } else { Err("no line continuations") } }

        rule escaped_quotes(o: &DoubleQuotedTextRules) =
            &[_] {? if o.escaped_quotes { Ok(()) } else { Err("no escaped quotes") } }

        rule quotes_removed(o: &DoubleQuotedTextRules) =
            &[_] {? if o.quotes_removed { Ok(()) } else { Err("quotes are text") } }

        rule dollar_quotes(o: &DoubleQuotedTextRules, between_quotes: bool) =
            &[_] {? if o.dollar_quotes && !between_quotes { Ok(()) } else { Err("no dollar quotes") } }

        rule normal_escape_sequence() -> WordPiece =
            s:$("\\" [c]) { WordPiece::EscapeSequence(s.to_owned()) }

        rule double_quoted_escape_sequence() -> WordPiece =
            s:$("\\" ['$' | '`' | '\"' | '\\']) { WordPiece::EscapeSequence(s.to_owned()) }

        rule tilde_expr_prefix_with_source() -> WordPieceWithSource =
            start_index:position!() piece:tilde_expr_prefix() end_index:position!() {
                WordPieceWithSource {
                    piece,
                    start_index,
                    end_index
                }
            }

        rule tilde_expr_prefix() -> WordPiece =
            tilde_exprs_at_word_start_enabled() piece:tilde_expression_piece() { piece }

        rule tilde_expr_after_colon() -> WordPiece =
            tilde_exprs_after_colon_enabled() piece:tilde_expression_piece() { piece }

        rule tilde_expression_piece() -> WordPiece =
            "~" expr:tilde_expression() { WordPiece::TildeExpansion(expr) }

        rule tilde_expression() -> TildeExpr =
            &tilde_terminator() { TildeExpr::Home } /
            "+" &tilde_terminator() { TildeExpr::WorkingDir } /
            // N.B. A run of digits need not fit in a `usize`; decline the rule
            // when it does not, so the word falls through to being treated as a
            // (non-existent) user name instead of panicking the parser.
            plus:("+"?) n:$(['0'..='9']*) &tilde_terminator() {? n.parse().map_or(Err("dir stack index out of range"), |n| Ok(TildeExpr::NthDirFromTopOfDirStack { n, plus_used: plus.is_some() })) } /
            "-" &tilde_terminator() { TildeExpr::OldWorkingDir } /
            "-" n:$(['0'..='9']*) &tilde_terminator() {? n.parse().map_or(Err("dir stack index out of range"), |n| Ok(TildeExpr::NthDirFromBottomOfDirStack { n })) } /
            user:$(portable_filename_char()*) &tilde_terminator() { TildeExpr::UserHome(user.to_owned()) }

        rule tilde_terminator() = ['/' | ':' | ';' | '}'] / ![_]

        rule portable_filename_char() = ['A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-']

        // TODO(parser): Deal with fact that there may be a quoted word or escaped closing brace chars.
        // TODO(parser): Improve on how we handle a '$' not followed by a valid variable name or parameter.
        // Cached: each `${...}` can match any of ~20 parameter expression forms, and a failure
        // within one (e.g., an unterminated `$(`) would otherwise be re-discovered by every form
        // at every enclosing level, taking time exponential in the nesting depth.
        #[cache]
        rule parameter_expansion() -> WordPiece =
            "${" e:parameter_expression() "}" {
                WordPiece::ParameterExpansion(e)
            } /
            "$" parameter:unbraced_parameter() {
                WordPiece::ParameterExpansion(ParameterExpr::Parameter { parameter, indirect: false })
            } /
            !expansion_opener() "$" !['\''] {
                WordPiece::Text("$".to_owned())
            }

        // As in bash, these always start an expansion, whose end the tokenizer finds (so it
        // always does, in a word the tokenizer accepted). If none parses, the text is malformed
        // (e.g., unterminated, or nested too deeply), so its `$` mustn't be taken as literal text.
        // TODO(expansion): #540: the same holds for `${`, which is still taken as text.
        rule expansion_opener() = "$" ['(' | '[']

        rule parameter_expression() -> ParameterExpr =
            indirect:parameter_indirection() parameter:parameter() test_type:parameter_test_type() "-" default_value:parameter_expression_word()? {
                ParameterExpr::UseDefaultValues { parameter, indirect, test_type, default_value }
            } /
            indirect:parameter_indirection() parameter:parameter() test_type:parameter_test_type() "=" default_value:parameter_expression_word()? {
                ParameterExpr::AssignDefaultValues { parameter, indirect, test_type, default_value }
            } /
            indirect:parameter_indirection() parameter:parameter() test_type:parameter_test_type() "?" error_message:parameter_expression_word()? {
                ParameterExpr::IndicateErrorIfNullOrUnset { parameter, indirect, test_type, error_message }
            } /
            indirect:parameter_indirection() parameter:parameter() test_type:parameter_test_type() "+" alternative_value:parameter_expression_word()? {
                ParameterExpr::UseAlternativeValue { parameter, indirect, test_type, alternative_value }
            } /
            "#" parameter:parameter() {
                ParameterExpr::ParameterLength { parameter, indirect: false }
            } /
            indirect:parameter_indirection() parameter:parameter() "%%" pattern:parameter_expression_word()? {
                ParameterExpr::RemoveLargestSuffixPattern { parameter, indirect, pattern }
            } /
            indirect:parameter_indirection() parameter:parameter() "%" pattern:parameter_expression_word()? {
                ParameterExpr::RemoveSmallestSuffixPattern { parameter, indirect, pattern }
            } /
            indirect:parameter_indirection() parameter:parameter() "##" pattern:parameter_expression_word()? {
                ParameterExpr::RemoveLargestPrefixPattern { parameter, indirect, pattern }
            } /
            indirect:parameter_indirection() parameter:parameter() "#" pattern:parameter_expression_word()? {
                ParameterExpr::RemoveSmallestPrefixPattern { parameter, indirect, pattern }
            } /
            // N.B. The following case is for non-sh extensions.
            non_posix_extensions_enabled() e:non_posix_parameter_expression() { e } /
            indirect:parameter_indirection() parameter:parameter() {
                ParameterExpr::Parameter { parameter, indirect }
            }

        rule parameter_test_type() -> ParameterTestType =
            colon:":"? {
                if colon.is_some() {
                    ParameterTestType::UnsetOrNull
                } else {
                    ParameterTestType::Unset
                }
            }

        rule non_posix_parameter_expression() -> ParameterExpr =
            "!" variable_name:variable_name() "[*]" {
                ParameterExpr::MemberKeys { variable_name: variable_name.to_owned(), concatenate: true }
            } /
            "!" variable_name:variable_name() "[@]" {
                ParameterExpr::MemberKeys { variable_name: variable_name.to_owned(), concatenate: false }
            } /
            indirect:parameter_indirection() parameter:parameter() ":" offset:substring_offset() length:(":" l:substring_length() { l })? {
                ParameterExpr::Substring { parameter, indirect, offset, length }
            } /
            indirect:parameter_indirection() parameter:parameter() "@" op:non_posix_parameter_transformation_op() {
                ParameterExpr::Transform { parameter, indirect, op }
            } /
            "!" prefix:variable_name() "*" {
                ParameterExpr::VariableNames { prefix: prefix.to_owned(), concatenate: true }
            } /
            "!" prefix:variable_name() "@" {
                ParameterExpr::VariableNames { prefix: prefix.to_owned(), concatenate: false }
            } /
            indirect:parameter_indirection() parameter:parameter() "/#" pattern:parameter_search_pattern() replacement:parameter_replacement_str()? {
                ParameterExpr::ReplaceSubstring { parameter, indirect, pattern, replacement, match_kind: SubstringMatchKind::Prefix }
            } /
            indirect:parameter_indirection() parameter:parameter() "/%" pattern:parameter_search_pattern() replacement:parameter_replacement_str()? {
                ParameterExpr::ReplaceSubstring { parameter, indirect, pattern, replacement, match_kind: SubstringMatchKind::Suffix }
            } /
            indirect:parameter_indirection() parameter:parameter() "//" pattern:parameter_search_pattern_for_all() replacement:parameter_replacement_str()? {
                ParameterExpr::ReplaceSubstring { parameter, indirect, pattern, replacement, match_kind: SubstringMatchKind::Anywhere }
            } /
            indirect:parameter_indirection() parameter:parameter() "/" pattern:parameter_search_pattern() replacement:parameter_replacement_str()? {
                ParameterExpr::ReplaceSubstring { parameter, indirect, pattern, replacement, match_kind: SubstringMatchKind::FirstOccurrence }
            } /
            indirect:parameter_indirection() parameter:parameter() "^^" pattern:parameter_expression_word()? {
                ParameterExpr::UppercasePattern { parameter, indirect, pattern }
            } /
            indirect:parameter_indirection() parameter:parameter() "^" pattern:parameter_expression_word()? {
                ParameterExpr::UppercaseFirstChar { parameter, indirect, pattern }
            } /
            indirect:parameter_indirection() parameter:parameter() ",," pattern:parameter_expression_word()? {
                ParameterExpr::LowercasePattern { parameter, indirect, pattern }
            } /
            indirect:parameter_indirection() parameter:parameter() "," pattern:parameter_expression_word()? {
                ParameterExpr::LowercaseFirstChar { parameter, indirect, pattern }
            }

        rule parameter_indirection() -> bool =
            non_posix_extensions_enabled() "!" { true } /
            { false }

        rule non_posix_parameter_transformation_op() -> ParameterTransformOp =
            "U" { ParameterTransformOp::ToUpperCase } /
            "u" { ParameterTransformOp::CapitalizeInitial } /
            "L" { ParameterTransformOp::ToLowerCase } /
            "Q" { ParameterTransformOp::Quoted } /
            "E" { ParameterTransformOp::ExpandEscapeSequences } /
            "P" { ParameterTransformOp::PromptExpand } /
            "A" { ParameterTransformOp::ToAssignmentLogic } /
            "K" { ParameterTransformOp::PossiblyQuoteWithArraysExpanded { separate_words: false } } /
            "a" { ParameterTransformOp::ToAttributeFlags } /
            "k" { ParameterTransformOp::PossiblyQuoteWithArraysExpanded { separate_words: true } }


        rule unbraced_parameter() -> Parameter =
            p:unbraced_positional_parameter() { Parameter::Positional(p) } /
            p:special_parameter() { Parameter::Special(p) } /
            p:variable_name() { Parameter::Named(p.to_owned()) }

        // N.B. The indexing syntax is not a standard sh-ism.
        pub(crate) rule parameter() -> Parameter =
            p:positional_parameter() { Parameter::Positional(p) } /
            p:special_parameter() { Parameter::Special(p) } /
            non_posix_extensions_enabled() p:variable_name() "[@]" { Parameter::NamedWithAllIndices { name: p.to_owned(), concatenate: false } } /
            non_posix_extensions_enabled() p:variable_name() "[*]" { Parameter::NamedWithAllIndices { name: p.to_owned(), concatenate: true } } /
            non_posix_extensions_enabled() p:variable_name() index:subscript() {?
                Ok(Parameter::NamedWithIndex { name: p.to_owned(), index: index.to_owned() })
            } /
            p:variable_name() { Parameter::Named(p.to_owned()) }

        rule positional_parameter() -> u32 =
            n:$(['1'..='9'](['0'..='9']*)) {? n.parse().or(Err("u32")) }
        rule unbraced_positional_parameter() -> u32 =
            n:$(['1'..='9']) {? n.parse().or(Err("u32")) }

        rule special_parameter() -> SpecialParameter =
            "@" { SpecialParameter::AllPositionalParameters { concatenate: false } } /
            "*" { SpecialParameter::AllPositionalParameters { concatenate: true } } /
            "#" { SpecialParameter::PositionalParameterCount } /
            "?" { SpecialParameter::LastExitStatus } /
            "-" { SpecialParameter::CurrentOptionFlags } /
            "$" { SpecialParameter::ProcessId } /
            "!" { SpecialParameter::LastBackgroundProcessId } /
            "0" { SpecialParameter::ShellName }

        rule variable_name() -> &'input str =
            $(!['0'..='9'] ['_' | '0'..='9' | 'a'..='z' | 'A'..='Z']+)

        pub(crate) rule command_substitution() -> WordPiece =
            "$(" c:command_substitution_body() ")" { WordPiece::CommandSubstitution(c.to_owned()) } /
            "`" c:backquoted_command() "`" { WordPiece::BackquotedCommandSubstitution(c) }

        // The tokenizer already has the logic to find where the command ends (e.g., skipping
        // over here-doc bodies), so we leverage it here. `pos` and `body.len()` are both
        // byte offsets.
        rule command_substitution_body() -> &'input str = #{|input, pos| {
            let rest = input.split_at(pos).1;
            match crate::tokenizer::command_substitution_body(rest, &parser_options.tokenizer_options()) {
                Ok(body) => peg::RuleResult::Matched(pos + body.len(), body),
                Err(_) => peg::RuleResult::Failed,
            }
        }}

        rule backquoted_command() -> String =
            chars:(backquoted_char()*) {
                let mut command: String = chars.into_iter().collect();
                // TODO(tokenizer): A backslash ending the input is reported as an unterminated
                // escape, where bash takes it literally; escape it so it stays literal.
                if command.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1 {
                    command.push('\\');
                }
                command
            }

        // As in bash, a backslash is removed only before `$`, `` ` ``, or `\`. (The tokenizer
        // already removed line continuations.)
        rule backquoted_char() -> &'input str =
            "\\" s:$(['$' | '`' | '\\']) { s } /
            s:$([^'`']) { s }

        // Cached: literal text ends where an expansion starts, so the expansion after it is parsed
        // both to end the text and for its own sake. An unterminated one is also parsed again by
        // whatever encloses it. Expansions nested in one another, with strings, `${...}` or
        // subscripts between them, would otherwise take time exponential in their depth. (The check in
        // front keeps the cache from being consulted at every character of ordinary text.)
        rule arithmetic_expansion() -> WordPiece =
            &"$((" piece:cached_arithmetic_expansion() { piece }

        #[cache]
        rule cached_arithmetic_expansion() -> WordPiece =
            "$((" e:$(arithmetic_word(<"))">)) "))" { WordPiece::ArithmeticExpression(ast::UnexpandedArithmeticExpr { value: e.to_owned() } ) }

        rule legacy_arithmetic_expansion() -> WordPiece =
            "$[" e:legacy_arithmetic_expansion_body() "]" { WordPiece::ArithmeticExpression(ast::UnexpandedArithmeticExpr { value: e.to_owned() } ) }

        // Reuse the tokenizer's iterative bracket counting rather than recursively parsing
        // each bracket in the expression. As with command substitutions, preserve the source.
        rule legacy_arithmetic_expansion_body() -> &'input str = #{|input, pos| {
            let rest = input.split_at(pos).1;
            match crate::tokenizer::legacy_arithmetic_expansion_body(rest, &parser_options.tokenizer_options()) {
                Ok(body) => peg::RuleResult::Matched(pos + body.len(), body),
                Err(_) => peg::RuleResult::Failed,
            }
        }}

        rule substring_offset() -> ast::UnexpandedArithmeticExpr =
            s:$(substring_offset_text()) { ast::UnexpandedArithmeticExpr { value: s.to_owned() } }

        // As in bash, the offset ends at the first `:` that doesn't belong to a conditional
        // expression (`cond ? a : b`) in it.
        rule substring_offset_text() =
            arithmetic_word(<['?' | ':' | '}']>) ("?" substring_offset_text() (":" substring_offset_text())?)?

        // The length is all of the rest. (A `:` it holds can only be a conditional expression's, or
        // an error for the arithmetic parser to report.)
        rule substring_length() -> ast::UnexpandedArithmeticExpr =
            s:$(arithmetic_word(<['}']>)) { ast::UnexpandedArithmeticExpr { value: s.to_owned() } }

        rule parameter_replacement_str() -> String =
            "/" s:$(word(<['}']>)) { s.to_owned() }

        rule parameter_search_pattern() -> String =
            s:$(word(<['}' | '/']>)) { s.to_owned() }

        // As in bash, a `/` right after the `//` operator doesn't end the pattern; it's the
        // pattern's first character. (After `/#` and `/%`, it does end it.)
        rule parameter_search_pattern_for_all() -> String =
            s:$("/"? word(<['}' | '/']>)) { s.to_owned() }

        rule parameter_expression_word() -> String =
            s:$(word(<['}']>)) { s.to_owned() }

        rule extglob_enabled() -> () =
            &[_] {? if parser_options.enable_extended_globbing { Ok(()) } else { Err("no extglob") } }

        rule non_posix_extensions_enabled() -> () =
            &[_] {? if !parser_options.sh_mode { Ok(()) } else { Err("posix") } }

        rule tilde_exprs_at_word_start_enabled() -> () =
            &[_] {? if parser_options.tilde_expansion_at_word_start { Ok(()) } else { Err("no tilde expansion at word start") } }

        rule tilde_exprs_after_colon_enabled() -> () =
            &[_] {? if parser_options.tilde_expansion_after_colon { Ok(()) } else { Err("no tilde expansion after colon") } }

        // Assignment rules.

        pub(crate) rule name_equals_scalar_value() -> ast::Assignment =
            nae:name_equals() value:assigned_scalar_value() {
                let (name, append) = nae;
                ast::Assignment { name, value, append, loc: SourceSpan::default() }
            }

        pub(crate) rule name_equals() -> (ast::AssignmentName, bool) =
            name:assignment_name() append:("+"?) "=" {
                (name, append.is_some())
            }

        rule assignment_name() -> ast::AssignmentName =
            aen:array_element_name() {
                let (name, index) = aen;
                ast::AssignmentName::ArrayElementName(name.to_owned(), index.to_owned())
            } /
            name:assigned_scalar_name() {
                ast::AssignmentName::VariableName(name.to_owned())
            }

        rule array_element_name() -> (&'input str, &'input str) =
            name:assigned_scalar_name() subscript:subscript() { (name, subscript) }

        // An array's subscript, with its brackets. Yields what's between them.
        rule subscript() -> &'input str = #{|input, pos| {
            let rest = input.split_at(pos).1;
            match split_subscript(rest, parser_options) {
                Some((subscript, rest)) => {
                    peg::RuleResult::Matched(input.len() - rest.len(), subscript)
                }
                None => peg::RuleResult::Failed,
            }
        }}

        rule assigned_scalar_name() -> &'input str =
            $(alpha_or_underscore() non_first_variable_char()*)

        rule non_first_variable_char() -> () =
            ['_' | '0'..='9' | 'a'..='z' | 'A'..='Z'] {}

        rule alpha_or_underscore() -> () =
            ['_' | 'a'..='z' | 'A'..='Z'] {}

        rule assigned_scalar_value() -> ast::AssignmentValue =
            v:$([_]*) { ast::AssignmentValue::Scalar(ast::Word::from(v.to_owned())) }
    }
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use anyhow::Result;
    use insta::assert_ron_snapshot;
    use pretty_assertions::assert_matches;

    #[derive(serde::Serialize, serde::Deserialize)]
    struct ParseTestResults<'a> {
        input: &'a str,
        result: Vec<WordPieceWithSource>,
    }

    fn test_parse(word: &str) -> Result<ParseTestResults<'_>> {
        let parsed = super::parse(word, &ParserOptions::default())?;
        Ok(ParseTestResults {
            input: word,
            result: parsed,
        })
    }

    #[test]
    fn parse_ansi_c_quoted_text() -> Result<()> {
        assert_ron_snapshot!(test_parse(r"$'hi\nthere\t'")?);
        Ok(())
    }

    #[test]
    fn parse_ansi_c_quoted_escape_seq() -> Result<()> {
        assert_ron_snapshot!(test_parse(r"$'\\'")?);
        Ok(())
    }

    #[test]
    fn parse_tilde_with_out_of_range_dir_stack_index() -> Result<()> {
        // Regression: the dir-stack index was unwrapped, so a run of digits too
        // large for a `usize` panicked the parser. It should fall through to
        // being treated as a user name, which is what bash does with it.
        // `~N` and `~-N` fall through to a user name; `~+N` cannot, because '+'
        // is not a valid user-name character, so it stays literal text. Both
        // match what bash does with an out-of-range index.
        let parsed = super::parse("~99999999999999999999", &ParserOptions::default())?;
        assert_eq!(parsed.len(), 1);
        assert_matches!(
            parsed[0].piece,
            WordPiece::TildeExpansion(TildeExpr::UserHome(_))
        );

        let parsed = super::parse("~-99999999999999999999", &ParserOptions::default())?;
        assert_eq!(parsed.len(), 1);
        assert_matches!(
            parsed[0].piece,
            WordPiece::TildeExpansion(TildeExpr::UserHome(_))
        );

        let parsed = super::parse("~+99999999999999999999", &ParserOptions::default())?;
        assert_eq!(parsed.len(), 1);
        assert_matches!(parsed[0].piece, WordPiece::Text(_));

        Ok(())
    }

    #[test]
    fn parse_tilde_with_in_range_dir_stack_index() -> Result<()> {
        let parsed = super::parse("~+2", &ParserOptions::default())?;
        assert_eq!(parsed.len(), 1);
        assert_matches!(
            parsed[0].piece,
            WordPiece::TildeExpansion(TildeExpr::NthDirFromTopOfDirStack { n: 2, .. })
        );

        Ok(())
    }

    #[test]
    fn parse_tilde_after_colon() -> Result<()> {
        let opts = ParserOptions {
            tilde_expansion_after_colon: true,
            ..ParserOptions::default()
        };

        let parsed = super::parse("a:~", &opts)?;

        // Should have: Text("a:"), TildeExpansion("")
        assert_eq!(parsed.len(), 2);
        assert_matches!(parsed[0].piece, WordPiece::Text(_));
        assert_matches!(parsed[1].piece, WordPiece::TildeExpansion(_));

        // An escaped colon doesn't count, but one after an escaped backslash does.
        let expands = |text| -> Result<bool> {
            let parsed = super::parse(text, &opts)?;
            let last = parsed.last().map(|piece| &piece.piece);
            Ok(matches!(last, Some(WordPiece::TildeExpansion(_))))
        };
        assert!(!expands(r"a\:~")?);
        assert!(expands(r"a\\:~")?);

        Ok(())
    }

    #[test]
    fn parse_double_quoted_text() -> Result<()> {
        assert_ron_snapshot!(test_parse(r#""a ${b} c""#)?);
        Ok(())
    }

    #[test]
    fn parse_gettext_double_quoted_text() -> Result<()> {
        assert_ron_snapshot!(test_parse(r#"$"a ${b} c""#)?);
        Ok(())
    }

    #[test]
    fn parse_command_substitution() -> Result<()> {
        super::expansion_parser::command_substitution("$(echo hi)", &ParserOptions::default())?;

        assert_ron_snapshot!(test_parse("$(echo hi)")?);

        Ok(())
    }

    #[test]
    fn parse_replacement_pattern_starting_with_a_slash() -> Result<()> {
        for (word, expected_pattern, expected_replacement) in [
            ("${x////-}", "/", Some("-")),
            ("${x///a/b}", "/a", Some("b")),
            ("${x////}", "/", Some("")),
            ("${x///}", "/", None),
            // The pattern still ends at the next `/`, or at the first one where it doesn't start
            // with one.
            ("${x/////}", "/", Some("/")),
            ("${x//a/b}", "a", Some("b")),
            ("${x//\\//-}", "\\/", Some("-")),
            ("${x//}", "", None),
            // Only `//` is followed by such a pattern.
            ("${x/#//b}", "", Some("/b")),
            ("${x/%//b}", "", Some("/b")),
        ] {
            let parsed = super::parse(word, &ParserOptions::default())?;
            assert_matches!(
                parsed.as_slice(),
                [WordPieceWithSource {
                    piece: WordPiece::ParameterExpansion(ParameterExpr::ReplaceSubstring {
                        pattern, replacement, ..
                    }),
                    ..
                }] if pattern == expected_pattern && replacement.as_deref() == expected_replacement,
                "for {word:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_command_substitution_with_embedded_quotes() -> Result<()> {
        super::expansion_parser::command_substitution(
            r#"$(echo "hi")"#,
            &ParserOptions::default(),
        )?;

        assert_ron_snapshot!(test_parse(r#"$(echo "hi")"#)?);
        Ok(())
    }

    #[test]
    fn parse_command_substitution_with_multibyte_chars() -> Result<()> {
        assert_ron_snapshot!(test_parse("é$(echo “ü”)ñ")?);
        Ok(())
    }

    #[test]
    fn parse_command_substitution_with_embedded_extglob() -> Result<()> {
        assert_ron_snapshot!(test_parse("$(echo !(x))")?);
        Ok(())
    }

    #[test]
    fn parse_command_sub_with_unbalanced_single_quote() -> Result<()> {
        assert_ron_snapshot!(test_parse("\"$(cat <<'EOF'\nit's here\nEOF\n)\"")?);
        Ok(())
    }

    #[test]
    fn parse_command_sub_with_unbalanced_backtick() -> Result<()> {
        assert_ron_snapshot!(test_parse("\"$(cat <<'EOF'\na ` b\nEOF\n)\"")?);
        Ok(())
    }

    #[test]
    fn parse_command_sub_with_balanced_double_quotes() -> Result<()> {
        assert_ron_snapshot!(test_parse("\"$(cat <<'EOF'\n\"hello\"\nEOF\n)\"")?);
        Ok(())
    }

    #[test]
    fn parse_command_sub_with_balanced_single_quotes() -> Result<()> {
        assert_ron_snapshot!(test_parse("\"$(cat <<'EOF'\n'hello'\nEOF\n)\"")?);
        Ok(())
    }

    #[test]
    fn parse_command_sub_with_balanced_backticks() -> Result<()> {
        assert_ron_snapshot!(test_parse("\"$(cat <<'EOF'\n`hello`\nEOF\n)\"")?);
        Ok(())
    }

    #[test]
    fn parse_backquoted_command() -> Result<()> {
        assert_ron_snapshot!(test_parse("`echo hi`")?);
        Ok(())
    }

    #[test]
    fn parse_backquoted_command_in_double_quotes() -> Result<()> {
        assert_ron_snapshot!(test_parse(r#""`echo hi`""#)?);
        Ok(())
    }

    #[test]
    fn parse_backquoted_command_escapes() -> Result<()> {
        for (input, expected) in [
            (r"`printf \\2`", r"printf \2"),
            (r"`printf \\\\2`", r"printf \\2"),
            (r#"`echo \$x \` \" \a`"#, r#"echo $x ` \" \a"#),
            // A backslash left ending the command is escaped to keep it literal.
            (r"`printf \\`", r"printf \\"),
            (r"`printf \\\\`", r"printf \\"),
            (r"`printf \\\\\\`", r"printf \\\\"),
        ] {
            let parsed = super::parse(input, &ParserOptions::default())?;
            assert_matches!(
                &parsed[..],
                [WordPieceWithSource { piece: WordPiece::BackquotedCommandSubstitution(command), .. }]
                    if command == expected,
                "parsing {input:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_extglob_with_embedded_parameter() -> Result<()> {
        assert_ron_snapshot!(test_parse("+([$var])")?);
        Ok(())
    }

    #[test]
    fn parse_arithmetic_expansion() -> Result<()> {
        assert_ron_snapshot!(test_parse("$((0))")?);
        Ok(())
    }

    #[test]
    fn parse_substring_with_conditional_expressions() -> Result<()> {
        for (word, expected_offset, expected_length) in [
            ("${x:1:2}", "1", Some("2")),
            ("${x:1?2:3}", "1?2:3", None),
            ("${x:1?2:3:4}", "1?2:3", Some("4")),
            ("${x: 1 ? 2 : 3 : 4 }", " 1 ? 2 : 3 ", Some(" 4 ")),
            ("${x:1:2?3:4}", "1", Some("2?3:4")),
            // Nested, in either branch.
            ("${x:1?2?3:4:5:6}", "1?2?3:4:5", Some("6")),
            ("${x:1?2:3?4:5:6}", "1?2:3?4:5", Some("6")),
            // Hidden by what encloses them.
            ("${x:(1?2:3):4}", "(1?2:3)", Some("4")),
            ("${x:a[1?2:3]:4}", "a[1?2:3]", Some("4")),
            ("${x:$?:4}", "$?", Some("4")),
            ("${x:${#y}:4}", "${#y}", Some("4")),
            ("${x:${y:1?2:3}:4}", "${y:1?2:3}", Some("4")),
            // Malformed expressions are the arithmetic parser's to report.
            ("${x:1?2}", "1?2", None),
            ("${x:1:2:3}", "1", Some("2:3")),
        ] {
            let parsed = super::parse(word, &ParserOptions::default())?;
            assert_matches!(
                parsed.as_slice(),
                [WordPieceWithSource {
                    piece: WordPiece::ParameterExpansion(ParameterExpr::Substring {
                        offset, length, ..
                    }),
                    ..
                }] if offset.value == expected_offset
                    && length.as_ref().map(|length| length.value.as_str()) == expected_length,
                "for {word:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_arithmetic_expansion_with_parens() -> Result<()> {
        assert_ron_snapshot!(test_parse("$((((1+2)*3)))")?);
        Ok(())
    }

    #[test]
    fn parse_arithmetic_expansion_with_unmatched_brackets() -> Result<()> {
        // Invalid arithmetic must stay arithmetic, rather than fall back to executing
        // the expression as a command substitution.
        for expr in ["echo unexpected [", "1[", "a[1", "[ ["] {
            let word = std::format!("$(({expr}))");
            let parsed = super::parse(&word, &ParserOptions::default())?;
            assert_matches!(
                parsed.as_slice(),
                [WordPieceWithSource { piece: WordPiece::ArithmeticExpression(e), .. }] if e.value == expr,
                "for {word:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_arithmetic_expansion_with_deep_brackets() -> Result<()> {
        // Brackets in the expression must not grow the word parser's call stack.
        // Arithmetic evaluation can reject this expression after its boundaries are found.
        let expr = std::format!("{}1{}", "[".repeat(15_000), "]".repeat(15_000));
        for (open, close) in [("$((", "))"), ("$[", "]")] {
            let word = std::format!("{open}{expr}{close}");
            let parsed = super::parse(&word, &ParserOptions::default())?;
            assert_matches!(
                parsed.as_slice(),
                [WordPieceWithSource { piece: WordPiece::ArithmeticExpression(e), .. }] if e.value == expr
            );
        }
        Ok(())
    }

    #[test]
    fn parse_legacy_arithmetic_expansion_with_array_subscripts() -> Result<()> {
        for (word, expr) in [
            ("$[a[1]]", "a[1]"),
            ("$[ a[1] + 1 ]", " a[1] + 1 "),
            ("$[ a[ a[0] ] ]", " a[ a[0] ] "),
            ("$[ a[$[1]] + $(printf 2) ]", " a[$[1]] + $(printf 2) "),
            ("$[ 'é]' ]", " 'é]' "),
            ("$[ \\] ]", " \\] "),
        ] {
            let parsed = super::parse(word, &ParserOptions::default())?;
            assert_matches!(
                parsed.as_slice(),
                [WordPieceWithSource { piece: WordPiece::ArithmeticExpression(e), .. }] if e.value == expr,
                "for {word:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_malformed_expansions_as_errors() {
        // As in bash, a `$` before `(` or `[` always starts an expansion; if none parses, the
        // text is malformed, not literal text.
        let options = ParserOptions::default();
        for word in ["a$(echo", "\"$(echo\"", "$((1 +", "$[1 +", "\"a $[1 + b\""] {
            assert!(super::parse(word, &options).is_err(), "for {word:?}");
        }
        for body in [
            "a $(echo hi\n",
            "a $(echo 'b) c\n",
            "a $((1 + b\n",
            "a $[1 + b\n",
        ] {
            assert!(
                super::parse_heredoc(body, &options).is_err(),
                "for {body:?}"
            );
        }
    }

    #[test]
    fn parse_malformed_expansions_nested_in_parameter_expansions_quickly() {
        // Each `${...}` can match any of ~20 parameter expression forms; unless its parse is
        // memoized, a failure within (e.g., an unterminated `$(`) is re-discovered by each form,
        // taking time exponential in the nesting depth.
        let options = ParserOptions::default();
        let nested =
            |inner: &str| std::format!("{}{inner}{}\n", "${x:-".repeat(30), "}".repeat(30));
        assert!(super::parse_heredoc(&nested("$(echo"), &options).is_err());
        assert!(super::parse_heredoc(&nested("$((1 +"), &options).is_err());
        assert!(super::parse(&std::format!("\"{}\"", nested("$[1").trim_end()), &options).is_err());
    }

    #[test]
    fn parse_nested_arithmetic_expansions_quickly() -> Result<()> {
        // Unless the parse of `$((...))` is memoized, each of these takes time exponential in the
        // nesting depth.
        let options = ParserOptions::default();
        let word = std::format!("{}1{}", "\"a$((".repeat(30), "))\"".repeat(30));
        assert_matches!(
            super::parse(&word, &options)?[0].piece,
            WordPiece::DoubleQuotedSequence(_)
        );
        for unterminated in ["$((\"${x:-", "$(($\"${x:-", "$((a[\"${x:-", "\"a[$(("] {
            let text = unterminated.repeat(30);
            assert!(
                super::parse_heredoc(&text, &options).is_err(),
                "for {unterminated:?} repeated"
            );
        }
        Ok(())
    }

    #[test]
    fn parse_lone_dollar_signs_as_text() -> Result<()> {
        let options = ParserOptions::default();
        for word in [
            "$", "a$", "$ b", "$%", "\"$\"", "\"a$ b\"", "\"$'x'\"", "${x}$",
        ] {
            super::parse(word, &options)?;
        }
        super::parse_heredoc("cost: $5 $ $% \"$'x'\" a$\n", &options)?;
        Ok(())
    }

    fn quoted_text(text: &str, kind: DoubleQuotedTextKind) -> Result<Vec<WordPiece>> {
        let pieces = super::parse_double_quoted_text(text, kind, &ParserOptions::default())?;
        Ok(pieces.into_iter().map(|piece| piece.piece).collect())
    }

    fn text(s: &str) -> WordPiece {
        WordPiece::Text(s.to_owned())
    }

    fn escape(s: &str) -> WordPiece {
        WordPiece::EscapeSequence(s.to_owned())
    }

    #[test]
    fn parse_double_quoted_text_as_heredoc_body() -> Result<()> {
        use DoubleQuotedTextKind::HereDoc;

        // Quotes are text, and a backslash is an escape only before `$`, `` ` `` and `\`.
        assert_eq!(
            quoted_text(r#"a "b" 'c' \" \$ \z \\ $'d'"#, HereDoc)?,
            [
                text(r#"a "b" 'c' \" "#),
                escape(r"\$"),
                text(r" \z "),
                escape(r"\\"),
                text(" $'d'"),
            ]
        );
        assert_eq!(quoted_text("a\\\nb", HereDoc)?, [text("a\\\nb")]);
        assert_eq!(quoted_text(r"a\}b", HereDoc)?, [text(r"a\}b")]);
        assert_eq!(
            super::parse_heredoc("a \"$x\" b\n", &ParserOptions::default())?,
            super::parse_double_quoted_text("a \"$x\" b\n", HereDoc, &ParserOptions::default())?
        );
        Ok(())
    }

    #[test]
    fn parse_double_quoted_text_as_prompt() -> Result<()> {
        use DoubleQuotedTextKind::Prompt;

        // `\"` is an escape; a quote is still text.
        assert_eq!(
            quoted_text(r#"a\"b"c"#, Prompt)?,
            [text("a"), escape(r#"\""#), text(r#"b"c"#)]
        );
        // `\\` is split off first, so the quote after it is not escaped.
        assert_eq!(
            quoted_text(r#"a\\"b"#, Prompt)?,
            [text("a"), escape(r"\\"), text(r#""b"#)]
        );

        // A backslash and the newline after it yield nothing.
        assert_eq!(quoted_text("a\\\nb", Prompt)?, [text("a"), text("b")]);
        assert_eq!(quoted_text("\\\n", Prompt)?, []);
        // An escaped backslash doesn't continue the line.
        assert_eq!(
            quoted_text("a\\\\\nb", Prompt)?,
            [text("a"), escape(r"\\"), text("\nb")]
        );
        Ok(())
    }

    #[test]
    fn parse_double_quoted_text_as_word_in_heredoc_or_prompt() -> Result<()> {
        use DoubleQuotedTextKind::WordInHereDocOrPrompt as Word;

        // The word's own quotes are removed.
        assert_eq!(
            quoted_text(r#"a"b c"d"#, Word)?,
            [text("a"), text("b c"), text("d")]
        );
        assert_eq!(quoted_text(r#""it's""#, Word)?, [text("it's")]);
        assert_eq!(quoted_text(r#""""#, Word)?, []);
        assert_eq!(quoted_text("", Word)?, []);

        // Outside the quotes a backslash also escapes `"` and `}`; between them, anything.
        assert_eq!(
            quoted_text(r#"a\zb\}c\"d"#, Word)?,
            [
                text(r"a\zb"),
                escape(r"\}"),
                text("c"),
                escape(r#"\""#),
                text("d")
            ]
        );
        assert_eq!(
            quoted_text(r#""a\zb\'c""#, Word)?,
            [
                text("a"),
                escape(r"\z"),
                text("b"),
                escape(r"\'"),
                text("c")
            ]
        );

        // A pair of quotes may enclose expansions, and a pair left open runs to the end.
        let pieces = quoted_text(r#"x"a $y b"z"#, Word)?;
        assert_eq!(pieces.len(), 5);
        assert_eq!(pieces[1], text("a "));
        assert_matches!(pieces[2], WordPiece::ParameterExpansion(_));
        assert_eq!(pieces[3], text(" b"));
        assert_eq!(quoted_text(r#"a"b"#, Word)?, [text("a"), text("b")]);

        // `$'...'` is text, as in the body.
        assert_eq!(quoted_text(r"a$'b\tc'd", Word)?, [text(r"a$'b\tc'd")]);
        Ok(())
    }

    #[test]
    fn parse_double_quoted_text_as_word_in_double_quotes() -> Result<()> {
        use DoubleQuotedTextKind::WordInDoubleQuotes as Word;

        // As a word in a here doc, except that `$'...'` and `$"..."` are quotes.
        assert_eq!(
            quoted_text(r"a$'b\tc'd", Word)?,
            [
                text("a"),
                WordPiece::AnsiCQuotedText(r"b\tc".to_owned()),
                text("d")
            ]
        );
        let pieces = quoted_text(r#"a$"b"c"#, Word)?;
        assert_eq!(pieces.len(), 3);
        assert_matches!(&pieces[1], WordPiece::GettextDoubleQuotedSequence(inner) if inner.len() == 1);
        // Not between the word's own quotes, though, where a backslash escapes anything.
        assert_eq!(
            quoted_text(r#""$'a\x41b'""#, Word)?,
            [text("$'a"), escape(r"\x"), text("41b'")]
        );
        assert_eq!(quoted_text(r#""it's""#, Word)?, [text("it's")]);
        assert_eq!(
            quoted_text(r#"a\}b\"c"#, Word)?,
            [
                text("a"),
                escape(r"\}"),
                text("b"),
                escape(r#"\""#),
                text("c")
            ]
        );
        Ok(())
    }

    #[test]
    fn quote_double_quoted_text_round_trips() -> Result<()> {
        use DoubleQuotedTextKind::{HereDoc, Prompt, WordInDoubleQuotes, WordInHereDocOrPrompt};

        // Every character the kind treats as special, and every one it doesn't, comes
        // back as the text it was.
        let text: String = (b' '..=b'~').map(char::from).chain(['\t', '\n']).collect();
        let text = text + r#"$'a\x41b' $"loc" \" \} \\" "#;
        for kind in [HereDoc, Prompt, WordInHereDocOrPrompt, WordInDoubleQuotes] {
            let mut read_back = String::new();
            for piece in super::parse_double_quoted_text(
                &kind.quote(&text),
                kind,
                &ParserOptions::default(),
            )? {
                match piece.piece {
                    WordPiece::Text(s) => read_back.push_str(&s),
                    WordPiece::EscapeSequence(s) => read_back.push_str(
                        s.strip_prefix('\\')
                            .ok_or_else(|| anyhow::anyhow!("{kind:?}: bad escape {s:?}"))?,
                    ),
                    other => anyhow::bail!("{kind:?}: {other:?} is not literal text"),
                }
            }
            assert_eq!(read_back, text, "{kind:?}");
        }
        Ok(())
    }

    #[test]
    fn parse_heredoc_with_command_substitutions_nested_too_deeply() -> Result<()> {
        // Here-doc bodies aren't tokenized along with the script, so the word parser is the
        // first to find nesting past the tokenizer's limit; that's an error, not literal text.
        let nested = |depth: u32| {
            let depth = depth as usize;
            std::format!("{}:{}\n", "$(".repeat(depth), ")".repeat(depth))
        };
        let limit = crate::tokenizer::MAX_EXPANSION_NESTING;
        let options = ParserOptions::default();
        super::parse_heredoc(&nested(limit), &options)?;
        assert!(super::parse_heredoc(&nested(limit + 1), &options).is_err());
        Ok(())
    }

    #[test]
    fn test_arithmetic_word_parsing() {
        let options = ParserOptions::default();

        assert!(super::expansion_parser::is_arithmetic_word("a", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("b", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word(" a + b ", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("(a)", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("((a))", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("(((a)))", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("(1+2)", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("(1+2)*3", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word("((1+2)*3)", &options).is_ok());
    }

    #[test]
    fn test_arithmetic_word_piece_parsing() {
        let options = ParserOptions::default();

        assert!(super::expansion_parser::is_arithmetic_word_piece("a", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("b", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece(" a + b ", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("(a)", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("((a))", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("(((a)))", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("(1+2)", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("((1+2))", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("((1+2)*3)", &options).is_ok());
        assert!(super::expansion_parser::is_arithmetic_word_piece("(a", &options).is_err());
        assert!(super::expansion_parser::is_arithmetic_word_piece("(a))", &options).is_err());
        assert!(super::expansion_parser::is_arithmetic_word_piece("((a)", &options).is_err());
    }

    #[test]
    fn test_brace_expansion_parsing() -> Result<()> {
        let options = ParserOptions::default();

        let inputs = ["x{a,b}y", "{a,b{1,2}}"];

        for input in inputs {
            assert_ron_snapshot!(super::parse_brace_expansions(input, &options)?.ok_or_else(
                || anyhow::anyhow!("Expected brace expansion to be parsed successfully")
            )?);
        }

        Ok(())
    }

    #[test]
    fn brace_sequence_with_out_of_range_increment_is_text() -> Result<()> {
        let options = ParserOptions::default();

        for input in [
            "{1..5..99999999999999999999}",
            "{1..5..-99999999999999999999}",
            "{a..e..99999999999999999999}",
            // No sequence steps by `i64::MIN`, whose magnitude overflows.
            "{1..5..-9223372036854775808}",
            "{5..1..-9223372036854775808}",
            "{3..3..-9223372036854775808}",
            "{a..e..-9223372036854775808}",
            "{e..a..-9223372036854775808}",
        ] {
            let pieces = super::parse_brace_expansions(input, &options)?.unwrap_or_default();
            assert!(
                pieces
                    .iter()
                    .all(|piece| matches!(piece, BraceExpressionOrText::Text(_))),
                "{input} should not parse as a brace sequence: {pieces:?}"
            );
        }

        Ok(())
    }

    #[test]
    fn parse_runs_of_unterminated_braces_quickly() -> Result<()> {
        // Each `{` is tried both as the start of a brace expression and as plain text; unless
        // the brace expression parse is memoized, that takes time exponential in the length
        // of the run.
        let options = ParserOptions::default();
        let run = "{".repeat(30);

        let word = std::format!("{run}.");
        let pieces = super::parse_brace_expansions(&word, &options)?.unwrap_or_default();
        assert_eq!(pieces, vec![BraceExpressionOrText::Text(word)]);

        // A complete brace expression after the run is still found.
        let word = std::format!("{run}{{a,b}}");
        let pieces = super::parse_brace_expansions(&word, &options)?.unwrap_or_default();
        assert_eq!(
            pieces,
            vec![
                BraceExpressionOrText::Text(run.clone()),
                BraceExpressionOrText::Expr(vec![
                    BraceExpressionMember::Child(vec![BraceExpressionOrText::Text("a".into())]),
                    BraceExpressionMember::Child(vec![BraceExpressionOrText::Text("b".into())]),
                ]),
            ]
        );

        // So is one that encloses the run.
        let word = std::format!("{{a,{run}b}}");
        let pieces = super::parse_brace_expansions(&word, &options)?.unwrap_or_default();
        assert_eq!(
            pieces,
            vec![BraceExpressionOrText::Expr(vec![
                BraceExpressionMember::Child(vec![BraceExpressionOrText::Text("a".into())]),
                BraceExpressionMember::Child(vec![BraceExpressionOrText::Text(std::format!(
                    "{run}b"
                ))]),
            ])]
        );

        Ok(())
    }

    #[test]
    fn test_scalar_assignment_parsing() -> Result<()> {
        let options = ParserOptions::default();

        super::parse_scalar_assignment("x=3", &options)?;
        super::parse_scalar_assignment("x=", &options)?;
        super::parse_scalar_assignment("x[3]=a", &options)?;
        super::parse_scalar_assignment("x[${y[3]}]=a", &options)?;
        super::parse_scalar_assignment("x[y[3]]=a", &options)?;
        Ok(())
    }

    #[test]
    fn split_subscript() {
        let options = ParserOptions::default();
        let split = |text| super::split_subscript(text, &options);

        for (text, expected) in [
            ("[k]=v", ("k", "=v")),
            ("[]", ("", "")),
            ("[é]=[x]=v", ("é", "=[x]=v")),
            (r#"["x]"]=v"#, (r#""x]""#, "=v")),
            ("['a]=b']=v", ("'a]=b'", "=v")),
            (r"[x\]]=v", (r"x\]", "=v")),
            (r#"[${x:-"]"}]=v"#, (r#"${x:-"]"}"#, "=v")),
            ("[$(echo ])]=v", ("$(echo ])", "=v")),
            ("[a[1]]=v", ("a[1]", "=v")),
            ("[#k (]=v", ("#k (", "=v")),
            ("[a]b]=v", ("a", "b]=v")),
        ] {
            assert_eq!(split(text), Some(expected), "for {text:?}");
        }
        for text in ["", "v", "k[1]=v", "[a[]=v", "[a", "['a]"] {
            assert_eq!(split(text), None, "for {text:?}");
        }

        // Pairing brackets doesn't recurse for each of them.
        let key = std::format!("{}1{}", "[".repeat(15_000), "]".repeat(15_000));
        assert_eq!(split(&std::format!("[{key}]")), Some((key.as_str(), "")));
    }

    #[test]
    fn parse_list() {
        let options = ParserOptions::default();
        let parse = |value| {
            let words = super::parse_list(value, &options).ok()?;
            Some(words.into_iter().map(|w| w.value).collect::<Vec<_>>())
        };

        for (text, expected) in [
            ("()", &[][..]),
            ("(1 2)", &["1", "2"]),
            (
                r#"([key]=value "other one" [a b]+=1)"#,
                &["[key]=value", r#""other one""#, "[a b]+=1"],
            ),
        ] {
            assert_eq!(parse(text).as_deref().unwrap_or_default(), expected);
        }

        // Text that is not exclusively a list must not be accepted; otherwise trailing shell syntax
        // hidden in an expanded value would be silently dropped.
        for text in [
            r#"(x); printf "INJECTED\n"; #"#,
            "(unterminated",
            "plain text",
            "",
            "([a b)",
        ] {
            assert_eq!(parse(text), None, "for {text:?}");
        }
    }

    /// The two ways to find the end of a subscript have to agree.
    #[test]
    fn simple_subscripts_end_where_the_tokenizer_says() {
        const PIECES: [&str; 24] = [
            "a", "1", " ", "]", "[", "'", "\"", "\\", "`", "$", "$a", "${a}", "${", "}", "$((",
            "$(", "(", ")", "))", "+", "#", "<", "=", "é",
        ];
        let options = ParserOptions::default().tokenizer_options();
        let mut simple = 0;
        let mut texts = vec![String::new()];
        for _ in 0..4 {
            texts = texts
                .iter()
                .flat_map(|text| {
                    PIECES
                        .iter()
                        .map(move |piece| std::format!("{text}{piece}"))
                })
                .collect();
            for text in &texts {
                let text = std::format!("{text}]=x");
                if let Some(end) = simple_subscript_end(&text) {
                    let expected = tokenizer::subscript_body(&text, &options).map(str::len);
                    assert_eq!(expected.ok(), Some(end), "for {text:?}");
                    simple += 1;
                }
            }
        }
        assert!(simple > 1000);
    }

    #[test]
    fn parse_sequence_bound() {
        assert_eq!(super::parse_sequence_bound("3"), Some(3));
        assert_eq!(super::parse_sequence_bound("007"), Some(7));
        assert_eq!(super::parse_sequence_bound("+7"), Some(7));
        assert_eq!(super::parse_sequence_bound("-007"), Some(-7));
        assert_eq!(super::parse_sequence_bound("0"), Some(0));
        assert_eq!(super::parse_sequence_bound("-0"), Some(0));
        assert_eq!(super::parse_sequence_bound("99999999999999999999"), None);

        // The digits of `i64::MIN` are one past `i64::MAX`, so the sign has to be parsed with them.
        assert_eq!(
            super::parse_sequence_bound("-9223372036854775808"),
            Some(i64::MIN)
        );
        assert_eq!(
            super::parse_sequence_bound("9223372036854775807"),
            Some(i64::MAX)
        );
        assert_eq!(super::parse_sequence_bound("-9223372036854775809"), None);
    }

    #[test]
    fn zero_padded_width() {
        let width = super::zero_padded_width;

        // Neither bound was written with a leading zero.
        assert_eq!(width("1", "5"), None);
        assert_eq!(width("0", "10"), None);
        assert_eq!(width("-0", "3"), None);

        // The width is the longer bound as written, whichever one asked for padding.
        assert_eq!(width("01", "5"), Some(2));
        assert_eq!(width("1", "005"), Some(3));
        assert_eq!(width("0009", "11"), Some(4));

        // A sign takes one of the columns.
        assert_eq!(width("-01", "01"), Some(3));
        assert_eq!(width("00", "-3"), Some(2));

        // A zero after a plus does not ask for padding, though the text still
        // counts toward the width once the other bound has asked.
        assert_eq!(width("+01", "3"), None);
        assert_eq!(width("+01", "05"), Some(3));
    }
}
