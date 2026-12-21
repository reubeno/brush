use std::io::Write;

use brush_core::{ExecutionExitCode, ExecutionResult, builtins};

/// Shift positional arguments.
#[derive(winnow_args::Args)]
#[arg(
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand,
    unknown_flags = "value"
)]
pub(crate) struct ShiftCommand {
    /// Number of positions to shift the arguments by (defaults to 1).
    #[arg(positional, allow_negative_numbers)]
    n: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(ShiftCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for ShiftCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        let operand = match self.n.as_slice() {
            [] => None,
            [operand] => Some(operand.as_str()),
            _ => {
                let _ = writeln!(
                    context.stderr(),
                    "{}: too many arguments",
                    context.command_name
                );
                return Ok(ExecutionExitCode::InvalidUsage.into());
            }
        };

        let n = if let Some(text) = operand {
            let Ok(value) = text.trim().parse::<i64>() else {
                let _ = writeln!(
                    context.stderr(),
                    "{}: {text}: numeric argument required",
                    context.command_name
                );
                return Ok(ExecutionExitCode::InvalidUsage.into());
            };
            value
        } else {
            1
        };

        if n < 0 {
            let text = operand.unwrap_or_default();
            let _ = writeln!(
                context.stderr(),
                "{}: {text}: shift count out of range",
                context.command_name
            );
            return Ok(ExecutionResult::general_error());
        }

        let Ok(n) = usize::try_from(n) else {
            return Ok(ExecutionResult::general_error());
        };

        let args = context.shell.current_shell_args_mut();

        if n > args.len() {
            return Ok(ExecutionResult::general_error());
        }

        args.drain(0..n);

        Ok(ExecutionResult::success())
    }
}
