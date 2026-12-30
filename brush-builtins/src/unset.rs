use std::io::Write;

use brush_core::{
    CommandArg, Error, ErrorKind, ExecutionContext, ExecutionExitCode, ExecutionResult,
    ShellExtensions, builtins,
    env::AssignmentOptions,
    references::{Reference, ReferenceSyntax},
    variables::{ArrayLiteral, ShellValue, ShellValueLiteral},
};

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

brush_winnow_args_adapter::impl_parse_args!(
    UnsetCommand,
    operands = operands,
    role = builtins::OperandRole::References
);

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
    let ExecutionContext { shell, params, .. } = context;
    let reference = Reference::read(shell, operand, ReferenceSyntax::UNSET)
        .map_err(|_| UnsetError::InvalidName(operand.to_string()))?;
    let name = reference.name();
    let Some(subscript) = reference.subscript() else {
        return Ok(shell.env_mut().unset(name)?.is_some());
    };

    // If there's nothing that can be unset, nothing in the subscript is evaluated.
    let Some(var) = shell.env_var(name) else {
        return Ok(false);
    };
    if var.is_readonly() {
        return Err(Error::from(ErrorKind::ReadonlyVariable)
            .for_variable(name)
            .into());
    }
    if subscript.is_all() && !var.value().is_associative_array() {
        // All elements of an indexed array: it's empty then.
        return match var.value() {
            ShellValue::Dynamic { .. } => Ok(false),
            value if value.array_kind().is_none() => {
                Err(Error::from(ErrorKind::NotArray).for_variable(name).into())
            }
            ShellValue::Unset(_) => Ok(false),
            _ => {
                let nothing = ShellValueLiteral::Array(ArrayLiteral::new(vec![]));
                shell.assign_env_var(name, None, nothing, AssignmentOptions::default())?;
                Ok(true)
            }
        };
    }
    match reference.key_to_read(shell, params).await? {
        Some(key) => Ok(shell.unset_env_element(name, &key)?),
        None => Ok(false),
    }
}
