//! I/O support for shell instances.

use std::io::Write;

use crate::{ExecutionParameters, error, extensions, ioutils, openfiles::OpenFile};

impl<SE: extensions::ShellExtensions> crate::Shell<SE> {
    /// Returns a value that can be used to write to the shell's currently configured
    /// standard output stream using `write!` et al.
    pub fn stdout(&self) -> impl std::io::Write + 'static {
        self.open_files.try_stdout().cloned().unwrap_or_else(|| {
            ioutils::FailingReaderWriter::new("standard output not available").into()
        })
    }

    /// Returns a value that can be used to write to the shell's currently configured
    /// standard error stream using `write!` et al.
    pub fn stderr(&self) -> impl std::io::Write + 'static {
        self.open_files.try_stderr().cloned().unwrap_or_else(|| {
            ioutils::FailingReaderWriter::new("standard error not available").into()
        })
    }

    /// Outputs `set -x` style trace output for a command. Intentionally does not return
    /// a result or error to avoid risk that a caller treats an error as fatal. Tracing
    /// failure should generally always be ignored to avoid interfering with execution
    /// flows.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to trace.
    pub(crate) async fn trace_command<S: AsRef<str>>(
        &mut self,
        params: &crate::interp::ExecutionParameters,
        command: S,
    ) {
        // Expand the PS4 prompt variable to get our prefix; any error it reports goes to the
        // command's stderr, as in bash.
        let mut prefix = self
            .as_mut()
            .expand_prompt_var("PS4", "", params)
            .await
            .unwrap_or_default();

        // Add additional depth-based prefixes using the first character of PS4.
        let additional_depth = self.call_stack.script_source_depth() + self.depth;
        if let Some(c) = prefix.chars().next() {
            for _ in 0..additional_depth {
                prefix.insert(0, c);
            }
        }

        // Resolve which file descriptor to use for tracing. We default to stderr,
        // but if BASH_XTRACEFD is set and refers to a valid file descriptor, use that instead.
        let trace_file = if let Some((_, xtracefd_var)) = self.env.get("BASH_XTRACEFD")
            && let Ok(fd) = xtracefd_var
                .value()
                .to_cow_str(self)
                .parse::<super::ShellFd>()
            && let Some(file) = self.open_files.try_fd(fd)
        {
            Some(file.clone())
        } else {
            params.try_stderr(self)
        };

        // If we have a valid trace file, write to it.
        if let Some(mut trace_file) = trace_file {
            let _ = writeln!(trace_file, "{prefix}{}", command.as_ref());
        }
    }

    /// Displays an error to an arbitrary writer.
    /// Use [`Self::display_error_to_file`] when the destination is an open shell file.
    pub fn display_error(
        &self,
        file: &mut impl std::io::Write,
        err: &error::Error,
    ) -> Result<(), error::Error> {
        self.display_error_impl(file, err, None)
    }

    /// Displays an error using the actual output destination's terminal status.
    pub fn display_error_to_file(
        &self,
        file: &mut OpenFile,
        err: &error::Error,
    ) -> Result<(), error::Error> {
        let is_terminal = file.is_terminal();
        self.display_error_impl(file, err, Some(is_terminal))
    }

    /// Displays an error to standard error after applying the execution
    /// parameters' file descriptor mappings.
    pub fn display_error_with_params(
        &self,
        params: &ExecutionParameters,
        err: &error::Error,
    ) -> Result<(), error::Error> {
        self.display_error_to_file(&mut params.stderr_file(self), err)
    }

    fn display_error_impl(
        &self,
        file: &mut impl std::io::Write,
        err: &error::Error,
        is_terminal: Option<bool>,
    ) -> Result<(), error::Error> {
        use crate::extensions::ErrorFormatter as _;
        let message = match is_terminal {
            Some(is_terminal) => {
                self.error_formatter
                    .format_error_for_output(err, self, is_terminal)
            }
            None => self.error_formatter.format_error(err, self),
        };
        write!(file, "{message}")?;
        Ok(())
    }

    /// Ends a subshell (a `( … )` command, or a pipeline stage that runs in a
    /// shell of its own) with its body's result, returning what leaves it:
    /// its exit status, and nothing else. An error is reported on the
    /// standard error `stderr` returns, if it's open, and its exit code is the
    /// status. Whatever else the result would do to a shell (exit it, return
    /// from a function, break a loop) ends the subshell alone.
    pub(crate) fn end_subshell(
        &self,
        result: Result<crate::ExecutionResult, error::Error>,
        stderr: impl FnOnce() -> Option<OpenFile>,
    ) -> crate::ExecutionResult {
        let exit_code = match result {
            Ok(result) => result.exit_code,
            Err(error) => {
                if let Some(mut stderr) = stderr() {
                    let _ = self.display_error_to_file(&mut stderr, &error);
                }
                crate::ExecutionExitCode::from(&error)
            }
        };
        crate::ExecutionResult::from(exit_code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Seek as _};

    #[derive(Clone, Default)]
    struct LegacyFormatter;

    impl extensions::ErrorFormatter for LegacyFormatter {
        fn format_error(
            &self,
            _error: &error::Error,
            _shell: &crate::Shell<impl extensions::ShellExtensions>,
        ) -> String {
            "custom diagnostic\n".to_owned()
        }
    }

    #[tokio::test]
    #[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
    async fn existing_formatters_work_for_known_and_arbitrary_outputs()
    -> Result<(), Box<dyn std::error::Error>> {
        type Extensions = extensions::ShellExtensionsImpl<LegacyFormatter>;
        let shell = crate::Shell::builder_with_extensions::<Extensions>()
            .profile(crate::ProfileLoadBehavior::Skip)
            .rc(crate::RcLoadBehavior::Skip)
            .build()
            .await?;
        let err = error::ErrorKind::Unimplemented("example").into();

        let mut buffer = Vec::new();
        shell.display_error(&mut buffer, &err)?;
        assert_eq!(buffer, b"custom diagnostic\n");

        let mut file = tempfile::tempfile()?;
        let mut destination = OpenFile::from(file.try_clone()?);
        shell.display_error_to_file(&mut destination, &err)?;
        file.rewind()?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        assert_eq!(text, "custom diagnostic\n");
        Ok(())
    }
}
