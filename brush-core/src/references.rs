//! References to variables and to elements of arrays, as in `v`, `a[1]` and `m[$k]`.
//!
//! On its way from an operand to a variable, a reference takes these forms:
//!
//! 1. A [`CommandArg`] is text, with a note on how its word was written.
//! 2. A [`Reference`] is a name, and a [`Subscript`] that may still have to be expanded. The rules by
//!    which a command reads one from its operand are a [`ReferenceSyntax`].
//! 3. A [`Key`] is a subscript that has been expanded and evaluated. That's final, and it's all that
//!    [`Shell::assign_env_var`] and its like accept.
//!
//! What the shell reads from a script itself, such as `a[1]=x`, starts as a [`Reference`].
//!
//! This is explained in [How operands name variables][design].
//!
//! [design]: https://github.com/reubeno/brush/blob/main/docs/explanation/design/operand-references.md

use std::io::Write;

use brush_parser::word;

use crate::{
    CommandArg, ErrorKind, ExecutionParameters, Shell, ShellVariable, arithmetic,
    commands::WrittenAs,
    env::{self, AssignmentOptions, EnvironmentLookup},
    error, expansion, extensions,
    variables::{ArrayKind, Key, ShellValue, ShellValueLiteral, ShellValueUnsetType},
};

/// A variable, or an element of one, that's named in an operand or an assignment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The name of the variable, which is valid.
    name: String,
    /// The subscript of the element, if it's one.
    subscript: Option<Subscript>,
}

/// The text between the brackets of a reference. It's not evaluated: whether it's a key or arithmetic
/// depends on the variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subscript {
    /// Text that's still to be expanded, as if it were written in a script.
    Source(String),
    /// Text that isn't expanded any more.
    Final(String),
}

impl Subscript {
    /// Returns the text, expanded or not.
    pub fn text(&self) -> &str {
        match self {
            Self::Source(text) | Self::Final(text) => text,
        }
    }

    /// Returns the text, expanded or not.
    pub(crate) fn into_text(self) -> String {
        match self {
            Self::Source(text) | Self::Final(text) => text,
        }
    }

    /// Returns whether it's a `@` or `*`, which can stand for all elements.
    pub fn is_all(&self) -> bool {
        matches!(self.text(), "@" | "*")
    }
}

/// How a command reads a reference from its operand: where a subscript ends, and whether it's
/// expanded once more. (It has been expanded with the rest of the command.)
///
/// By default, the subscript ends at the `]` that pairs with its `[`, and is expanded. The commands
/// only differ if the shell's `assoc_expand_once` option is on. The exception is [`Self::UNSET`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReferenceSyntax(Syntax);

impl ReferenceSyntax {
    /// For a command that assigns to the variable, like `read` and `printf -v`.
    pub const ASSIGN: Self = Self(Syntax::Assign);
    /// For a declaration, like those of `declare`, which may go on with a value.
    pub const DECLARE: Self = Self(Syntax::Declare);
    /// For `unset`. It never expands a subscript that's written without quotes.
    pub const UNSET: Self = Self(Syntax::Unset);
    /// For `test -v`.
    pub(crate) const TEST: Self = Self(Syntax::Test);
    /// For `[[ -v ]]`. If the word itself has the brackets, nothing in them is expanded again.
    pub(crate) const EXTENDED_TEST: Self = Self(Syntax::ExtendedTest);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Syntax {
    Assign,
    Declare,
    Unset,
    Test,
    ExtendedTest,
}

/// Why text isn't a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidReference {
    /// It doesn't start with a name, or a subscript isn't closed or is empty.
    NotAReference,
    /// It's one, but where its subscript ends is ambiguous.
    AmbiguousSubscript,
}

impl Reference {
    /// Returns a reference, for a name that's known to be valid.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable.
    /// * `subscript` - The subscript, for an element.
    pub(crate) fn new(name: &str, subscript: Option<Subscript>) -> Self {
        Self {
            name: name.to_owned(),
            subscript,
        }
    }

    /// Returns the name of the variable.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the subscript, if this names an element.
    pub const fn subscript(&self) -> Option<&Subscript> {
        self.subscript.as_ref()
    }

