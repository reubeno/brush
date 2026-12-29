use std::io::Write;

use brush_core::{
    CommandArg, Error, ErrorKind, ExecutionContext, ExecutionExitCode, ExecutionResult,
    ShellExtensions, builtins, variables::ArrayKind,
};
use brush_parser::word::{self, Parameter};

/// Unset a variable.
#[derive(winnow_args::Args)]
#[arg(
    usage = "unset [OPTIONS] [NAMES]...",
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct UnsetCommand {
    #[arg(flatten)]
    name_interpretation: UnsetNameInterpretation,

    // Skipped by winnow-args, and filled in by `impl_parse_args!`.
    #[arg(skip)]
    operands: Vec<CommandArg>,
}

// Only `-f` with `-v` is rejected, and at execution time: `-n` combines with either.
#[derive(winnow_args::Args)]
pub(crate) struct UnsetNameInterpretation {
    /// Treat each name as a shell function.
    #[arg(short = 'f')]
    shell_functions: bool,

    /// Treat each name as a shell variable.
    #[arg(short = 'v')]
    shell_variables: bool,

    /// Treat each name as a name reference.
    #[arg(short = 'n')]
    name_references: bool,
}

impl UnsetNameInterpretation {
    pub const fn unspecified(&self) -> bool {
        !self.shell_functions && !self.shell_variables && !self.name_references
    }
}

brush_winnow_args_adapter::impl_parse_args!(UnsetCommand, operands = operands, role = Elements);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for UnsetCommand {
    type Error = UnsetError;

    async fn execute(
        self,
        mut context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        if self.name_interpretation.shell_functions && self.name_interpretation.shell_variables {
            writeln!(
                context.stderr(),
                "{}: cannot simultaneously unset a function and a variable",
                context.command_name
            )?;
            return Ok(ExecutionResult::general_error());
        }

        //
        // TODO(nameref): implement nameref
        //
        if self.name_interpretation.name_references {
            brush_core::error::unimp("unset: name references are not yet implemented")?;
        }

        let unspecified = self.name_interpretation.unspecified();
        let mut failure: Option<UnsetError> = None;

        for operand in &self.operands {
            let mut unset = if self.name_interpretation.shell_functions {
                Ok(false)
            } else {
                unset_variable(&mut context, operand).await
            };
            // It could still be the name of a function.
            if unspecified && matches!(unset, Err(UnsetError::InvalidName(_))) {
                unset = Ok(false);
            }
            if matches!(unset, Ok(false)) && !self.name_interpretation.shell_variables {
                unset = context
                    .shell
                    .undefine_func(&operand.to_string())
                    .map_err(UnsetError::from);
            }

            // Like bash, a name that can't be unset (a readonly one, say) doesn't stop the rest.
            // The last such error is returned once they're done, so in POSIX mode it still ends the
            // shell, as any special builtin's error does.
            if let Err(err) = unset
                && let Some(previous) = failure.replace(err)
            {
                writeln!(context.stderr(), "{}: {previous}", context.command_name)?;
            }
        }

        failure.map_or(Ok(ExecutionResult::success()), Err)
    }
}

/// Why `unset` failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UnsetError {
    #[error("`{0}': not a valid identifier")]
    InvalidName(String),
    #[error(transparent)]
    Other(Error),
}

impl<E: Into<Error>> From<E> for UnsetError {
    fn from(err: E) -> Self {
        Self::Other(err.into())
    }
}

impl From<&UnsetError> for ExecutionExitCode {
    fn from(err: &UnsetError) -> Self {
        match err {
            UnsetError::InvalidName(_) => Self::GeneralError,
            UnsetError::Other(err) => err.into(),
        }
    }
}

impl brush_core::BuiltinError for UnsetError {
    fn as_io_error(&self) -> Option<&std::io::Error> {
        match self {
            Self::InvalidName(_) => None,
            Self::Other(err) => err.as_io_error(),
        }
    }
}

/// Unsets the variable, or the element of one, that an operand names. Returns whether there was one.
async fn unset_variable(
    context: &mut ExecutionContext<'_, impl ShellExtensions>,
    operand: &CommandArg,
) -> Result<bool, UnsetError> {
    let invalid_name = || UnsetError::InvalidName(operand.to_string());

    // This subscript has been expanded, and it's known to be one.
    if let CommandArg::Element { name, subscript } = operand {
        if subscript.is_empty() {
            return Err(invalid_name());
        }
        return Ok(context.shell.unset_env_element(name, subscript)?);
    }

    let options = context.shell.parser_options();
    match word::parse_parameter(&operand.to_string(), &options) {
        Ok(Parameter::Named(name)) => Ok(context.shell.env_mut().unset(&name)?.is_some()),
        Ok(Parameter::NamedWithIndex { name, index }) if !index.is_empty() => {
            let subscript = expand_subscript(context, &name, index).await?;
            Ok(context.shell.unset_env_element(&name, &subscript)?)
        }
        // To `unset`, these are subscripts like any other.
        Ok(Parameter::NamedWithAllIndices { name, concatenate }) => {
            let subscript = if concatenate { "*" } else { "@" };
            Ok(context.shell.unset_env_element(&name, subscript)?)
        }
        _ => Err(invalid_name()),
    }
}

/// Expands the subscript in an operand that's only text, such as `'a[$i]'`. It has been expanded with
/// the rest of the command, but as in bash, that happens again, except with `array_expand_once`.
async fn expand_subscript(
    context: &mut ExecutionContext<'_, impl ShellExtensions>,
    name: &str,
    subscript: String,
) -> Result<String, Error> {
    // If there's nothing to unset, nothing is expanded.
    let kind = match context.shell.env_var(name) {
        Some(var) if !var.is_readonly() => var.value().array_kind().unwrap_or(ArrayKind::Indexed),
        _ => return Ok(subscript),
    };
    if context.shell.options().array_expand_once {
        return Ok(subscript);
    }

    let expanded = context
        .shell
        .expand_subscript(&context.params, &subscript, kind)
        .await?;
    match (kind, expanded.as_str()) {
        // In arithmetic, nothing is 0.
        (ArrayKind::Indexed, "") => Ok("0".to_owned()),
        // Only the subscript as it was given can stand for all elements.
        (ArrayKind::Associative, "") | (ArrayKind::Indexed, "*" | "@") => {
            Err(ErrorKind::BadArraySubscript(format!("{name}[{subscript}]")).into())
        }
        _ => Ok(expanded),
    }
}
