use brush_core::{ExecutionExitCode, ExecutionResult, builtins, error, history};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

/// Query or manipulate the shell's command history.
// TODO(history): Evaluate which of the options conflict with each other.
#[derive(winnow_args::Args)]
#[arg(
    group("anrw", message = "cannot use more than one of -anrw"),
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct HistoryCommand {
    /// Clears all history.
    #[arg(short = 'c')]
    clear_history: bool,

    /// Deletes the history entry at the given offset. Positive offsets are relative to the
    /// beginning of the history, while negative offsets are relative to the end of the history.
    #[arg(short = 'd', value_name = "OFFSET", allow_negative_numbers)]
    delete_offset: Option<i64>,

    /// Appends the history from the current session to the history file. The
    /// first argument names the file, if given.
    #[arg(short = 'a', group = "anrw")]
    append_session_to_file: bool,

    /// Appends any remaining history from the history file to the current session. The
    /// first argument names the file, if given.
    #[arg(short = 'n', group = "anrw")]
    append_rest_of_file_to_session: bool,

    /// Appends the history from the history file to the current session. The first
    /// argument names the file, if given.
    #[arg(short = 'r', group = "anrw")]
    append_file_to_session: bool,

    /// Replaces the history file with the current session history. The first
    /// argument names the file, if given.
    #[arg(short = 'w', group = "anrw")]
    write_session_to_file: bool,

    /// History-expands positional arguments and displays them.
    #[arg(short = 'p')]
    expand: bool,

    /// Appends positional arguments as an entry in the current session.
    #[arg(short = 's')]
    append: bool,

    /// Arguments.
    #[arg(positional, double_dash = "automatic", allow_negative_numbers)]
    args: Vec<String>,
}

struct HistoryConfig {
    default_history_file_path: Option<PathBuf>,
    shell_name: Option<String>,
    time_format: Option<String>,
}

brush_winnow_args_adapter::impl_parse_args!(HistoryCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for HistoryCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        // Retrieve the shell's history config while we still can.
        let config = HistoryConfig {
            default_history_file_path: context.shell.history_file_path(),
            shell_name: context
                .shell
                .current_shell_name()
                .filter(|name| !name.is_empty())
                .map(std::borrow::Cow::into_owned),
            time_format: context.shell.history_time_format(),
        };

        let stdout = context.stdout();
        let stderr = context.stderr();

        if let Some(history) = context.shell.history_mut() {
            self.execute_with_history(history, &config, stdout, stderr)
        } else {
            Err(brush_core::ErrorKind::HistoryNotEnabled.into())
        }
    }
}

impl HistoryCommand {
    #[expect(clippy::cast_possible_wrap)]
    #[expect(clippy::cast_possible_truncation)]
    #[expect(clippy::cast_sign_loss)]
    fn execute_with_history(
        &self,
        history: &mut history::History,
        config: &HistoryConfig,
        stdout: impl Write,
        mut stderr: impl Write,
    ) -> Result<ExecutionResult, brush_core::Error> {
        if self.clear_history {
            history.clear()?;
        }

        if let Some(offset) = self.delete_offset {
            if offset == 0 {
                writeln!(stderr, "cannot delete history item at offset 0")?;
                return Ok(ExecutionExitCode::InvalidUsage.into());
            }

            if offset > 0 {
                // Convert to 0-based index.
                let index = (offset - 1) as usize;
                if !history.remove_nth_item(index) {
                    writeln!(stderr, "index past end of history")?;
                    return Ok(ExecutionExitCode::InvalidUsage.into());
                }
            } else {
                let count = history.count() as i64;
                let index = count + offset;
                if index < 0 {
                    writeln!(stderr, "index before beginning of history")?;
                    return Ok(ExecutionExitCode::InvalidUsage.into());
                }

                let _ = history.remove_nth_item(index as usize);
            }

            return Ok(ExecutionResult::success());
        }

        if self.append_session_to_file {
            match self.history_file_path(config) {
                Some(file_path) => {
                    history.flush(
                        file_path,
                        true,                         /* append? */
                        true,                         /* unsaved items only */
                        config.time_format.is_some(), /* write timestamps? */
                    )?;
                }
                None => {
                    write_missing_histfile_diagnostic(&mut stderr, config.shell_name.as_deref())?;
                }
            }

            return Ok(ExecutionResult::success());
        }

        if self.append_rest_of_file_to_session {
            return error::unimp("history -n is not yet implemented");
        }

        if self.append_file_to_session {
            return error::unimp("history -r is not yet implemented");
        }

        if self.write_session_to_file {
            match self.history_file_path(config) {
                Some(file_path) => {
                    history.flush(
                        file_path,
                        false,                        /* append? */
                        false,                        /* unsaved items only? */
                        config.time_format.is_some(), /* write timestamps? */
                    )?;
                }
                None => {
                    write_missing_histfile_diagnostic(&mut stderr, config.shell_name.as_deref())?;
                }
            }

            return Ok(ExecutionResult::success());
        }

        // With -s, -p only expands the entry; history expansion isn't implemented.
        if self.append {
            history.add(history::Item::new(self.args.join(" ")))?;
            return Ok(ExecutionResult::success());
        }

        if self.expand {
            return error::unimp("history -p is not yet implemented");
        }

        let max_entries: Option<usize> = if let Some(arg) = self.args.first() {
            Some(brush_core::int_utils::parse(arg.as_str(), 10)?)
        } else {
            None
        };

        display_history(history, config, max_entries, stdout, stderr)?;

        Ok(ExecutionResult::success())
    }

