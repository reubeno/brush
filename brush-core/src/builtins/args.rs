//! Engine-neutral contract for parsing builtin command arguments.
//!
//! A builtin turns its arguments into a typed value through
//! [`ParseArgs::parse`], given an [`Invocation`]: the name it was invoked
//! under and the arguments that followed. Parsing sees only those words, not
//! the shell's state, so a parser can be tested on words alone.
//!
//! The shell does no option handling on a builtin's behalf. It expands the
//! arguments and passes them through exactly as expanded; deciding which are
//! options, operands, or declarations is entirely up to the implementation.
//!
//! `brush-core` does not depend on any parsing engine; see [`ParseArgs`].

use crate::builtins::{ContentOptions, ContentType, OperandRole};
use crate::{CommandArg, error};

/// One invocation of a builtin, as handed to its parser.
///
/// Its fields are private, so it can carry more later without breaking parsers.
#[derive(Clone, Debug)]
pub struct Invocation<'a> {
    name: &'a str,
    args: Vec<CommandArg>,
}

impl<'a> Invocation<'a> {
    /// Creates an invocation. The shell creates them; this is public so that a
    /// builtin's parser can be tested on its own:
    /// `ShiftCommand::parse(Invocation::new("shift", ["2"]))`.
    ///
    /// # Arguments
    ///
    /// * `name` - The name the builtin was invoked under.
    /// * `args` - The arguments following the name: words (`&str` or `String`)
    ///   or [`CommandArg`]s.
    pub fn new(name: &'a str, args: impl IntoIterator<Item = impl Into<CommandArg>>) -> Self {
        Self {
            name,
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// Returns the name the builtin was invoked under. It is never repeated in
    /// the arguments.
    pub const fn name(&self) -> &'a str {
        self.name
    }

    /// Returns the arguments following the name, as expanded.
    pub fn args(&self) -> &[CommandArg] {
        &self.args
    }

    /// Takes the arguments. To treat them all as strings, convert each with
    /// [`String::from`].
    pub fn into_args(self) -> Vec<CommandArg> {
        self.args
    }

    /// Takes the arguments, split where the options end: before the first word that isn't one, or at
    /// a `--`, which is dropped. An option is a word that starts with `-` and isn't only that, or the
    /// value that comes after one as a word of its own.
    ///
    /// That's for a parser that keeps operands as they arrived, though its engine only knows strings.
    ///
    /// # Arguments
    ///
    /// * `plus_options` - Whether words that start with `+` are options too.
    /// * `takes_value` - Tells whether an option, given its letter, has a value.
    pub fn split_options(
        self,
        plus_options: bool,
        takes_value: impl Fn(char) -> bool,
    ) -> SplitArgs {
        let mut split = SplitArgs::default();
        let mut args = self.args.into_iter();
        while let Some(arg) = args.next() {
            let text = arg.text();
            if text == "--" {
                break;
            }
            let letters = match text.strip_prefix('-') {
                None if plus_options => text.strip_prefix('+'),
                letters => letters,
            };
            let Some(letters) = letters.filter(|letters| !letters.is_empty()) else {
                split.operands.push(arg);
                break;
            };
            // (A long option has its value in the same word, if any.)
            let valued = letters
                .char_indices()
                .take_while(|_| !letters.starts_with('-'))
                .find(|(_, letter)| takes_value(*letter));
            let Some((at, letter)) = valued else {
                split.options.push(arg);
                continue;
            };
            let value = letters.get(at + letter.len_utf8()..).unwrap_or_default();
            let value = (!value.is_empty()).then(|| CommandArg::from(value));
            split.options.push(arg);
            if let Some(value) = value.or_else(|| {
                let value = args.next()?;
                split.options.push(value.clone());
                Some(value)
            }) {
                split.values.push((letter, value));
            }
        }
        split.operands.extend(args);
        split
    }
}

/// The arguments of an invocation, as [`Invocation::split_options`] returns them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitArgs {
    /// The options, with their values.
    pub options: Vec<CommandArg>,
    /// The values among the options, each with the letter of its option.
    pub values: Vec<(char, CommandArg)>,
    /// The operands.
    pub operands: Vec<CommandArg>,
}

/// Misuse of a builtin: a problem with how it was invoked.
///
/// A parser returns one from [`ParseArgs::parse`]. The shell writes its
/// message to the builtin's standard error, as it is, and the command fails
/// with the invalid-usage status (2). A request for help ([`UsageError::help`])
/// goes to standard output instead, with the same status, as in bash.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct UsageError {
    message: String,
    help: bool,
}

impl UsageError {
    /// Misuse, described by `message`.
    ///
    /// # Arguments
    ///
    /// * `message` - What was wrong, as the shell is to print it.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            help: false,
        }
    }

    /// A request for help (`--help`), answered with `text`.
    ///
    /// # Arguments
    ///
    /// * `text` - The help, as the shell is to print it.
    pub fn help(text: impl Into<String>) -> Self {
        Self {
            message: text.into(),
            help: true,
        }
    }

    /// Returns whether this is a request for help rather than misuse.
    pub const fn is_help(&self) -> bool {
        self.help
    }
}

