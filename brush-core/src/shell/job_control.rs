//! Job management for shell instances.

use std::io::Write;

use crate::{error, extensions, jobs};

/// Describes where an attempt to exit the shell comes from; see
/// [`Shell::check_jobs_before_exit`](crate::Shell::check_jobs_before_exit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitAttempt {
    /// A command being run (e.g., the `exit` builtin).
    Command,
    /// The end of the interactive shell's input, read in place of a command.
    EndOfInput,
}

impl<SE: extensions::ShellExtensions> crate::Shell<SE> {
    /// Checks for completed jobs in the shell, reporting any changes found.
    pub fn check_for_completed_jobs(&mut self) -> Result<(), error::Error> {
        let results = self.jobs.poll()?;

        if self.options.enable_job_control {
            for (job, _result) in results {
                writeln!(self.stderr(), "{job}")?;
            }
        }

        Ok(())
    }

    /// Checks whether an attempt to exit an interactive shell should be refused because of the
    /// jobs it would leave behind: stopped jobs, or (with the `checkjobs` option) running ones.
    /// If so, warns about them on stderr and returns `true`. A second attempt with no intervening
    /// command isn't refused. Non-interactive shells and subshells never refuse to exit.
    ///
    /// # Arguments
    ///
    /// * `attempt` - Where the attempt to exit comes from.
    pub fn check_jobs_before_exit(&mut self, attempt: ExitAttempt) -> Result<bool, error::Error> {
        if !self.options.interactive || self.is_subshell() {
            return Ok(false);
        }

        // A command runs as number `command_number`; end of input is read where the next
        // command would have been, so it's the next command's number that it shares.
        let next_command_number = match attempt {
            ExitAttempt::Command => self.command_number + 1,
            ExitAttempt::EndOfInput => self.command_number,
        };

        if self.exit_despite_jobs_at.take() == Some(self.command_number) {
            return Ok(false);
        }

        // Bring the jobs' states up to date first, e.g. for a stopped job that has since
        // been killed.
        self.check_for_completed_jobs()?;

        let check_running = self.options.check_jobs_before_exit;
        let any_in_state =
            |pred: fn(&jobs::JobState) -> bool| self.jobs.jobs.iter().any(|job| pred(&job.state));

        let message = if any_in_state(|state| matches!(state, jobs::JobState::Stopped)) {
            "There are stopped jobs."
        } else if check_running && any_in_state(|state| matches!(state, jobs::JobState::Running)) {
            "There are running jobs."
        } else {
            return Ok(false);
        };

        let mut stderr = self.stderr();
        writeln!(stderr, "exit")?;
        writeln!(stderr, "{message}")?;
        if check_running {
            for job in &self.jobs.jobs {
                writeln!(stderr, "{job}")?;
            }
        }

        self.exit_despite_jobs_at = Some(next_command_number);

        Ok(true)
    }
}
