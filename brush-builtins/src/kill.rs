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

brush_winnow_args_adapter::impl_parse_args!(KillCommand, keep_double_dash = args);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for KillCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        // Try parsing the signal name (if specified). `-s` takes a number too.
        // With `None`, no signal is sent: signal 0 only checks that the target can be signaled.
        let mut signal = if let Some(signal_name) = &self.signal_name {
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
        } else {
            Some(TrapSignal::Signal(nix::sys::signal::Signal::SIGTERM))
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

        // Before the first operand there may be one `-sigspec`, unless -s or -n already named the
        // signal, and `--`. The words after a `-sigspec` are left unparsed above, but `-s`, `-n`,
        // `-l` and `-L` are still options there.
        let mut signal_given = self.signal_name.is_some() || self.signal_number.is_some();
        let mut targets = self.args.as_slice();
        while let Some((arg, mut rest)) = targets.split_first() {
            if arg == "--" {
                targets = rest;
                break;
            }
            if arg == "-l" || arg == "-L" {
                return print_signals(&context, without_double_dash(rest));
            }

            let sigspec = if arg == "-s" || arg == "-n" {
                let Some((value, after_value)) = rest.split_first() else {
                    writeln!(
                        context.stderr(),
                        "{}: {arg}: option requires an argument",
                        context.command_name
                    )?;
                    return Ok(ExecutionResult::general_error());
                };
                rest = after_value;
                value.as_str()
            } else if let Some(value) = attached_value(arg).filter(|_| signal_given) {
                value
            } else if let Some(sigspec) = arg.strip_prefix('-').filter(|_| !signal_given) {
                // This may be a signal name (e.g., -TERM) or a signal number (e.g., -9).
                sigspec
            } else {
                // After a signal has been named, `-N` is a process group.
                break;
            };

            let Ok(parsed) = parse_sigspec(sigspec) else {
                writeln!(
                    context.stderr(),
                    "{}: {}: invalid signal specification",
                    context.command_name,
                    sigspec
                )?;
                return Ok(ExecutionResult::general_error());
            };
            signal = parsed;
            signal_given = true;
            targets = rest;
        }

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

/// The words for `-l` to look up, after any `--`.
fn without_double_dash(words: &[String]) -> &[String] {
    match words.split_first() {
        Some((first, rest)) if first == "--" => rest,
        _ => words,
    }
}

/// The value in a `-sNAME` or `-nNUMBER` word. As in bash, `-s9` is not one.
fn attached_value(arg: &str) -> Option<&str> {
    if let Some(name) = arg.strip_prefix("-s") {
        name.starts_with(|c: char| c.is_ascii_alphabetic())
            .then_some(name)
    } else {
        arg.strip_prefix("-n")
            .filter(|number| number.starts_with(|c: char| c.is_ascii_digit()))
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
