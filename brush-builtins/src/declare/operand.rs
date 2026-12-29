//! The operands of the declaration builtins.

use brush_core::{
    CommandArg, Shell, ShellExtensions,
    env::{self, EnvironmentLookup, EnvironmentScope},
    variables::{ArrayLiteral, ShellValueLiteral, ShellVariable},
};
use brush_parser::{ParserOptions, ast, word};

/// Where the variable is that's declared.
#[derive(Clone, Copy)]
pub(super) struct Target {
    /// Where to look for it.
    pub(super) lookup: EnvironmentLookup,
    /// Where to create it.
    pub(super) scope: EnvironmentScope,
}

impl Target {
    pub(super) fn variable<'a>(
        self,
        shell: &'a Shell<impl ShellExtensions>,
        name: &str,
    ) -> Option<&'a ShellVariable> {
        shell.env().get_using_policy(name, self.lookup)
    }

    pub(super) fn variable_mut<'a>(
        self,
        shell: &'a mut Shell<impl ShellExtensions>,
        name: &str,
    ) -> Option<&'a mut ShellVariable> {
        shell.env_mut().get_mut_using_policy(name, self.lookup)
    }
}

/// An operand that names a variable or an element of one, perhaps with a value for it.
pub(super) struct Operand {
    pub(super) name: String,
    pub(super) subscript: Option<String>,
    pub(super) value: Option<ShellValueLiteral>,
    pub(super) append: bool,
    /// Whether the parser took it for an assignment: neither quoted nor from a variable, say.
    pub(super) is_parsed: bool,
}

impl Operand {
    /// Returns `None` if the argument has no valid name.
    pub(super) fn parse(arg: &CommandArg, options: &ParserOptions) -> Option<Self> {
        let assignment = match arg {
            CommandArg::Assignment(assignment) => assignment.clone(),
            CommandArg::String(_) | CommandArg::Element { .. } => {
                let text = arg.to_string();
                let assignment = text
                    .contains('=')
                    .then(|| word::parse_scalar_assignment(&text, options).ok())
                    .flatten();
                match assignment {
                    Some(assignment) => assignment,
                    None => return Self::parse_without_value(text),
                }
            }
        };

        let (name, subscript) = match assignment.name {
            ast::AssignmentName::VariableName(name) => (name, None),
            ast::AssignmentName::ArrayElementName(name, subscript) => (name, Some(subscript)),
        };
        env::valid_variable_name(&name).then(|| Self {
            name,
            subscript,
            value: Some(value_literal(assignment.value)),
            append: assignment.append,
            is_parsed: matches!(arg, CommandArg::Assignment(_)),
        })
    }

    /// Parses a name, perhaps with a subscript that isn't empty. That only says that the variable is
    /// an array.
    fn parse_without_value(text: String) -> Option<Self> {
        let (name, subscript) = match text.split_once('[') {
            Some((name, rest)) => {
                let subscript = rest.strip_suffix(']').filter(|s| is_subscript(s))?;
                (name.to_owned(), Some(subscript.to_owned()))
            }
            None => (text, None),
        };
        env::valid_variable_name(&name).then_some(Self {
            name,
            subscript,
            value: None,
            append: false,
            is_parsed: false,
        })
    }

    /// Returns the variable or element that's named, as it was written.
    pub(super) fn target_name(&self) -> String {
        match &self.subscript {
            Some(subscript) => std::format!("{}[{subscript}]", self.name),
            None => self.name.clone(),
        }
    }
}

/// Returns whether text can stand between brackets: whether its own brackets and its quotes are in
/// pairs.
fn is_subscript(text: &str) -> bool {
    let mut depth = 0_usize;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None | Some('"'), '\\') => {
                if chars.next().is_none() {
                    return false;
                }
            }
            (Some(_), _) => (),
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => match depth.checked_sub(1) {
                Some(rest) => depth = rest,
                None => return false,
            },
            _ => (),
        }
    }
    !text.is_empty() && depth == 0 && quote.is_none()
}

/// Returns the value of an assignment whose words have been expanded.
fn value_literal(value: ast::AssignmentValue) -> ShellValueLiteral {
    match value {
        ast::AssignmentValue::Scalar(word) => ShellValueLiteral::Scalar(word.value),
        ast::AssignmentValue::Array(elements) => ShellValueLiteral::Array(ArrayLiteral::new(
            elements
                .into_iter()
                .map(|(subscript, value)| (subscript.map(|word| word.value), value.value))
                .collect(),
        )),
    }
}