    /// Reads the reference that an operand starts with. Returns it with the text after it.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell, for its options and the kind of the variable.
    /// * `operand` - The operand.
    /// * `syntax` - The rules to go by.
    pub fn read_prefix<'a>(
        shell: &Shell<impl extensions::ShellExtensions>,
        operand: &'a CommandArg,
        syntax: ReferenceSyntax,
    ) -> Result<(Self, &'a str), InvalidReference> {
        let text = operand.text();
        let name_end = text
            .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
            .unwrap_or(text.len());
        let (name, rest) = text.split_at(name_end);
        if !env::valid_variable_name(name) {
            return Err(InvalidReference::NotAReference);
        }

        let (subscript, rest) = if rest.starts_with('[') {
            let is_reference = operand.written() != WrittenAs::Text;
            let (subscript, rest) = syntax.0.split_subscript(shell, name, rest, is_reference)?;
            // `declare` has a message of its own for an empty one.
            if subscript.text().is_empty() && syntax != ReferenceSyntax::DECLARE {
                return Err(InvalidReference::NotAReference);
            }
            (Some(subscript), rest)
        } else {
            (None, rest)
        };
        let name = name.to_owned();
        Ok((Self { name, subscript }, rest))
    }

    /// Reads an operand that's a reference as a whole.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell, for its options and the kind of the variable.
    /// * `operand` - The operand.
    /// * `syntax` - The rules to go by.
    pub fn read(
        shell: &Shell<impl extensions::ShellExtensions>,
        operand: &CommandArg,
        syntax: ReferenceSyntax,
    ) -> Result<Self, InvalidReference> {
        match Self::read_prefix(shell, operand, syntax)? {
            (reference, "") => Ok(reference),
            _ => Err(InvalidReference::NotAReference),
        }
    }

    /// Returns the key of the element that this names, to assign to it, or `None` if it names a whole
    /// variable. The subscript is expanded, if that's still to be done, and evaluated, if the
    /// variable isn't an associative array.
    ///
    /// It's an error if the subscript is empty, or if a negative index is before the start of the
    /// array. So are `@` and `*`, except as keys of an associative array. Evaluating a subscript can
    /// itself assign to variables.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    /// * `lookup` - Where to look for the variable.
    pub async fn key_to_assign(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        lookup: EnvironmentLookup,
    ) -> Result<Option<Key>, error::Error> {
        let Some(subscript) = &self.subscript else {
            return Ok(None);
        };
        let kind = shell
            .env()
            .get_using_policy(&self.name, lookup)
            .and_then(|var| var.value().array_kind());
        let key = if kind == Some(ArrayKind::Associative) {
            let key = match subscript {
                Subscript::Final(text) => text.clone(),
                Subscript::Source(text) => {
                    expansion::expand_subscript(shell, params, text, ArrayKind::Associative).await?
                }
            };
            (!key.is_empty()).then_some(Key::Text(key))
        } else {
            subscript.index(shell, params, &self.name, lookup).await?
        };
        key.map(Some).ok_or_else(|| self.bad_subscript())
    }

    /// Like [`Self::key_to_assign`], but to read or unset what's there. The one difference is that a
    /// variable that isn't an array has no end to count back from.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    pub async fn key_to_read(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<Option<Key>, error::Error> {
        if let Some(subscript) = &self.subscript
            && matches!(
                shell.env_var(&self.name).map(ShellVariable::value),
                Some(ShellValue::String(_) | ShellValue::Unset(ShellValueUnsetType::Untyped))
            )
        {
            let index = subscript.evaluate(shell, params).await?;
            return match index.map(u64::try_from) {
                Some(Ok(index)) => Ok(Some(Key::Index(index))),
                Some(Err(_)) => Err(ErrorKind::BadArraySubscript(self.name.clone()).into()),
                None => Err(self.bad_subscript()),
            };
        }
        self.key_to_assign(shell, params, EnvironmentLookup::Anywhere)
            .await
    }

    /// Returns whether the variable or element is set. A name alone stands for element 0 of an array,
    /// and `@` or `*` for any element, except as keys of an associative array.
    ///
    /// If the subscript is bad, it isn't, and that's reported.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    pub async fn is_set(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<bool, error::Error> {
        let Some(var) = shell.env_var(&self.name) else {
            // The subscript could still be bad, or assign to variables.
            if self.subscript.as_ref().is_some_and(|s| !s.is_all()) {
                self.key_to_read_or_report(shell, params).await?;
            }
            return Ok(false);
        };
        if !var.value().is_associative_array()
            && self.subscript.as_ref().is_some_and(Subscript::is_all)
        {
            return Ok(!var.value().element_values(shell).is_empty());
        }
        let Some(key) = self.key_to_read_or_report(shell, params).await? else {
            return Ok(false);
        };
        let var = shell.env_var(&self.name);
        Ok(var.is_some_and(|var| var.value().get_at(&key, shell).is_some()))
    }

    /// Returns the key of the element that this names, to read it; element 0 if there's no subscript.
    /// A bad subscript is only reported.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    pub(crate) async fn key_to_read_or_report(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<Option<Key>, error::Error> {
        match self.key_to_read(shell, params).await {
            Ok(key) => Ok(Some(key.unwrap_or(Key::Index(0)))),
            Err(err) if matches!(err.kind(), ErrorKind::BadArraySubscript(_)) => {
                writeln!(params.stderr(shell), "{err}")?;
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Assigns a value to the variable or element, wherever the variable is.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    /// * `value` - The value.
    /// * `append` - Whether to add to the present value, instead of replacing it.
    pub async fn assign(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        value: String,
        append: bool,
    ) -> Result<(), error::Error> {
        let options = AssignmentOptions::builder().append(append).build();
        let key = self
            .key_to_assign(shell, params, options.lookup_policy)
            .await?;
        shell.assign_env_var(&self.name, key, ShellValueLiteral::Scalar(value), options)
    }

    fn bad_subscript(&self) -> error::Error {
        ErrorKind::BadArraySubscript(self.to_string()).into()
    }
}

impl Subscript {
    /// Returns the key that this is in an indexed array, or in a variable that becomes one, or `None`
    /// if it's bad.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    /// * `name` - The name of the variable.
    /// * `lookup` - Where to look for the variable.
    pub(crate) async fn index(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        name: &str,
        lookup: EnvironmentLookup,
    ) -> Result<Option<Key>, error::Error> {
        let Some(index) = self.evaluate(shell, params).await? else {
            return Ok(None);
        };
        if let Ok(index) = u64::try_from(index) {
            return Ok(Some(Key::Index(index)));
        }
        // Evaluating it may have changed the variable, so look for it only now.
        Ok(match shell.env().get_using_policy(name, lookup) {
            Some(var) => var.value().key_at(index, shell),
            None => None,
        })
    }

    /// Evaluates this as arithmetic. Returns `None` if it can't be an index.
    async fn evaluate(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<Option<i64>, error::Error> {
        // It's not refused if it's only empty once it's expanded; then it's 0.
        if self.text().is_empty() || self.is_all() {
            return Ok(None);
        }
        let index = match self {
            Self::Final(text) => arithmetic::eval_expanded(shell, text)?,
            Self::Source(text) if !expansion::may_expand(text) => {
                arithmetic::eval_expanded(shell, text)?
            }
            Self::Source(text) => {
                let text =
                    expansion::expand_subscript(shell, params, text, ArrayKind::Indexed).await?;
                arithmetic::eval_expanded(shell, &text)?
            }
        };
        Ok(Some(index))
    }
}

impl std::fmt::Display for Reference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.subscript {
            Some(subscript) => write!(f, "{}[{}]", self.name, subscript.text()),
            None => f.write_str(&self.name),
        }
    }
}

