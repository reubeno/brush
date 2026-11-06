use brush_core::{ExecutionResult, builtins};
use brush_core::{write_async, writeln_async};
use winnow_args::value::Signed;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DirError {
    /// Directory stack is empty.
    #[error("directory stack is empty")]
    DirStackEmpty,

    /// There is no other directory to exchange with the current one.
    #[error("no other directory")]
    NoOtherDirectory,

    /// A shell error occurred.
    #[error(transparent)]
    ShellError(#[from] brush_core::Error),
}

impl From<&DirError> for brush_core::ExecutionExitCode {
    fn from(value: &DirError) -> Self {
        match value {
            DirError::DirStackEmpty | DirError::NoOtherDirectory => Self::GeneralError,
            DirError::ShellError(e) => e.into(),
        }
    }
}

impl brush_core::BuiltinError for DirError {}

/// Manage the current directory stack.
#[derive(Default, winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct DirsCommand {
    /// Clear the directory stack.
    #[arg(short = 'c')]
    clear: bool,

    /// Don't tilde-shorten paths.
    #[arg(short = 'l')]
    tilde_long: bool,

    /// Print one directory per line instead of all on one line.
    #[arg(short = 'p')]
    print_one_per_line: bool,

    /// Print one directory per line with its index.
    #[arg(short = 'v')]
    print_one_per_line_with_index: bool,

    /// Show only one entry: `+N` from the left, `-N` from the right. If
    /// repeated, the last one is used.
    #[arg(positional, numeric, value_name = "INDEX")]
    indices: Vec<Signed<usize>>,

    /// Words after `--`, ignored as in bash.
    #[arg(positional, double_dash = "required", value_name = "ARG", hide)]
    _ignored: Vec<String>,
}

/// Returns the position that `index` refers to in a list of `len` directories,
/// or `None` if it's out of range.
const fn resolve(index: Signed<usize>, len: usize) -> Option<usize> {
    match index {
        Signed::Plus(n) if n < len => Some(n),
        Signed::Minus(n) if n < len => Some(len - 1 - n),
        _ => None,
    }
}

brush_winnow_args_adapter::impl_parse_args!(DirsCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for DirsCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        if self.clear {
            context.shell.directory_stack_mut().clear();
        } else {
            let dirs = vec![context.shell.working_dir()]
                .into_iter()
                .chain(
                    context
                        .shell
                        .directory_stack()
                        .iter()
                        .rev()
                        .map(|p| p.as_path()),
                )
                .collect::<Vec<_>>();

            // Like bash, only check the last index.
            let shown = if let Some(&index) = self.indices.last() {
                let Some(i) = resolve(index, dirs.len()) else {
                    let (sign, n) = match index {
                        Signed::Plus(n) => ('+', n),
                        Signed::Minus(n) => ('-', n),
                    };
                    writeln_async!(
                        context.stderr_async(),
                        "{}: {sign}{n}: directory stack index out of range",
                        context.command_name
                    )
                    .await?;
                    return Ok(ExecutionResult::general_error());
                };
                i..i + 1
            } else {
                0..dirs.len()
            };

            let one_per_line = self.print_one_per_line || self.print_one_per_line_with_index;

            for i in shown.clone() {
                let dir = dirs[i];

                if !one_per_line && i > shown.start {
                    write_async!(context.stdout_async(), " ").await?;
                }

                if self.print_one_per_line_with_index {
                    write_async!(context.stdout_async(), "{i:2}  ").await?;
                }

                let mut dir_str = dir.to_string_lossy().to_string();

                if !self.tilde_long {
                    dir_str = context.shell.tilde_shorten(dir_str);
                }

                write_async!(context.stdout_async(), "{dir_str}").await?;

                if one_per_line || i + 1 == shown.end {
                    writeln_async!(context.stdout_async()).await?;
                }
            }

            return Ok(ExecutionResult::success());
        }

        Ok(ExecutionResult::success())
    }
}
