//! Execution support for shell.

use std::io::{BufRead, BufReader, Write as _};
use std::path::Path;

use crate::{
    ExecutionControlFlow, ExecutionParameters, ExecutionResult, ProcessGroupPolicy, SourceInfo,
    arithmetic::Evaluatable as _, callstack, error, interp::Execute as _, openfiles,
};

const MIN_SOURCE_LOOKAHEAD: usize = 8 * 1024;
const MAX_SOURCE_LOOKAHEAD: usize = 1024 * 1024;

#[derive(Clone, Copy)]
enum InputKind {
    CommandString,
    Script,
    Source,
}

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Returns the default execution parameters for this shell.
    pub fn default_exec_params(&self) -> ExecutionParameters {
        let mut params = ExecutionParameters::default();

        params.process_group_policy = if self.options.enable_job_control {
            ProcessGroupPolicy::NewProcessGroup
        } else {
            ProcessGroupPolicy::SameProcessGroup
        };

        params
    }

    pub(super) async fn source_if_exists(
        &mut self,
        path: impl AsRef<Path>,
        params: &ExecutionParameters,
    ) -> Result<bool, error::Error> {
        let path = path.as_ref();
        if path.exists() {
            // TODO(startup): an `exit` in a startup file should end the shell, but
            // `load_config` has no way to tell its caller to stop; until it does, the
            // file's result is dropped. Tracked by the compat case "exit in an rc file
            // ends the shell".
            let _ = self
                .source_script(path, std::iter::empty::<String>(), params)
                .await?;
            Ok(true)
        } else {
            tracing::debug!("skipping non-existent file: {}", path.display());
            Ok(false)
        }
    }

    /// Source the given file as a shell script, returning the execution result.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to the file to source.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `params` - Execution parameters.
    pub async fn source_script<S: Into<String>, P: AsRef<Path>, I: Iterator<Item = S>>(
        &mut self,
        path: P,
        args: I,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        self.parse_and_execute_script_file(
            path.as_ref(),
            args,
            params,
            callstack::ScriptCallType::Source,
        )
        .await
    }

    /// Source an already parsed program, as [`Self::source_script`] sources a file: in a
    /// script's call frame, with `args` as its positional parameters. A library sourced by
    /// many scripts then needs parsing only once.
    ///
    /// Parsing is the caller's job. The program keeps the [`Self::parser_options`] it was
    /// parsed with (e.g., extended globbing), so a cache of parsed programs should be keyed
    /// on them.
    ///
    /// # Arguments
    ///
    /// * `program` - The parsed program to run.
    /// * `source_info` - Where the program came from, for its call frame and errors.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `params` - Execution parameters.
    pub async fn source_program<S: Into<String>, I: Iterator<Item = S>>(
        &mut self,
        program: &brush_parser::ast::Program,
        source_info: &crate::SourceInfo,
        args: I,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        self.run_in_script_frame(
            callstack::ScriptCallType::Source,
            source_info,
            args,
            Ok(program),
            params,
        )
        .await
    }

    /// Parse and execute the given file as a shell script, returning the execution result.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to the file to source.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `params` - Execution parameters.
    /// * `call_type` - The type of script call being made.
    async fn parse_and_execute_script_file<
        S: Into<String>,
        P: AsRef<Path>,
        I: Iterator<Item = S>,
    >(
        &mut self,
        path: P,
        args: I,
        params: &ExecutionParameters,
        call_type: callstack::ScriptCallType,
    ) -> Result<ExecutionResult, error::Error> {
        let path = path.as_ref();
        tracing::debug!("sourcing: {}", path.display());

        let mut options = std::fs::File::options();
        options.read(true);

        let opened_file: openfiles::OpenFile = self
            .open_file(&options, path, params)
            .map_err(|e| error::ErrorKind::FailedSourcingFile(path.to_owned(), e))?;

        if opened_file.is_dir() {
            return Err(error::ErrorKind::FailedSourcingFile(
                path.to_owned(),
                std::io::Error::from(std::io::ErrorKind::IsADirectory),
            )
            .into());
        }

        let source_info = crate::SourceInfo::from(path.to_owned());
        let kind = match call_type {
            callstack::ScriptCallType::Run => InputKind::Script,
            callstack::ScriptCallType::Source => InputKind::Source,
        };
        let reader = match (&opened_file, kind) {
            (openfiles::OpenFile::File(file), InputKind::Source)
                if !self.options.print_shell_input_lines =>
            {
                let length = file
                    .metadata()
                    .ok()
                    .filter(std::fs::Metadata::is_file)
                    .and_then(|metadata| usize::try_from(metadata.len()).ok())
                    .unwrap_or(0);
                if length >= MIN_SOURCE_LOOKAHEAD {
                    BufReader::with_capacity(length.min(MAX_SOURCE_LOOKAHEAD), opened_file)
                } else {
                    BufReader::new(opened_file)
                }
            }
            _ => BufReader::new(opened_file),
        };
        let result = self
            .enter_script(call_type, &source_info, args.map(Into::into))
            .run_input_units(reader, &source_info, params, kind)
            .await?;
        Ok(finish_script_result(result))
    }

    /// Runs a script's program in a new call frame for the script, as every way of running
    /// a script file or a parsed program as a script does: enters the frame, runs the
    /// program (or reports why it failed to parse), reports any error, and ends the
    /// script's `return` at the script's boundary.
    ///
    /// # Arguments
    ///
    /// * `call_type` - The type of script call being made.
    /// * `source_info` - Where the script came from, for its call frame and errors.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `parse_result` - The script's parsed program, or the error parsing it failed with.
    /// * `params` - Execution parameters.
    async fn run_in_script_frame<
        S: Into<String>,
        I: Iterator<Item = S>,
        P: std::borrow::Borrow<brush_parser::ast::Program>,
    >(
        &mut self,
        call_type: callstack::ScriptCallType,
        source_info: &crate::SourceInfo,
        args: I,
        parse_result: Result<P, brush_parser::ParseError>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let result = self
            .enter_script(call_type, source_info, args.map(Into::into))
            .run_parsed_result(parse_result, source_info, params)
            .await?;
        Ok(finish_script_result(result))
    }

    /// Echoes input read by the shell to standard error when verbose mode is on.
    /// Failure to write the echo does not stop command execution.
    pub fn echo_shell_input(&self, input: &str, params: &ExecutionParameters) {
        if self.options.print_shell_input_lines && !input.is_empty() {
            let mut stderr = params.stderr(self);
            let _ = stderr.write_all(input.as_bytes());
            if !input.ends_with('\n') {
                let _ = stderr.write_all(b"\n");
            }
            let _ = stderr.flush();
        }
    }

    /// Reads one complete input unit at a time, so options applying to input
    /// take effect before the next unit is read.
    async fn run_input_units(
        &mut self,
        mut reader: impl BufRead,
        source_info: &SourceInfo,
        params: &ExecutionParameters,
        kind: InputKind,
    ) -> Result<ExecutionResult, error::Error> {
        let is_source = matches!(kind, InputKind::Source);
        let mut first_unit = if is_source && !self.options.print_shell_input_lines {
            self.read_buffered_source_unit(&mut reader)?
        } else {
            None
        };
        let mut input = String::new();
        let mut result = ExecutionResult::success();
        let mut lines = 0;
        let mut ran_command = false;
        loop {
            let (parsed, eof) = if let Some((program, line_count)) = first_unit.take() {
                lines = line_count;
                (Ok(program), false)
            } else {
                let offset = input.len();
                let eof = reader.read_line(&mut input)? == 0;
                if eof && input.is_empty() {
                    break;
                }
                if !eof {
                    self.echo_shell_input(input.get(offset..).unwrap_or_default(), params);
                    lines += 1;
                }
                let parsed = if eof {
                    self.parse_string(input.as_str())
                } else if let Some(parsed) = self.parse_input_unit(&input) {
                    parsed
                } else {
                    continue;
                };
                (parsed, eof)
            };
            // An empty or comment-only unit may end -t input without affecting
            // the last command's status.
            if !parsed
                .as_ref()
                .is_ok_and(|program| program.complete_commands.is_empty())
            {
                let mut location = source_info.clone();
                if let Some(frame) = self.call_stack().current_frame() {
                    location.start = frame.adjusted_source_info().start;
                }
                let parse_error = parsed.is_err();
                result = self.run_parsed_result(parsed, &location, params).await?;
                if is_source && parse_error {
                    // A POSIX source is fatal on a syntax error before its first command.
                    if !self.options.posix_mode || ran_command {
                        result.next_control_flow = ExecutionControlFlow::Normal;
                    }
                    break;
                }
                ran_command = true;
            }
            if eof
                || !result.is_normal_flow()
                || (matches!(kind, InputKind::Script) && self.options.exit_after_one_command)
            {
                break;
            }
            self.call_stack.increment_current_line_offset(lines);
            lines = 0;
            input.clear();
        }
        Ok(result)
    }

    /// Avoid reparsing every prefix of a large compound command. A buffered unit
    /// must end on the last buffered line so later input observes option changes.
    fn read_buffered_source_unit(
        &self,
        reader: &mut impl BufRead,
    ) -> std::io::Result<Option<(brush_parser::ast::Program, usize)>> {
        use brush_parser::ast::SourceLocation as _;

        let bytes = reader.fill_buf()?;
        if bytes.len() < MIN_SOURCE_LOOKAHEAD || !bytes.ends_with(b"\n") {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Ok(None);
        };
        let Some(Ok(program)) = self.parse_input_unit(text) else {
            return Ok(None);
        };
        let count = text.lines().count();
        if let [command] = program.complete_commands.as_slice()
            && command
                .location()
                .is_some_and(|span| span.end.line == count)
        {
            let consumed = bytes.len();
            reader.consume(consumed);
            return Ok(Some((program, count)));
        }
        Ok(None)
    }

    /// Executes the given string as a shell program, returning the resulting exit status.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute.
    /// * `source_info` - Information about the source of the command text.
    /// * `params` - Execution parameters.
    pub async fn run_string<S: Into<String>>(
        &mut self,
        command: S,
        source_info: &crate::SourceInfo,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let parse_result = self.parse_string(command);
        self.run_parsed_result(parse_result, source_info, params)
            .await
    }

    /// Executes the given command, provided to a shell executable on the command
    /// line (i.e., via `-c`).
    ///
    /// It is expected that the shell will not be used for any further execution
    /// after this command; this function will perform any necessary shell exit
    /// handling.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute.
    pub async fn run_dash_c_command<S: Into<String>>(
        &mut self,
        command: S,
    ) -> Result<ExecutionResult, error::Error> {
        self.start_command_string_mode();

        let params = self.default_exec_params();
        let source_info = SourceInfo::from("-c");
        let command = command.into();
        // A toggle can affect later physical lines. Treat the whole -c string
        // as one input for -t regardless of how it is read.
        let result = if self.options.print_shell_input_lines || command.contains('\n') {
            self.run_input_units(
                command.as_bytes(),
                &source_info,
                &params,
                InputKind::CommandString,
            )
            .await
        } else {
            self.run_string(command, &source_info, &params).await
        };
        let ended = self.end_command_string_mode();
        let mut result = result?;
        ended?;

        // Give the shell a chance to run on-exit tasks. An `exit` there sets the shell's
        // status; a failure there doesn't change the command's outcome.
        if let Ok(Some(status)) = self.run_exit_trap().await {
            result.exit_code = status.into();
        }

        Ok(result)
    }

    /// Executes the given script file, returning the resulting exit status.
    ///
    /// It is expected that the shell will not be used for any further execution
    /// after this command; this function will perform any necessary shell exit
    /// handling.
    ///
    /// # Arguments
    ///
    /// * `script_path` - The path to the script file to execute.
    /// * `args` - The arguments to pass to the script as positional parameters.
    pub async fn run_script<S: Into<String>, P: AsRef<Path>, I: Iterator<Item = S>>(
        &mut self,
        script_path: P,
        args: I,
    ) -> Result<ExecutionResult, error::Error> {
        let params = self.default_exec_params();
        let mut result = self
            .parse_and_execute_script_file(
                script_path.as_ref(),
                args,
                &params,
                callstack::ScriptCallType::Run,
            )
            .await?;

        // Give the shell a chance to run on-exit tasks. An `exit` there sets the shell's
        // status; a failure there doesn't change the script's outcome.
        if let Ok(Some(status)) = self.run_exit_trap().await {
            result.exit_code = status.into();
        }

        Ok(result)
    }

    pub(crate) async fn run_parsed_result<P: std::borrow::Borrow<brush_parser::ast::Program>>(
        &mut self,
        parse_result: Result<P, brush_parser::ParseError>,
        source_info: &crate::SourceInfo,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        // If parsing succeeded, run the program. If there's a parse error, it's fatal (per spec).
        let result = match parse_result {
            Ok(prog) => prog.borrow().execute(self, params).await,
            Err(parse_err) => Err(error::Error::from(error::ErrorKind::ParseError(
                parse_err,
                source_info.clone(),
            ))
            .into_fatal()),
        };

        // Report any errors.
        match result {
            Ok(result) => Ok(result),
            Err(err) => {
                let _ = self.display_error(&mut params.stderr(self), &err);

                let result = err.into_result(self);
                self.set_last_exit_status(result.exit_code.into());

                Ok(result)
            }
        }
    }

    /// Executes the given parsed shell program, returning the resulting exit status.
    ///
    /// # Arguments
    ///
    /// * `program` - The program to execute.
    /// * `params` - Execution parameters.
    pub async fn run_program(
        &mut self,
        program: brush_parser::ast::Program,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        program.execute(self, params).await
    }

    /// Evaluate the given arithmetic expression, returning the result.
    pub fn eval_arithmetic(
        &mut self,
        expr: &brush_parser::ast::ArithmeticExpr,
    ) -> Result<i64, error::Error> {
        Ok(expr.eval(self)?)
    }
}

const fn finish_script_result(mut result: ExecutionResult) -> ExecutionResult {
    if matches!(
        result.next_control_flow,
        ExecutionControlFlow::ReturnFromFunctionOrScript
    ) {
        result.next_control_flow = ExecutionControlFlow::Normal;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
    fn source_lookahead_does_not_consume_later_input() -> std::io::Result<()> {
        let shell: crate::Shell = crate::Shell::default();
        let comment = " ".repeat(MIN_SOURCE_LOOKAHEAD);
        let unit = format!("{{\n  #{comment}\n  :\n}}\n");
        let mut reader = std::io::Cursor::new(&unit);
        assert_eq!(
            shell
                .read_buffered_source_unit(&mut reader)?
                .map(|(_, lines)| lines),
            Some(4)
        );
        for tail in ["# later input\n", ": later command\n", "if\n"] {
            let mut reader = std::io::Cursor::new(format!("{unit}{tail}"));
            assert!(shell.read_buffered_source_unit(&mut reader)?.is_none());
            assert_eq!(reader.position(), 0);
        }
        Ok(())
    }
}
