use brush_core::{ExecutionResult, builtins};

/// Push a path onto the current directory stack.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct PushdCommand {
    /// Push the path without changing the current working directory.
    #[arg(short = 'n')]
    no_directory_change: bool,

    /// Directory to push on the directory stack. Without one, the top two
    /// directories on the stack are exchanged.
    #[arg(positional, allow_negative_numbers)]
    dir: Option<PushdArg>,
}

#[derive(Debug)]
enum PushdArg {
    Plus(usize),
    Minus(usize),
    Dir(String),
}

impl PushdArg {
    const fn resolve(&self, len: usize) -> Option<usize> {
        match *self {
            Self::Plus(n) if n < len => Some(n),
            Self::Minus(n) if n < len => Some(len - 1 - n),
            _ => None,
        }
    }
}

impl winnow_args::FromArg for PushdArg {
    fn from_arg(value: &winnow_args::BStr) -> Result<Self, winnow_args::error::BoxError> {
        let value = std::str::from_utf8(value)?;

        if let Some(index) = value.strip_prefix('+') {
            return Ok(Self::Plus(index.parse()?));
        }

        if let Some(index) = value.strip_prefix('-') {
            return Ok(Self::Minus(index.parse()?));
        }

        Ok(Self::Dir(value.to_owned()))
    }
}

impl std::fmt::Display for PushdArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plus(n) => write!(f, "+{n}"),
            Self::Minus(n) => write!(f, "-{n}"),
            Self::Dir(d) => f.write_str(d),
        }
    }
}

brush_winnow_args_adapter::impl_parse_args!(PushdCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for PushdCommand {
    type Error = crate::dirs::DirError;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        match &self.dir {
            Some(PushdArg::Dir(dir)) => {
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
            }
            Some(arg @ (PushdArg::Plus(_) | PushdArg::Minus(_))) => {
                // The stack excludes the current directory, so the full
                // listing is the current directory followed by the stack
                // from top to bottom.
                let len = context.shell.directory_stack().len() + 1;
                let Some(i) = arg.resolve(len) else {
                    return Err(crate::dirs::DirError::StackIndexOutOfRange(arg.to_string()));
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

        // Display dirs.
        let dirs_cmd = crate::dirs::DirsCommand::default();
        // The change to the stack decides the status, not the listing.
        let _ = dirs_cmd.execute(context).await?;

        Ok(ExecutionResult::success())
    }
}