    /// The file named by the first argument, or else the shell's history file.
    fn history_file_path<'a>(&'a self, config: &'a HistoryConfig) -> Option<&'a Path> {
        match self.args.first() {
            Some(file_path) => Some(Path::new(file_path)),
            None => config
                .default_history_file_path
                .as_deref()
                .filter(|path| !path.as_os_str().is_empty()),
        }
    }
}

fn write_missing_histfile_diagnostic(
    stderr: &mut impl Write,
    shell_name: Option<&str>,
) -> Result<(), std::io::Error> {
    if let Some(shell_name) = shell_name {
        writeln!(
            stderr,
            "{shell_name}: history: HISTFILE: parameter null or not set"
        )
    } else {
        writeln!(stderr, "history: HISTFILE: parameter null or not set")
    }
}

fn display_history(
    history: &history::History,
    config: &HistoryConfig,
    max_entries: Option<usize>,
    mut stdout: impl Write,
    _stderr: impl Write,
) -> Result<(), brush_core::Error> {
    let item_count = history.count();
    // Asking for more entries than there are shows them all.
    let skip_count = item_count.saturating_sub(max_entries.unwrap_or(item_count));

    for (i, item) in history.iter().skip(skip_count).enumerate() {
        let mut formatted_timestamp = String::new();

        if let Some(timestamp) = item.timestamp {
            if let Some(time_format) = &config.time_format {
                formatted_timestamp = timestamp.format_local(time_format);
            }
        }

        // Output format is something like:
        //     1  echo hello world
        std::writeln!(
            stdout,
            "{:>5}  {formatted_timestamp}{}",
            skip_count + i + 1,
            item.command_line
        )?;
    }

    Ok(())
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use anyhow::Result;
    use brush_core::builtins::{Invocation, ParseArgs};
    use pretty_assertions::assert_eq;

    fn parse(words: &[&str]) -> Result<HistoryCommand> {
        Ok(<HistoryCommand as ParseArgs>::parse(Invocation::new(
            "history",
            words.iter().copied(),
        ))?)
    }

    #[test]
    fn test_parse_dash_a() -> Result<()> {
        let config = HistoryConfig {
            default_history_file_path: Some(PathBuf::from("default")),
            shell_name: None,
            time_format: None,
        };

        let cmd = parse(&["5"])?;
        assert!(!cmd.append_session_to_file);

        let cmd = parse(&["-a"])?;
        assert!(cmd.append_session_to_file);
        assert_eq!(cmd.history_file_path(&config), Some(Path::new("default")));

        for words in [
            &["-a", "token"][..],
            &["-a", "--", "token"],
            &["-ac", "token"],
        ] {
            let cmd = parse(words)?;
            assert!(cmd.append_session_to_file);
            assert_eq!(cmd.history_file_path(&config), Some(Path::new("token")));
        }

        assert!(parse(&["-atoken"]).is_err());

        Ok(())
    }

    #[test]
    fn test_empty_default_history_file_path_is_unset() -> Result<()> {
        let config = HistoryConfig {
            default_history_file_path: Some(PathBuf::from("")),
            shell_name: None,
            time_format: None,
        };

        let cmd = parse(&["-a"])?;
        assert_eq!(cmd.history_file_path(&config), None);

        Ok(())
    }

    #[test]
    fn test_explicit_empty_history_file_path_is_authoritative() -> Result<()> {
        let config = HistoryConfig {
            default_history_file_path: Some(PathBuf::from("default-history")),
            shell_name: None,
            time_format: None,
        };

        let cmd = parse(&["-a", ""])?;
        assert_eq!(cmd.history_file_path(&config), Some(Path::new("")));

        Ok(())
    }

    #[test]
    fn test_missing_histfile_diagnostic_without_shell_name() -> Result<()> {
        let mut stderr = Vec::new();
        write_missing_histfile_diagnostic(&mut stderr, None)?;
        assert_eq!(
            String::from_utf8(stderr)?,
            "history: HISTFILE: parameter null or not set\n"
        );

        Ok(())
    }

    #[test]
    fn test_missing_histfile_diagnostic_with_shell_name() -> Result<()> {
        let mut stderr = Vec::new();
        write_missing_histfile_diagnostic(&mut stderr, Some("custom-sh"))?;
        assert_eq!(
            String::from_utf8(stderr)?,
            "custom-sh: history: HISTFILE: parameter null or not set\n"
        );

        Ok(())
    }
}
