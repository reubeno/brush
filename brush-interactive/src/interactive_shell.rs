use std::io::IsTerminal as _;
use std::io::Write as _;
use std::ops::ControlFlow;

use crate::InputBackend;
use crate::InteractivePrompt;
use crate::ReadResult;
use crate::ShellError;

/// Result of an interactive execution.
pub enum InteractiveExecutionResult {
    /// The command was executed and returned the given result.
    Executed(brush_core::ExecutionResult),
    /// The command failed to execute.
    Failed(brush_core::Error),
    /// End of input was reached.
    Eof,
}

impl From<&InteractiveExecutionResult> for i32 {
    /// Converts an `InteractiveExecutionResult` into a signed, 32-bit exit code.
    fn from(value: &InteractiveExecutionResult) -> Self {
        match value {
            InteractiveExecutionResult::Executed(result) => u8::from(result.exit_code).into(),
            InteractiveExecutionResult::Failed(_) => 1,
            InteractiveExecutionResult::Eof => 0,
        }
    }
}

/// Options for interactive shells.
#[derive(Clone, Default)]
pub struct InteractiveOptions {
    /// Whether terminal shell integration is enabled.
    pub terminal_shell_integration: bool,
    /// Whether to run zsh-style `precmd_functions`/`preexec_functions` hooks. Inert on its
    /// own: the embedder must also call [`init_zsh_style_hooks`](crate::init_zsh_style_hooks)
    /// before the shell loads its profile and rc files.
    pub zsh_style_hooks: bool,
}

/// Reads `PROMPT_COMMAND` as bash does: a string is a single command, an indexed array is one
/// command per element, and any other type runs nothing at all. Deliberately *not* read as a
/// word list the way the hook registries are: bash gives `PROMPT_COMMAND` its own handling
/// rather than expanding it as `"${PROMPT_COMMAND[@]}"`.
fn read_prompt_commands<SE: brush_core::ShellExtensions>(
    shell: &brush_core::Shell<SE>,
) -> Vec<String> {
    match shell.env_var("PROMPT_COMMAND").map(|var| var.value()) {
        Some(brush_core::ShellValue::String(cmd)) => vec![cmd.to_owned()],
        Some(brush_core::ShellValue::IndexedArray(cmds)) => cmds.values().cloned().collect(),
        _ => vec![],
    }
}

/// Represents an interactive shell that displays prompts, interactively reads user input, etc.
pub struct InteractiveShell<'a, IB: InputBackend, SE: brush_core::ShellExtensions> {
    /// The underlying shell instance.
    shell: crate::ShellRef<SE>,
    /// The input backend to use.
    input: &'a mut IB,
    /// Terminal integration utility; inert if integration is off or unsupported.
    terminal_integration: crate::term_integration::TerminalIntegration,
    /// Terminal-control guard, held for the lifetime of the interactive shell.
    terminal_control: Option<brush_core::terminal::TerminalControl>,
    /// Whether this standalone session owns process signal handling.
    handle_terminal_hangup: bool,
    terminated_by_hangup: bool,
    /// Options.
    options: InteractiveOptions,
}

impl<'a, IB: InputBackend, SE: brush_core::ShellExtensions> InteractiveShell<'a, IB, SE> {
    /// Creates a new `InteractiveShell` wrapping the given shell instance.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell instance to wrap.
    /// * `input` - The input backend to use.
    /// * `options` - The user interface options to use.
    pub fn new(
        shell: &crate::ShellRef<SE>,
        input: &'a mut IB,
        options: &InteractiveOptions,
    ) -> Result<Self, ShellError> {
        let stdin_is_terminal = std::io::stdin().is_terminal();

        // Acquire terminal control if stdin is a terminal.
        let terminal_control = if stdin_is_terminal {
            Some(brush_core::terminal::TerminalControl::acquire()?)
        } else {
            None
        };

        // Set up terminal integration if enabled *and* if stdin is a terminal. Otherwise a
        // switched-off one, which every call site below can report events to unconditionally.
        let terminal_integration = if options.terminal_shell_integration && stdin_is_terminal {
            let terminfo = crate::term_detection::get_terminal_info(&HostEnvironment);
            crate::term_integration::TerminalIntegration::init(terminfo)?
        } else {
            crate::term_integration::TerminalIntegration::disabled()
        };

        Ok(Self {
            shell: shell.clone(),
            input,
            terminal_integration,
            terminal_control,
            handle_terminal_hangup: false,
            terminated_by_hangup: false,
            options: options.clone(),
        })
    }

