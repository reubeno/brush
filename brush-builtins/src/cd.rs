use std::io::Write;
use std::path::{Component, Path, PathBuf};

use brush_core::{ExecutionResult, builtins, error, sys};

/// Change the current shell working directory.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct CdCommand {
    /// Force following symlinks.
    #[arg(short = 'L', overrides = "-P")]
    force_follow_symlinks: bool,

    /// Use physical dir structure without following symlinks.
    #[arg(short = 'P', overrides = "-L")]
    use_physical_dir: bool,

    /// Exit with non zero exit status if current working directory resolution fails.
    #[arg(short = 'e')]
    exit_on_failed_cwd_resolution: bool,

    /// Show file with extended attributes as a dir with extended
    /// attributes.
    #[arg(short = '@')]
    file_with_xattr_as_dir: bool,

    /// By default it is the value of the HOME shell variable. If `TARGET_DIR` is "-", it is
    /// converted to $OLDPWD.
    #[arg(positional, stop_flags)]
    target_dir: Option<PathBuf>,
}

brush_winnow_args_adapter::impl_parse_args!(CdCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for CdCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        // TODO(cd): implement 'cd -@'
        if self.file_with_xattr_as_dir {
            return error::unimp("cd -@");
        }

        let physical = self.use_physical_dir
            || context
                .shell
                .options()
                .do_not_resolve_symlinks_when_changing_dir;

        let mut should_print = false;
        let mut target_dir = if let Some(target_dir) = &self.target_dir {
            // `cd -', equivalent to `cd $OLDPWD'
            if target_dir.as_os_str() == "-" {
                should_print = true;
                if let Some(oldpwd) = context.shell.env_str("OLDPWD") {
                    PathBuf::from(oldpwd.to_string())
                } else {
                    writeln!(context.stderr(), "OLDPWD not set")?;
                    return Ok(ExecutionResult::general_error());
                }
            } else if let Some(found) = find_in_cdpath(context.shell, target_dir, physical) {
                should_print = true;
                found
            } else {
                // TODO(cd): remove clone, and use temporary lifetime extension after rust 1.75
                target_dir.clone()
            }
        // `cd' without arguments is equivalent to `cd $HOME'
        } else {
            if let Some(home_var) = context.shell.env_str("HOME") {
                PathBuf::from(home_var.to_string())
            } else {
                writeln!(context.stderr(), "HOME not set")?;
                return Ok(ExecutionResult::general_error());
            }
        };

        if physical {
            // -e is only relevant in physical mode.
            if self.exit_on_failed_cwd_resolution {
                return error::unimp("cd -e");
            }

            target_dir = context.shell.absolute_path(target_dir).canonicalize()?;
        }

        context.shell.set_working_dir(&target_dir)?;

        // Bash compatibility
        // https://www.gnu.org/software/bash/manual/bash.html#index-cd
        // If a non-empty directory name from CDPATH is used, or if '-' is the first argument, and
        // the directory change is successful, the absolute pathname of the new working
        // directory is written to the standard output.
        if should_print {
            writeln!(
                context.stdout(),
                "{}",
                context.shell.working_dir().display()
            )?;
        }

        Ok(ExecutionResult::success())
    }
}

/// Looks for `target_dir` under the directories that `CDPATH` lists. Returns the directory to
/// change to if a non-empty entry supplied it.
fn find_in_cdpath(
    shell: &brush_core::Shell<impl brush_core::ShellExtensions>,
    target_dir: &Path,
    physical: bool,
) -> Option<PathBuf> {
    // A name that is absolute, or that starts with `.` or `..`, isn't looked up.
    if !matches!(target_dir.components().next(), Some(Component::Normal(_))) {
        return None;
    }

    let cdpath = shell.env_str("CDPATH")?;
    for entry in sys::fs::split_paths(cdpath.as_ref()) {
        let path = entry.join(target_dir);
        // In logical mode, `..` is resolved before the directory is looked for.
        let candidate = if physical {
            shell.absolute_path(path)
        } else if parents_exist(&shell.absolute_path(&path)) {
            shell.logical_absolute_path(path)
        } else {
            continue;
        };
        if candidate.is_dir() {
            // An empty entry stands for the current directory.
            return (!entry.as_os_str().is_empty()).then_some(candidate);
        }
    }

    None
}

/// Whether every `..` in `path` steps out of a directory that exists. Bash rejects a path
/// otherwise, rather than dropping the name along with the `..`.
fn parents_exist(path: &Path) -> bool {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir {
            if !prefix.is_dir() {
                return false;
            }
            prefix.pop();
        } else {
            prefix.push(component);
        }
    }

    true
}
