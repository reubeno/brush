use brush_core::{ExecutionResult, builtins};
use winnow_args::value::Signed;

/// Push a path onto the current directory stack.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct PushdCommand {
    /// Push the path without changing the current working directory.
    #[arg(short = 'n')]
    no_directory_change: bool,

    /// Stack index to rotate to: `+N` from the left, `-N` from the right.
    /// Without an operand, the top two directories are exchanged.
    #[arg(
        positional,
        numeric,
        value_name = "INDEX",
        conflicts("path", "literal_dir")
    )]
    index: Option<Signed<usize>>,

    /// Directory to push on the directory stack.
    #[arg(positional, conflicts("literal_dir"))]
    path: Option<String>,

    /// A directory given after `--`. As in bash, `+N` and `-N` are then
    /// literal directory names rather than stack indices.
    #[arg(positional, double_dash = "required", hide)]
    literal_dir: Option<String>,
}

fn resolve(index: &Signed<usize>, len: usize) -> Option<usize> {
    match index {
        Signed::Plus(n) if *n < len => Some(*n),
        Signed::Minus(n) if *n < len => Some(len - 1 - n),
        _ => None,
    }
}

fn spelling(index: &Signed<usize>) -> String {
    match index {
        Signed::Plus(n) => format!("+{n}"),
        Signed::Minus(n) => format!("-{n}"),
    }
}

brush_winnow_args_adapter::impl_parse_args!(PushdCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for PushdCommand {
    type Error = crate::dirs::DirError;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        match self.index.as_ref() {
            Some(index) => {
                // The stack excludes the current directory, so the full
                // listing is the current directory followed by the stack
                // from top to bottom.
                let len = context.shell.directory_stack().len() + 1;
                let Some(i) = resolve(index, len) else {
                    return Err(crate::dirs::DirError::StackIndexOutOfRange(spelling(index)));
                };

                // -n leaves the stack and the current directory alone.
                if self.no_directory_change {
                    return Ok(ExecutionResult::success());
                }

                if i != 0 {
                    let cwd = context.shell.working_dir().to_path_buf();
                    let mut full: Vec<std::path::PathBuf> = std::iter::once(cwd)
                        .chain(context.shell.directory_stack().iter().rev().cloned())
                        .collect();

                    full.rotate_left(i);
                    let new_cwd = full.remove(0);

                    // Change directory first so a failure leaves the stack intact.
                    context.shell.set_working_dir(&new_cwd)?;

                    let stack = context.shell.directory_stack_mut();
                    stack.clear();
                    stack.extend(full.into_iter().rev());
                }
            }
            None => {
                if let Some(dir) = self.path.as_deref().or(self.literal_dir.as_deref()) {
                    if self.no_directory_change {
                        context
                            .shell
                            .directory_stack_mut()
                            .push(std::path::PathBuf::from(dir));
                    } else {
                        let prev_working_dir = context.shell.working_dir().to_path_buf();

                        let dir = std::path::Path::new(dir);
                        context.shell.set_working_dir(dir)?;

                        context.shell.directory_stack_mut().push(prev_working_dir);
                    }
                } else {
                    // With no directory, exchange the current directory with the one on top of
                    // the stack.
                    let Some(top) = context.shell.directory_stack().last().cloned() else {
                        return Err(crate::dirs::DirError::NoOtherDirectory);
                    };

                    // As in bash, -n leaves both the stack and the current directory alone here.
                    if self.no_directory_change {
                        return Ok(ExecutionResult::success());
                    }

                    let prev_working_dir = context.shell.working_dir().to_path_buf();
                    context.shell.set_working_dir(&top)?;

                    let stack = context.shell.directory_stack_mut();
                    stack.pop();
                    stack.push(prev_working_dir);
                }
            }
        }

        // Display dirs.
        let dirs_cmd = crate::dirs::DirsCommand::default();
        // The change to the stack decides the status, not the listing.
        let _ = dirs_cmd.execute(context).await?;

        Ok(ExecutionResult::success())
    }
}