impl From<&brush_parser::ast::AssignmentName> for Reference {
    /// Returns the target of an assignment that's written in a script.
    fn from(name: &brush_parser::ast::AssignmentName) -> Self {
        use brush_parser::ast::AssignmentName::{ArrayElementName, VariableName};
        let (name, subscript) = match name {
            VariableName(name) => (name, None),
            ArrayElementName(name, subscript) => (name, Some(Subscript::Source(subscript.clone()))),
        };
        Self::new(name, subscript)
    }
}

impl Syntax {
    /// Splits text that starts with a subscript into that and the rest. This is the one place for
    /// what differs between commands.
    ///
    /// # Arguments
    ///
    /// * `name` - The name before the subscript.
    /// * `text` - The text, from the opening bracket.
    /// * `is_reference` - Whether the operand's word was written as a reference or an assignment.
    fn split_subscript<'a>(
        self,
        shell: &Shell<impl extensions::ShellExtensions>,
        name: &str,
        text: &'a str,
        is_reference: bool,
    ) -> Result<(Subscript, &'a str), InvalidReference> {
        let paired = || {
            word::split_subscript(text, &shell.parser_options())
                .ok_or(InvalidReference::NotAReference)
        };
        let first = || {
            text.get(1..)
                .and_then(|text| text.split_once(']'))
                .ok_or(InvalidReference::NotAReference)
        };
        let last = || {
            text.strip_prefix('[')
                .and_then(|text| text.strip_suffix(']'))
                .map(|subscript| (subscript, ""))
                .ok_or(InvalidReference::NotAReference)
        };
        let is_associative = || {
            shell
                .env_var(name)
                .is_some_and(|var| var.value().is_associative_array())
        };

        let expands_once = shell.options().array_expand_once;
        let (subscript, rest) = match self {
            Self::ExtendedTest if is_reference => last()?,
            Self::ExtendedTest => return paired().map(source),
            Self::Unset if is_reference => {
                if is_associative() {
                    last()?
                } else {
                    paired()?
                }
            }
            _ if !expands_once => return paired().map(source),

            // The rest is for `assoc_expand_once`.
            Self::Declare if is_reference => first()?,
            Self::Declare => return paired().map(source),
            Self::Assign if is_reference => {
                if is_associative() {
                    last()?
                } else {
                    paired()?
                }
            }
            Self::Test => {
                let (_, rest) = paired()?;
                (first()?.0, rest)
            }
            Self::Unset | Self::Assign if is_associative() => first()?,
            Self::Unset => paired()?,
            Self::Assign => {
                let (subscript, rest) = paired()?;
                if rest.is_empty() && first()?.0 != subscript {
                    return Err(InvalidReference::AmbiguousSubscript);
                }
                (subscript, rest)
            }
        };
        Ok((Subscript::Final(subscript.to_owned()), rest))
    }
}