    /// Enables orderly shutdown and history saving on hangup of the native terminal.
    ///
    /// Standalone shells that own process signal handling can enable this on Unix.
    /// Embedders can leave signal handling with their host process.
    #[must_use]
    pub const fn with_terminal_hangup(mut self) -> Self {
        self.handle_terminal_hangup = true;
        self
    }

    /// Returns whether the native session ended through the default SIGHUP action.
    #[doc(hidden)]
    pub const fn terminated_by_hangup(&self) -> bool {
        self.terminated_by_hangup
    }

    /// Runs the interactive shell loop, reading commands from standard input and writing
    /// results to standard output and standard error. Continues until the shell
    /// normally exits or until a fatal error occurs.
    pub async fn run_interactively(&mut self) -> Result<(), ShellError> {
        let mut shell = self.shell.lock().await;

        self.terminated_by_hangup = false;
        let mut announce_exit = shell.options().interactive;
        let watch_terminal =
            self.handle_terminal_hangup && announce_exit && self.terminal_control.is_some();
        let hangup = crate::hangup::watch(watch_terminal, shell.traps_mut())?;

        shell.start_interactive_session()?;

        drop(shell);

        // Run commands until the shell exits or input ends. The loop yields its result
        // rather than returning early on an error, so that the session still ends below.
        let mut disconnected = false;
        let mut default_hangup = false;
        let looped = self
            .run_input_loop(
                hangup.as_ref(),
                &mut announce_exit,
                &mut disconnected,
                &mut default_hangup,
            )
            .await;

        let mut shell = self.shell.lock().await;

        // End the session whether or not the loop failed. If both failed, the loop's error
        // is the one to report.
        let ended = shell.end_interactive_session();
        if !default_hangup && !disconnected {
            looped?;
            ended?;
            if announce_exit {
                writeln!(shell.stderr(), "exit")?;
            }
        }

        let eof_exit = if disconnected && !default_hangup {
            Some(shell.on_exit().await)
        } else {
            None
        };

        // Save before EXIT as Bash does on a fatal SIGHUP. Closed-terminal
        // failures during the EXIT trap must not prevent history persistence.
        if let Err(e) = shell.save_history() {
            tracing::debug!("couldn't save history: {e}");
        }
        let exited = match eof_exit {
            Some(exited) => exited,
            None => shell.on_exit().await,
        };
        if default_hangup {
            shell.set_last_exit_status(129);
            self.terminated_by_hangup = true;
        } else if !disconnected {
            exited?;
        }

        drop(shell);

        Ok(())
    }

