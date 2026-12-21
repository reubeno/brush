//! Job management for shell instances.

use std::io::Write;

use crate::{error, extensions};

impl<SE: extensions::ShellExtensions> crate::Shell<SE> {
    /// Checks for completed jobs in the shell, reporting any changes found.
    pub fn check_for_completed_jobs(&mut self) -> Result<(), error::Error> {
        let results = self.jobs.poll()?;

        for (job, result) in &results {
            if let (Some(pid), Ok(result)) = (job.last_stage_process_id(), result) {
                self.keep_ended_process_status(pid, result.exit_code);
            }
        }

        if !self.options.enable_job_control {
            return Ok(());
        }

        for (job, _result) in results {
            writeln!(self.stderr(), "{job}")?;
        }

        let mut stderr = self.stderr();
        for job in self
            .jobs
            .jobs
            .iter_mut()
            .filter(|job| job.has_unreported_stop())
        {
            writeln!(stderr, "{job}")?;
            job.mark_stop_reported();
        }

        Ok(())
    }
}
