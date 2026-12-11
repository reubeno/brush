use brush_core::{ExecutionControlFlow, ExecutionResult, builtins};

/// Exit the shell.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct ExitCommand {
    /// The exit code to return.
    #[arg(positional, allow_negative_numbers)]
    code: Option<i64>,
}

brush_winnow_args_adapter::impl_parse_args!(ExitCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for ExitCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        // An interactive shell with stopped jobs only exits if asked twice in a row.
        if context
            .shell
            .check_jobs_before_exit(brush_core::ExitAttempt::Command)?
        {
            return Ok(ExecutionResult::general_error());
        }

        #[expect(clippy::cast_sign_loss)]
        let code_8bit = if let Some(code_32bit) = &self.code {
            (code_32bit & 0xFF) as u8
        } else {
            context.shell.last_exit_status()
        };

        let mut result = ExecutionResult::new(code_8bit);
        result.next_control_flow = ExecutionControlFlow::ExitShell;

        Ok(result)
    }
}