    async fn run_input_loop(
        &mut self,
        hangup: Option<&crate::hangup::Watch>,
        announce_exit: &mut bool,
        disconnected: &mut bool,
        default_hangup: &mut bool,
    ) -> Result<(), ShellError> {
        loop {
            let result = if let Some(watch) = hangup {
                tokio::select! {
                    biased;
                    () = watch.shutdown.notified() => Ok(InteractiveExecutionResult::Eof),
                    result = self.run_interactively_once() => result,
                }
            } else {
                self.run_interactively_once().await
            };
            if let Some(watch) = hangup {
                let pending = crate::hangup::take_request();
                if pending || matches!(result, Ok(InteractiveExecutionResult::Eof) | Err(_)) {
                    *disconnected = !brush_core::sys::terminal::stdin_terminal_is_connected();
                    if *disconnected || pending {
                        let mut shell = self.shell.lock().await;
                        if pending && !shell.traps().handles(watch.signal) {
                            for job in &mut shell.jobs_mut().jobs {
                                if !matches!(job.state, brush_core::jobs::JobState::Done) {
                                    let _ = job.kill(watch.signal);
                                }
                            }
                            *default_hangup = true;
                            break Ok(());
                        }
                        if pending {
                            let params = shell.default_exec_params();
                            let trap = shell.invoke_trap_handler(watch.signal, &params).await?;
                            if trap.is_exit() {
                                shell.set_last_exit_status(trap.exit_code.into());
                                break Ok(());
                            }
                        }
                        drop(shell);
                        if *disconnected {
                            // A foreground or wait observer may already have run the trap.
                            // A revoked terminal still needs the regular history save.
                            break Ok(());
                        }
                        if matches!(result, Ok(InteractiveExecutionResult::Eof) | Err(_)) {
                            continue;
                        }
                    }
                }
            }
            let result = match result {
                Ok(result) => result,
                Err(err) => break Err(err),
            };
            match result {
                InteractiveExecutionResult::Executed(result) if result.is_exit() => {
                    break Ok(());
                }
                InteractiveExecutionResult::Executed(brush_core::ExecutionResult {
                    next_control_flow:
                        brush_core::results::ExecutionControlFlow::ReturnFromFunctionOrScript,
                    ..
                }) => {
                    tracing::error!("return from non-function/script");
                }
                InteractiveExecutionResult::Executed(_) => {}
                InteractiveExecutionResult::Failed(err) => {
                    // Report the error, but continue to execute.
                    let shell = self.shell.lock().await;
                    let mut stderr = shell.stderr();
                    let _ = shell.display_error(&mut stderr, &err);

                    drop(shell);
                }
                InteractiveExecutionResult::Eof => {
                    break Ok(());
                }
            }

            if self.shell.lock().await.options().exit_after_one_command {
                *announce_exit = false;
                break Ok(());
            }
        }
    }

    /// Runs the interactive shell loop once, reading a single command from standard input.
    async fn run_interactively_once(&mut self) -> Result<InteractiveExecutionResult, ShellError> {
        let mut shell = self.shell.lock().await;

        // Check for any completed jobs.
        shell.check_for_completed_jobs()?;

        // Everything between here and reading input is prompt work, and a shell that displays
        // no prompt does none of it: `script | brush -s` reads commands through this loop but
        // isn't interactive in the `$-` sense, so bash runs no PROMPT_COMMAND and expands no
        // PS1 there.
        let prompt = if shell.options().interactive {
            // Run any pre-prompt actions.
            if let ControlFlow::Break(exit) =
                Self::run_pre_prompt_actions(&mut shell, &self.options).await?
            {
                return Ok(InteractiveExecutionResult::Executed(exit));
            }

            // Compose the prompt.
            Self::compose_prompt(&mut shell, &self.terminal_integration).await?
        } else {
            InteractivePrompt::default()
        };

        drop(shell);

        // Read input.
        match self.input.read_line(&self.shell, prompt).await? {
            ReadResult::Input(read_result) => {
                // We got a line of input -- execute it.
                self.execute_line(read_result, true /* user input */).await
            }
            ReadResult::BoundCommand(read_result) => {
                // We got a line that was bound to keybindings; execute it.
                self.execute_line(read_result, false /* user input */).await
            }
            ReadResult::Eof => {
                // We're done!
                Ok(InteractiveExecutionResult::Eof)
            }
            ReadResult::Interrupted => {
                // We were interrupted; report that appropriately.
                let result: brush_core::ExecutionResult =
                    brush_core::ExecutionExitCode::Interrupted.into();
                self.shell
                    .lock()
                    .await
                    .set_last_exit_status(result.exit_code.into());
                Ok(InteractiveExecutionResult::Executed(result))
            }
        }
    }

