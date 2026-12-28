use brush_core::{ExecutionResult, builtins, callstack};
use std::io::Write;

/// Return the context of the current subroutine call.
#[derive(winnow_args::Args)]
#[arg(
    usage = "caller [expr]",
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand,
    unknown_flags = "value"
)]
pub(crate) struct CallerCommand {
    /// The number of call frames to go back, and any extra arguments.
    #[arg(positional, allow_negative_numbers)]
    args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(CallerCommand, keep_double_dash = args);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for CallerCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let stack = context.shell.call_stack();

        // Get all frames into a vector we can easily index into.
        let frames: Vec<_> = stack
            .iter()
            .filter(|frame| frame.frame_type.is_function() || frame.frame_type.is_script())
            .collect();

        // Outside of any script or function context, bash ignores the operands
        // entirely and fails with status 1.
        if frames.is_empty() {
            return Ok(ExecutionResult::general_error());
        }

        let mut operands = self.args.as_slice();
        let mut after_double_dash = false;
        if let Some((first, rest)) = operands.split_first() {
            if first == "--" {
                operands = rest;
                after_double_dash = true;
            }
        }

        // See how far back we need to look. Frame N represents the Nth caller
        // (e.g., 0 = immediate caller, 1 = caller's caller, etc.).
        let (expr, explicit) = if let Some((arg, _)) = operands.split_first() {
            // As in bash, option-looking operands before `--` are rejected as
            // invalid options, and malformed numbers (including ones outside
            // i64) are rejected as invalid numbers, both with status 2.
            if !after_double_dash && arg.starts_with('-') && arg.len() > 1 {
                writeln!(
                    context.stderr(),
                    "{}: {arg}: invalid option",
                    context.command_name
                )?;
                writeln!(
                    context.stderr(),
                    "{}: usage: caller [expr]",
                    context.command_name
                )?;
                return Ok(ExecutionResult::new(2));
            }

            if let Ok(expr) = arg.parse::<i64>() {
                (expr, true)
            } else {
                writeln!(
                    context.stderr(),
                    "{}: {arg}: invalid number",
                    context.command_name
                )?;
                writeln!(
                    context.stderr(),
                    "{}: usage: caller [expr]",
                    context.command_name
                )?;
                return Ok(ExecutionResult::new(2));
            }
        } else {
            (0, false)
        };

        // Look for the last-known location in the parent of frame N.
        let Some(calling_frame) = usize::try_from(expr)
            .ok()
            .and_then(|n| n.checked_add(1))
            .and_then(|n| frames.get(n))
        else {
            return Ok(ExecutionResult::general_error());
        };

        let line = calling_frame.current_line().unwrap_or(1);
        let filename = &calling_frame.source_info.source;

        // When the expr is provided, we display "LINE FUNCTION_NAME FILENAME"
        // When the expr is omitted, we only display "LINE FILENAME"
        if explicit {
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
