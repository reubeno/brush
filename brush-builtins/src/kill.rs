use std::io::Write;

use brush_core::traps::TrapSignal;
use brush_core::{ExecutionExitCode, ExecutionResult, builtins, sys};

/// Signal a job or process.
#[derive(winnow_args::Args)]
#[arg(
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand,
    unknown_flags = "value"
)]
pub(crate) struct KillCommand {
    /// Name of the signal to send.
    #[arg(short = 's', value_name = "SIG_NAME")]
    signal_name: Option<String>,

    /// Number of the signal to send.
    #[arg(short = 'n', value_name = "SIG_NUM")]
    signal_number: Option<usize>,

    /// List known signal names.
    #[allow(
        clippy::duplicated_attributes,
        reason = "winnow-args treats a second `short` as another letter for the same flag"
    )]
    #[arg(short = 'l', short = 'L')]
    list_signals: bool,

    #[arg(positional, allow_negative_numbers, stop_flags)]
    args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(KillCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for KillCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        context.shell.jobs_mut().take_over_stopped_pipelines();

        let mut signal_zero = false;

        let mut trap_signal = TrapSignal::Signal(nix::sys::signal::Signal::SIGTERM);

        // Try parsing the signal name (if specified).
        if let Some(signal_name) = &self.signal_name {
            if let Ok(parsed_trap_signal) = TrapSignal::try_from(signal_name.as_str()) {
                trap_signal = parsed_trap_signal;
            } else {
                writeln!(
                    context.stderr(),
                    "{}: invalid signal name: {}",
                    context.command_name,
                    signal_name
                )?;
                return Ok(ExecutionExitCode::InvalidUsage.into());
            }
        }

        // Try parsing the signal number (if specified).
        if let Some(signal_number) = &self.signal_number {
            if *signal_number == 0 {
                signal_zero = true;
            } else {
                #[expect(clippy::cast_possible_truncation)]
                #[expect(clippy::cast_possible_wrap)]
                if let Ok(parsed_trap_signal) = TrapSignal::try_from(*signal_number as i32) {
                    trap_signal = parsed_trap_signal;
                } else {
                    writeln!(
                        context.stderr(),
                        "{}: invalid signal number: {}",
                        context.command_name,
                        signal_number
                    )?;
                    return Ok(ExecutionExitCode::InvalidUsage.into());
                }
            }
        }

        // With -l, the remaining args are signals (or exit statuses) to look up.
        if self.list_signals {
            return print_signals(&context, self.args.as_ref());
        }

        // Look through the remaining args for a pid/job spec or a -sigspec style option.
        let mut pid_or_job_spec = None;
        for arg in &self.args {
            // See if this is -sigspec syntax. The sigspec may be a signal name
            // (e.g., -TERM) or a signal number (e.g., -9, including -0).
            if let Some(possible_sigspec) = arg.strip_prefix("-") {
                if Ok(0) == possible_sigspec.parse::<i32>() {
                    signal_zero = true;
                } else if let Ok(parsed_trap_signal) = possible_sigspec.parse::<TrapSignal>() {
                    signal_zero = false;
                    trap_signal = parsed_trap_signal;
                } else {
                    writeln!(
                        context.stderr(),
                        "{}: {}: invalid signal specification",
                        context.command_name,
                        possible_sigspec
                    )?;
                    return Ok(ExecutionResult::general_error());
                }
            } else if pid_or_job_spec.is_none() {
                pid_or_job_spec = Some(arg);
            } else {
                writeln!(
                    context.stderr(),
                    "{}: too many jobs or processes specified",
                    context.command_name
                )?;
                return Ok(ExecutionExitCode::InvalidUsage.into());
            }
        }

        let Some(pid_or_job_spec) = pid_or_job_spec else {
            writeln!(context.stderr(), "{}: invalid usage", context.command_name)?;
            return Ok(ExecutionExitCode::InvalidUsage.into());
        };

        if pid_or_job_spec.starts_with('%') {
            // It's a job spec.
            if let Some(job) = context.shell.jobs_mut().resolve_job_spec(pid_or_job_spec) {
                if signal_zero {
                    job.check_signalable()?;
                } else {
                    job.kill(trap_signal)?;
                }
            } else {
                writeln!(
                    context.stderr(),
                    "{}: {}: no such job",
                    context.command_name,
                    pid_or_job_spec
                )?;
                return Ok(ExecutionResult::general_error());
            }
        } else {
            let pid = brush_core::int_utils::parse(pid_or_job_spec.as_str(), 10)?;

            // It's a pid.
            if signal_zero {
                sys::signal::check_signalable(pid)?;
            } else {
                sys::signal::kill_process(pid, trap_signal)?;
            }
        }
        Ok(ExecutionResult::success())
    }
}

fn print_signals(
    context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    signals: &[String],
) -> Result<ExecutionResult, brush_core::Error> {
    let mut exit_code = ExecutionResult::success();
    if !signals.is_empty() {
        for s in signals {
            // If the user gives us a code, we print the name; if they give a name, we print its
            // code.
            enum PrintSignal {
                Name(&'static str),
                Num(i32),
            }

            let signal = if let Ok(mut n) = s.parse::<i32>() {
                // Like bash, take a number above 128 as the exit status of a command
                // that a signal ended, and look up that signal.
                if n > 128 {
                    n -= 128;
                }

                // bash compatibility. `SIGHUP` -> `HUP`
                TrapSignal::try_from(n)
                    .map(|s| {
                        PrintSignal::Name(s.as_str().strip_prefix("SIG").unwrap_or(s.as_str()))
                    })
                    // Report the operand as given, not the number left after taking off 128.
                    .map_err(|_| brush_core::ErrorKind::InvalidSignal(s.clone()).into())
            } else {
                TrapSignal::try_from(s.as_str()).map(|sig| {
                    i32::try_from(sig).map_or(PrintSignal::Name(sig.as_str()), PrintSignal::Num)
                })
            };

            match signal {
                Ok(PrintSignal::Num(n)) => {
                    writeln!(context.stdout(), "{n}")?;
                }
                Ok(PrintSignal::Name(s)) => {
                    writeln!(context.stdout(), "{s}")?;
                }
                Err(e) => {
                    writeln!(context.stderr(), "{e}")?;
                    exit_code = ExecutionResult::general_error();
                }
            }
        }
    } else {
        return brush_core::traps::format_signals(
            context.stdout(),
            TrapSignal::iterator().filter(|s| !matches!(s, TrapSignal::Exit)),
        )
        .map(|()| ExecutionResult::success());
    }

    Ok(exit_code)
}
