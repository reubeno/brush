//! Job management for shell instances.

use std::io::Write;

use crate::{error, extensions, jobs};

impl<SE: extensions::ShellExtensions> crate::Shell<SE> {
    /// Checks for completed jobs in the shell, reporting any changes found.
    pub fn check_for_completed_jobs(&mut self) -> Result<(), error::Error> {
        let running_job_ids: Vec<usize> = self
            .jobs
            .jobs
            .iter()
            .filter(|job| matches!(job.state, jobs::JobState::Running))
            .map(|job| job.id)
            .collect();

        let results = self.jobs.poll()?;

        if !self.options.enable_job_control {
            return Ok(());
        }

        for (job, _result) in results {
            writeln!(self.stderr(), "{job}")?;
        }

        for job in self.jobs.jobs.iter().filter(|job| {
            running_job_ids.contains(&job.id) && matches!(job.state, jobs::JobState::Stopped)
        }) {
            writeln!(self.stderr(), "{job}")?;
        }

        Ok(())
    }
}
