use brush_core::{ExecutionResult, builtins, callstack};
use std::io::Write;

/// Return the context of the current subroutine call.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct CallerCommand {
    /// The number of call frames to go back.
    // Signed as in bash: a number too large for i64 is invalid, not just a missing frame.
    #[arg(positional)]
    expr: Option<i64>,
}

brush_winnow_args_adapter::impl_parse_args!(CallerCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for CallerCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let stack = context.shell.call_stack();

        // See how far back we need to look. Frame N represents the Nth caller
        // (e.g., 0 = immediate caller, 1 = caller's caller, etc.).
        let expr = self.expr.unwrap_or(0);

        let frames: Vec<_> = stack
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.frame_type.is_function() || frame.frame_type.is_script())
            .collect();

        let Some((&(called_index, _), &(_, calling_frame))) = usize::try_from(expr)
            .ok()
            .and_then(|n| Some((frames.get(n)?, frames.get(n.checked_add(1)?)?)))
        else {
            return Ok(ExecutionResult::general_error());
        };

        let line = stack
            .iter()
            .skip(called_index + 1)
            .find(|frame| {
                frame.frame_type.is_eval()
                    || frame.frame_type.is_function()
                    || frame.frame_type.is_script()
            })
            .and_then(|frame| frame.current_line())
            .unwrap_or(1);
        let filename = &calling_frame.source_info.source;

        // When the expr is provided, we display "LINE FUNCTION_NAME FILENAME"
        // When the expr is omitted, we only display "LINE FILENAME"
        if self.expr.is_some() {
            let function_name = match &calling_frame.frame_type {
                callstack::FrameType::Function(func_call) => func_call.name(),
                callstack::FrameType::Script(..) => "source".into(),
                _ => "".into(),
            };

            writeln!(context.stdout(), "{line} {function_name} {filename}")?;
        } else {
            writeln!(context.stdout(), "{line} {filename}")?;
        }

        Ok(ExecutionResult::success())
    }
}