/// The parsing half of a builtin: how its arguments are read, and its help.
///
/// See [`super::Builtin`]. Engine adapters implement it from a derive (e.g.
/// `brush_clap_adapter::impl_parse_args!`); a builtin can also implement it by
/// hand:
///
/// ```
/// use brush_core::builtins::{ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
///
/// struct ShiftCommand {
///     n: Option<i32>,
/// }
///
/// impl ParseArgs for ShiftCommand {
///     fn content(
///         name: &str,
///         content_type: ContentType,
///         _options: &ContentOptions,
///     ) -> Result<String, brush_core::Error> {
///         Ok(match content_type {
///             ContentType::ShortUsage => format!("{name}: {name} [n]\n"),
///             _ => format!("{name} - Shift positional parameters.\n"),
///         })
///     }
///
///     fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
///         let args: Vec<String> = invocation.into_args().into_iter().map(String::from).collect();
///         match args.as_slice() {
///             [] => Ok(Self { n: None }),
///             [n] => n
///                 .parse()
///                 .map(|n| Self { n: Some(n) })
///                 .map_err(|_| UsageError::new(format!("shift: {n}: numeric argument required"))),
///             _ => Err(UsageError::new("shift: too many arguments")),
///         }
///     }
/// }
///
/// let shift = ShiftCommand::parse(Invocation::new("shift", ["2"])).unwrap();
/// assert_eq!(shift.n, Some(2));
/// let err = ShiftCommand::parse(Invocation::new("shift", ["1", "2"])).err().unwrap();
/// assert_eq!(err.to_string(), "shift: too many arguments");
/// ```
pub trait ParseArgs: Sized + Send {
    /// What the builtin's operands are to the shell.
    const OPERAND_ROLE: OperandRole = OperandRole::Plain;

    /// Returns the builtin's help content of the given type, as invoked under
    /// `name`.
    ///
    /// # Arguments
    ///
    /// * `name` - The name the builtin was invoked under.
    /// * `content_type` - The type of content to retrieve.
    /// * `options` - Additional options for content retrieval.
    ///
    /// # Errors
    ///
    /// Returns an error if the content can't be produced.
    fn content(
        name: &str,
        content_type: ContentType,
        options: &ContentOptions,
    ) -> Result<String, error::Error>;

    /// Parses an invocation's arguments.
    ///
    /// # Arguments
    ///
    /// * `invocation` - The invocation.
    ///
    /// # Errors
    ///
    /// Returns an error if the arguments are invalid.
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::WrittenAs;

    #[test]
    fn an_invocation_takes_words_or_arguments() {
        let from_strs = Invocation::new("cmd", ["a", "b"]);
        let from_strings = Invocation::new("cmd", vec![String::from("a"), String::from("b")]);
        let from_args = Invocation::new("cmd", [CommandArg::from("a"), "b".into()]);
        for invocation in [from_strs, from_strings, from_args] {
            assert_eq!(invocation.name(), "cmd");
            let args: Vec<_> = invocation.args().iter().map(ToString::to_string).collect();
            assert_eq!(args, ["a", "b"]);
        }
    }

    #[test]
    fn an_invocation_may_have_no_arguments() {
        let invocation = Invocation::new("cmd", Vec::<String>::new());
        assert_eq!(invocation.args(), []);
        assert_eq!(invocation.into_args(), []);
    }

    #[test]
    fn an_invocation_s_name_outlives_it() {
        let invocation = Invocation::new("cmd", ["a"]);
        let name = invocation.name();
        let args = invocation.into_args();
        assert_eq!((name, args.len()), ("cmd", 1));
    }

    #[test]
    fn an_invocation_keeps_its_arguments_order_and_kind() {
        let invocation = Invocation::new(
            "cmd",
            [
                "-a".into(),
                CommandArg::new("x=1 2", WrittenAs::Assignment),
                "y".into(),
            ],
        );
        let args = invocation.clone().into_args();
        let described: Vec<_> = args.iter().map(|a| (a.text(), a.written())).collect();
        assert_eq!(
            described,
            [
                ("-a", WrittenAs::Text),
                ("x=1 2", WrittenAs::Assignment),
                ("y", WrittenAs::Text)
            ]
        );
        assert_eq!(
            invocation.args().len(),
            3,
            "a clone leaves the original whole"
        );
    }

    #[test]
    fn a_usage_error_displays_its_message_as_it_is() {
        let err = UsageError::new("cmd: -z: invalid option\ncmd: usage: cmd [-a]");
        assert_eq!(
            err.to_string(),
            "cmd: -z: invalid option\ncmd: usage: cmd [-a]"
        );
        assert_eq!(UsageError::new(String::from("x")), UsageError::new("x"));
        assert_ne!(UsageError::new("x"), UsageError::new("y"));
    }

    #[test]
    fn a_help_request_is_told_apart_from_misuse() {
        let help = UsageError::help("cmd: cmd [-a]");
        assert!(help.is_help());
        assert_eq!(help.to_string(), "cmd: cmd [-a]");
        assert!(!UsageError::new("cmd: bad").is_help());
        assert_ne!(help, UsageError::new("cmd: cmd [-a]"));
    }

    #[test]
    fn a_usage_error_is_an_error_with_no_source() {
        let err: Box<dyn std::error::Error> = Box::new(UsageError::new("cmd: bad"));
        assert!(err.source().is_none());
        assert_eq!(err.to_string(), "cmd: bad");
    }
}
