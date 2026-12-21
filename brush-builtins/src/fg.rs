use std::io::Write;

use brush_core::{ExecutionResult, builtins, jobs, sys};

/// Move a specified job to the foreground.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct FgCommand {
    /// Job spec for the job to move to the foreground; if not specified, the current job is moved.
    #[arg(positional)]
    job_spec: Option<String>,
}

brush_winnow_args_adapter::impl_parse_args!(FgCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for FgCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        context.shell.jobs_mut().refresh_job_states()?;

        let job_id = match &self.job_spec {
            Some(job_spec) => context
                .shell
                .jobs_mut()
                .resolve_job_spec(job_spec)
                .map(|job| job.id),
            None => context.shell.jobs().current_job().map(|job| job.id),
        };

        let Some(job_id) = job_id else {
            match &self.job_spec {
                Some(job_spec) => writeln!(
                    context.stderr(),
                    "{}: {}: no such job",
                    context.command_name,
                    job_spec
                )?,
                None => writeln!(context.stderr(), "{}: no current job", context.command_name)?,
            }
            return Ok(ExecutionResult::general_error());
        };

        Self::run_in_foreground(context, job_id).await
    }
}

impl FgCommand {
    /// Moves the job with the given ID to the foreground and waits for it. If it stops, reports
    /// it with the marks that its stop gives.
    async fn run_in_foreground<SE: brush_core::ShellExtensions>(
        context: brush_core::ExecutionContext<'_, SE>,
        job_id: usize,
    ) -> Result<ExecutionResult, brush_core::Error> {
        let mut stdout = context.stdout();

        // Read interactive option before taking mutable borrow on jobs
        let is_interactive = context.shell.options().interactive;

        let Some(job) = context
            .shell
            .jobs_mut()
            .jobs
            .iter_mut()
            .find(|job| job.id == job_id)
        else {
            return Ok(ExecutionResult::general_error());
        };

        if job.has_terminated() {
            writeln!(
                context.stderr(),
                "{}: job has terminated",
                context.command_name
            )?;
            return Ok(ExecutionResult::general_error());
        }

        job.move_to_foreground()?;
        writeln!(stdout, "{}", job.command_line)?;

        let result = job.wait().await?;
        let stopped = matches!(job.state, jobs::JobState::Stopped);
        if is_interactive {
            sys::terminal::move_self_to_foreground()?;
        }

        if !stopped {
            context.shell.jobs_mut().forget_job(job_id);
            return Ok(result);
        }

        context.shell.jobs_mut().refresh_job_states()?;
        let mut stderr = context.stderr();
        if let Some(job) = context
            .shell
            .jobs_mut()
            .jobs
            .iter_mut()
            .find(|job| job.id == job_id)
        {
            // N.B. We use the '\r' to overwrite any ^Z output.
            writeln!(stderr, "\r{job}")?;
            job.mark_stop_reported();
        }

        Ok(result)
    }
}
