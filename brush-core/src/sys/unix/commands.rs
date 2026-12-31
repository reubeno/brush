//! Command execution utilities.

pub use std::os::unix::process::CommandExt;
pub use std::os::unix::process::ExitStatusExt;

use command_fds::{CommandFdExt, FdMapping};

use crate::ShellFd;
use crate::error;
use crate::openfiles;

/// Replaces the current process with `command`. Returns only if that fails, with
/// the reason why.
pub(crate) fn exec(mut command: std::process::Command) -> std::io::Error {
    CommandExt::exec(&mut command)
}

/// Returns the standard stream for a process to have `file` as: the shell's own
/// output streams as they are, and any other file as a duplicate of its descriptor,
/// so that the shell's stdin can be an output stream of the process's (e.g., for
/// `>&0`), and a custom stream the process's too.
pub(crate) fn stdio_for(file: openfiles::OpenFile) -> std::io::Result<std::process::Stdio> {
    match file {
        openfiles::OpenFile::Stdout(s) => Ok(s.into()),
        openfiles::OpenFile::Stderr(s) => Ok(s.into()),
        file => Ok(file
            .try_clone_to_owned()
            .map_err(std::io::Error::other)?
            .into()),
    }
}

/// Extension trait for injecting file descriptors into commands.
pub trait CommandFdInjectionExt {
    /// Injects the given open files as file descriptors into the command.
    ///
    /// # Arguments
    ///
    /// * `open_files` - A mapping of child file descriptors to open files.
    fn inject_fds(
        &mut self,
        open_files: impl Iterator<Item = (ShellFd, openfiles::OpenFile)>,
    ) -> Result<(), error::Error>;
}

impl CommandFdInjectionExt for std::process::Command {
    fn inject_fds(
        &mut self,
        open_files: impl Iterator<Item = (ShellFd, openfiles::OpenFile)>,
    ) -> Result<(), error::Error> {
        let fd_mappings: Vec<FdMapping> = open_files
            .map(|(child_fd, open_file)| -> Result<FdMapping, error::Error> {
                let parent_fd = open_file.try_clone_to_owned()?;
                Ok(FdMapping {
                    child_fd,
                    parent_fd,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        if !fd_mappings.is_empty() {
            // `command_fds::CommandFdExt::fd_mappings` always installs a `pre_exec` closure,
            // which disables `std::process::Command`'s `posix_spawn` fast path even when empty.
            self.fd_mappings(fd_mappings)
                .map_err(|_e| error::ErrorKind::ChildCreationFailure)?;
        }

        Ok(())
    }
}

/// Extension trait for arranging for commands to take the foreground.
pub trait CommandFgControlExt {
    /// Arranges for the command to take the foreground when it is executed.
    fn take_foreground(&mut self);
    /// Arranges for the command to become a session leader when it is executed.
    fn lead_session(&mut self);
}

impl CommandFgControlExt for std::process::Command {
    fn take_foreground(&mut self) {
        // SAFETY:
        // This arranges for a provided function to run in the context of
        // the forked process before it exec's the target command. In general,
        // rust can't guarantee safety of code running in such a context.
        unsafe {
            self.pre_exec(pre_exec_take_foreground);
        }
    }

    fn lead_session(&mut self) {
        // SAFETY:
        // This arranges for a provided function to run in the context of
        // the forked process before it exec's the target command. In general,
        // rust can't guarantee safety of code running in such a context.
        unsafe {
            self.pre_exec(pre_exec_lead_session);
        }
    }
}

fn pre_exec_take_foreground() -> Result<(), std::io::Error> {
    use crate::sys;

    sys::terminal::move_self_to_foreground()?;
    Ok(())
}

fn pre_exec_lead_session() -> Result<(), std::io::Error> {
    if let Err(e) = nix::unistd::setsid() {
        return Err(std::io::Error::other(format!(
            "failed to become session leader: {e}"
        )));
    }

    #[cfg(not(target_os = "macos"))]
    let control = libc::TIOCSCTTY;
    #[cfg(target_os = "macos")]
    let control: u64 = libc::TIOCSCTTY.into();

    // SAFETY:
    // This is calling a libc function to set the controlling terminal.
    let result = unsafe { libc::ioctl(0, control, 0) };
    if result != 0 {
        return Err(std::io::Error::other("failed to set controlling terminal"));
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use std::io::{Read as _, Seek as _};

    use super::*;

    #[test]
    fn inject_fds_empty_spawns_command() -> anyhow::Result<()> {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "printf ok"]);
        cmd.inject_fds(std::iter::empty())?;

        let output = cmd.output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout, b"ok");
        Ok(())
    }

    #[test]
    fn inject_fds_maps_extra_fd() -> anyhow::Result<()> {
        let mut file = tempfile::tempfile()?;
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "printf hello >&3"]);
        cmd.inject_fds(std::iter::once((3, file.try_clone()?.into())))?;

        let status = cmd.status()?;
        assert!(status.success());

        file.rewind()?;
        let mut buf = String::new();
        file.read_to_string(&mut buf)?;
        assert_eq!(buf, "hello");
        Ok(())
    }
}