fn source<'a>((subscript, rest): (&str, &'a str)) -> (Subscript, &'a str) {
    (Subscript::Source(subscript.to_owned()), rest)
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn)]
mod tests {
    use super::*;

    fn source(text: &str) -> Subscript {
        Subscript::Source(text.to_owned())
    }

    fn final_text(text: &str) -> Subscript {
        Subscript::Final(text.to_owned())
    }

    async fn shell(expands_once: bool) -> Result<Shell, error::Error> {
        let mut shell = Shell::builder().build().await?;
        shell.options_mut().array_expand_once = expands_once;
        let kind = ShellValueUnsetType::AssociativeArray;
        let map = ShellVariable::new(ShellValue::Unset(kind));
        shell
            .env_mut()
            .add("m", map, env::EnvironmentScope::Global)?;
        Ok(shell)
    }

    #[tokio::test]
    async fn a_subscript_ends_where_the_command_says() -> Result<(), error::Error> {
        use InvalidReference::{AmbiguousSubscript, NotAReference};
        use Syntax::{Assign, Declare, ExtendedTest, Test, Unset};
        use WrittenAs::{Reference as Marked, Text};

        for (expands_once, syntax, written, text, expected) in [
            (false, Assign, Marked, "m[a]b]", Err(NotAReference)),
            (false, Assign, Text, "m[a[b]]", Ok(source("a[b]"))),
            (false, Unset, Marked, "m[a]b]", Ok(final_text("a]b"))),
            (false, Unset, Text, "m[a]", Ok(source("a"))),
            (false, ExtendedTest, Marked, "m[a]b]", Ok(final_text("a]b"))),
            (false, ExtendedTest, Text, "m[a]", Ok(source("a"))),
            (true, Assign, Marked, "m[a]b]", Ok(final_text("a]b"))),
            (true, Assign, Text, "m[a]", Ok(final_text("a"))),
            (true, Assign, Text, "a[a[1]]", Err(AmbiguousSubscript)),
            (true, Test, Text, "m[a]", Ok(final_text("a"))),
            (true, Declare, Text, "m[a]", Ok(source("a"))),
            (true, Declare, Marked, "m[a]", Ok(final_text("a"))),
        ] {
            let shell = shell(expands_once).await?;
            let operand = CommandArg::new(text, written);
            let subscript = Reference::read(&shell, &operand, ReferenceSyntax(syntax))
                .map(|reference| reference.subscript.unwrap_or_else(|| source("none")));
            assert_eq!(subscript, expected, "{syntax:?} {written:?} {text}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn only_names_and_elements_are_references() -> Result<(), error::Error> {
        let shell = shell(false).await?;
        let read = |text: &str| Reference::read(&shell, &text.into(), ReferenceSyntax::ASSIGN);
        assert_eq!(read("x").map(|r| r.to_string()).as_deref(), Ok("x"));
        assert_eq!(read("x[1]").map(|r| r.to_string()).as_deref(), Ok("x[1]"));
        for text in ["", "1x", "x[", "x[]", "x[1]y", "x=1", "[1]"] {
            assert_eq!(read(text), Err(InvalidReference::NotAReference), "{text}");
        }
        let declaration = "x[1]+=y".into();
        let (reference, rest) =
            Reference::read_prefix(&shell, &declaration, ReferenceSyntax::DECLARE)
                .map_err(|_| ErrorKind::InvalidArrayLiteral(String::new()))?;
        assert_eq!((reference.name.as_str(), rest), ("x", "+=y"));
        Ok(())
    }

    #[tokio::test]
    async fn a_key_depends_on_the_variable() -> Result<(), error::Error> {
        let mut shell = shell(false).await?;
        let params = shell.default_exec_params();
        for (name, expected) in [("m", Key::Text("1+1".into())), ("a", Key::Index(2))] {
            let key = Reference::new(name, Some(source("1+1")))
                .key_to_assign(&mut shell, &params, EnvironmentLookup::Anywhere)
                .await?;
            assert_eq!(key, Some(expected));
        }
        Ok(())
    }
}