    async fn compose_prompt(
        shell: &mut brush_core::Shell<SE>,
        terminal_integration: &crate::term_integration::TerminalIntegration,
    ) -> Result<InteractivePrompt, ShellError> {
        // Now that we've done that, compose the prompt.
        let mut prompt = InteractivePrompt {
            prompt: shell.compose_prompt().await?,
            alt_side_prompt: shell.compose_alt_side_prompt().await?,
            continuation_prompt: shell.compose_continuation_prompt().await?,
        };

        prompt.prompt = terminal_integration.decorate_prompt(prompt.prompt, shell.working_dir());

        Ok(prompt)
    }

    /// Executes the given line of input.
    ///
    /// # Arguments
    ///
    /// * `read_result` - The line of input to execute.
    /// * `user_input` - Whether the line came from direct user input (as opposed to a key binding,
    ///   say).
    async fn execute_line(
        &mut self,
        read_result: String,
        user_input: bool,
    ) -> Result<InteractiveExecutionResult, ShellError> {
        let mut shell = self.shell.lock().await;

        // See if the the user interface has a non-empty read buffer.
        let buffer_info = self.input.get_read_buffer();

        // If the user interface has a read buffer -- even an empty one -- reflect it to the
        // shell so that bound commands see READLINE_LINE/READLINE_POINT. As in bash, only they
        // do: scripts take these variables to mean that a key binding is being handled.
        let had_buffer = buffer_info.is_some();
        if let Some((buffer, cursor)) = buffer_info
            && !user_input
        {
            shell.set_edit_buffer(buffer, cursor)?;
        }

        // If the line came from direct user input (as opposed to a key binding, say), then we
        // need to do a few more things before executing it. A hook that exited the shell
        // stands in for the command: the line never runs, and neither does the bookkeeping
        // below, which only matters to a shell that goes on to read another line.
        if user_input
            && let ControlFlow::Break(exit) =
                Self::run_pre_exec_actions(&mut shell, read_result.as_str(), &self.options).await?
        {
            return Ok(InteractiveExecutionResult::Executed(exit));
        }

        // Count the command's lines.
        let line_count = read_result.lines().count().max(1);

        // Terminal integration brackets the command with a matched pair of markers, so both
        // are emitted here, around the one call that runs it: no failure between them can
        // leave a started command unclosed, and nothing below this writes to the terminal.
        // Like history and hooks, the terminal gets the command without the newlines at its end.
        self.terminal_integration
            .on_pre_exec_command(read_result.trim_end_matches('\n'))?;

        // Execute the command.
        let params = shell.default_exec_params();
        let source_info = brush_core::SourceInfo::from("main");
        let result = match shell.run_string(read_result, &source_info, &params).await {
            Ok(result) => Ok(InteractiveExecutionResult::Executed(result)),
            Err(e) => Ok(InteractiveExecutionResult::Failed(e)),
        };

        self.terminal_integration
            .on_post_exec_command(result.as_ref().map_or(1, i32::from))?;

        // Update cumulative line counter based on actual lines in the command.
        shell.increment_interactive_line_offset(line_count);

        // See if the shell has input buffer state that we need to reflect back to
        // the user interface. It may be state that originally came from the user
        // interface, or it may be state that was programmatically generated by
        // the command we just executed.
        let mut buffer_and_cursor = shell.pop_edit_buffer()?;

        drop(shell);

        if buffer_and_cursor.is_none() && had_buffer {
            buffer_and_cursor = Some((String::new(), 0));
        }

        if let Some((updated_buffer, updated_cursor)) = buffer_and_cursor {
            self.input.set_read_buffer(updated_buffer, updated_cursor);
        }

        result
    }

