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
    /// The `-SIG` shorthand, which [`parse_args`] takes off before parsing the other words.
    #[arg(skip)]
    sigspec: Option<String>,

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

brush_winnow_args_adapter::impl_parse_args!(KillCommand, parse = parse_args);

/// Parses `kill`'s words. As the first word, `-SIG` (e.g. `-TERM` or `-9`) names the signal. It
/// isn't an option the parser knows, so it is taken off first; `-s`, `-n`, `-l` and `-L` may still
/// follow it.
fn parse_args(invocation: builtins::Invocation<'_>) -> Result<KillCommand, builtins::UsageError> {
    let name = invocation.name();
    let mut words: Vec<String> = invocation
        .into_args()
        .into_iter()
        .map(String::from)
        .collect();

    let sigspec = words
        .first()
        .and_then(|word| word.strip_prefix('-'))
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['s', 'n', 'l', 'L', '-']))
        .then(|| words.remove(0).split_off(1));

    // `--` and what follows stay in `args`: `-s` and `-n` take no word from there.
    let separator = words.iter().position(|word| word == "--");
    let trailing = words.split_off(separator.unwrap_or(words.len()));

    let mut command = <KillCommand as winnow_args::Args>::parse_words(&winnow_args::words(&words))
        .map_err(|e| brush_winnow_args_adapter::to_usage_error::<KillCommand>(name, &e))?;
    command.sigspec = sigspec;
    command.args.extend(trailing);
    Ok(command)
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for KillCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        // With `None`, no signal is sent: signal 0 only checks that the target can be signaled.
        // `-s` takes a number too, and replaces the shorthand.
        let mut signal = match (&self.signal_name, &self.sigspec) {
            (Some(signal_name), _) => {
                let Ok(parsed) = parse_sigspec(signal_name) else {
                    writeln!(
                        context.stderr(),
                        "{}: invalid signal name: {}",
                        context.command_name,
                        signal_name
                    )?;
                    return Ok(ExecutionExitCode::InvalidUsage.into());
                };
                parsed
            }
            (None, Some(sigspec)) => {
                let Ok(parsed) = parse_sigspec(sigspec) else {
                    writeln!(
                        context.stderr(),
                        "{}: {}: invalid signal specification",
                        context.command_name,
                        sigspec
                    )?;
                    return Ok(ExecutionResult::general_error());
                };
                parsed
            }
            (None, None) => Some(TrapSignal::Signal(nix::sys::signal::Signal::SIGTERM)),
        };

        // Try parsing the signal number (if specified).
        if let Some(signal_number) = &self.signal_number {
            if *signal_number == 0 {
                signal = None;
            } else {
                #[expect(clippy::cast_possible_truncation)]
                #[expect(clippy::cast_possible_wrap)]
                if let Ok(parsed_trap_signal) = TrapSignal::try_from(*signal_number as i32) {
                    signal = Some(parsed_trap_signal);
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
            return print_signals(&context, without_double_dash(&self.args));
        }

        let targets = without_double_dash(&self.args);

        if targets.is_empty() {
            writeln!(context.stderr(), "{}: invalid usage", context.command_name)?;
            return Ok(ExecutionExitCode::InvalidUsage.into());
        }

        // As bash does, go on past a target that fails, and succeed if any was signaled.
        let mut result = ExecutionResult::general_error();
        for target in targets {
            match signal_target(context.shell, target, signal) {
                Ok(()) => result = ExecutionResult::success(),
                Err(message) => {
                    writeln!(context.stderr(), "{}: {message}", context.command_name)?;
                }
            }
        }

        Ok(result)
    }
}

/// The operands, after any `--`.
fn without_double_dash(words: &[String]) -> &[String] {
    match words.split_first() {
        Some((first, rest)) if first == "--" => rest,
        _ => words,
    }
}

/// Parses a signal given by name or by number. Signal 0 is `None`.
fn parse_sigspec(sigspec: &str) -> Result<Option<TrapSignal>, brush_core::Error> {
    if Ok(0) == sigspec.parse::<i32>() {
        return Ok(None);
    }
    sigspec.parse().map(Some)
}

/// Sends `signal` to the process, process group or job that `target` names, or with no signal
/// checks that it can be signaled. Returns what to report if that fails.
fn signal_target(
    shell: &mut brush_core::Shell<impl brush_core::ShellExtensions>,
    target: &str,
    signal: Option<TrapSignal>,
) -> Result<(), String> {
    let outcome = if target.starts_with('%') {
        let Some(job) = shell.jobs_mut().resolve_job_spec(target) else {
            return Err(format!("{target}: no such job"));
        };
        match signal {
            Some(signal) => job.kill(signal),
            None => job.check_signalable(),
        }
    } else {
        // A negative number names a process group.
        let Ok(pid) = target.parse::<i32>() else {
            return Err(format!("{target}: arguments must be process or job IDs"));
        };
        match signal {
            Some(signal) => sys::signal::kill_process(pid, signal),
            None => sys::signal::check_signalable(pid),
        }
    };

    outcome.map_err(|err| format!("({target}) - {err}"))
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