    /// Runs pre-prompt actions. Breaks with the result of one that exited the shell.
    async fn run_pre_prompt_actions(
        shell: &mut brush_core::Shell<SE>,
        options: &InteractiveOptions,
    ) -> Result<ControlFlow<brush_core::ExecutionResult>, ShellError> {
        // precmd hooks first: bash-preexec prepends its dispatcher to PROMPT_COMMAND.
        if let ControlFlow::Break(exit) = crate::zsh_hooks::run_precmd(shell, options).await? {
            return Ok(ControlFlow::Break(exit));
        }

        // Next, if there's a variable called PROMPT_COMMAND, then run it.
        for prompt_cmd in read_prompt_commands(shell) {
            if let ControlFlow::Break(exit) =
                Self::run_pre_prompt_command(shell, prompt_cmd).await?
            {
                return Ok(ControlFlow::Break(exit));
            }
        }

        Ok(ControlFlow::Continue(()))
    }

    /// Runs pre-exec actions. Breaks with the result of a hook that exited the shell.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell to run the actions in.
    /// * `command_line` - The line as entered by the user.
    /// * `options` - The options the interactive loop is running with.
    async fn run_pre_exec_actions(
        shell: &mut brush_core::Shell<SE>,
        command_line: &str,
        options: &InteractiveOptions,
    ) -> Result<ControlFlow<brush_core::ExecutionResult>, ShellError> {
        // Display the pre-command prompt on stderr (if there is one). Like the other prompts,
        // this is expanded only by a shell that's interactive in the `$-` sense.
        if shell.options().interactive {
            let precmd_prompt = shell.compose_precmd_prompt().await?;
            if !precmd_prompt.is_empty() {
                eprint!("{precmd_prompt}");
                std::io::stderr().flush()?;
            }
        }

        // Update history (if applicable).
        shell.add_to_history(command_line.trim_end_matches('\n'))?;

        // preexec hooks get the line as entered; they are the last thing before it runs, so
        // their break is this function's.
        crate::zsh_hooks::run_preexec(shell, options, command_line).await
    }

    /// Runs one `PROMPT_COMMAND` entry. Breaks with its result if it exited the shell.
    async fn run_pre_prompt_command(
        shell: &mut brush_core::Shell<SE>,
        prompt_cmd: String,
    ) -> Result<ControlFlow<brush_core::ExecutionResult>, ShellError> {
        let saved_status = shell.save_command_status();

        // Run the command.
        let params = shell.default_exec_params();
        let source_info = brush_core::SourceInfo::from("PROMPT_COMMAND");
        let result = shell.run_string(prompt_cmd, &source_info, &params).await?;
        if result.is_exit() {
            return Ok(ControlFlow::Break(result));
        }

        shell.restore_command_status(saved_status);

        Ok(ControlFlow::Continue(()))
    }
}

/// Represents the host environment; used for terminal detection in conjunction
/// with the `TerminalEnvironment` trait.
struct HostEnvironment;

impl crate::term_detection::TerminalEnvironment for HostEnvironment {
    /// Gets the value of the given environment variable from the host process's
    /// OS environment variables. Returns `None` if the variable is not set.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the environment variable to get.
    fn get_env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use super::*;

    /// An input backend whose every read fails.
    struct FailingInput;

    impl InputBackend for FailingInput {
        #[allow(clippy::unused_async_trait_impl, reason = "a test double")]
        async fn read_line(
            &mut self,
            _shell: &crate::ShellRef<impl brush_core::ShellExtensions>,
            _prompt: InteractivePrompt,
        ) -> Result<ReadResult, ShellError> {
            Err(std::io::Error::other("input failed").into())
        }
    }

    /// An interactive session ends even when the loop fails, so the shell isn't left in it.
    #[tokio::test]
    async fn failed_interactive_loop_ends_its_session() -> Result<(), ShellError> {
        let shell = brush_core::Shell::builder()
            .profile(brush_core::ProfileLoadBehavior::Skip)
            .rc(brush_core::RcLoadBehavior::Skip)
            .build()
            .await?;
        let shell = std::sync::Arc::new(tokio::sync::Mutex::new(shell));
        let mut input = FailingInput;
        let mut interactive =
            InteractiveShell::new(&shell, &mut input, &InteractiveOptions::default())?;

        assert!(interactive.run_interactively().await.is_err());
        assert!(shell.lock().await.call_stack().is_empty());

        Ok(())
    }
}
