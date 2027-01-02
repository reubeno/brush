use std::io::Write;

use brush_core::{ExecutionExitCode, ExecutionResult, builtins, error};

/// Wait for jobs to terminate.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct WaitCommand {
    /// Wait for specified job to terminate (instead of change status).
    #[arg(short = 'f')]
    wait_for_terminate: bool,

    /// Wait for a single job to change status; if jobs are specified, waits for
    /// the first to change status, and otherwise waits for the next change.
    #[arg(short = 'n')]
    wait_for_first_or_next: bool,

    /// Name of variable to receive the job ID of the job whose status is indicated.
    #[arg(short = 'p', value_name = "VAR_NAME")]
    variable_to_receive_id: Option<String>,

    /// Process IDs or job specs to wait for.
    #[arg(positional)]
    ids: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(WaitCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for WaitCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        mut context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        if self.wait_for_terminate {
            return error::unimp("wait -f");
        }
        if self.wait_for_first_or_next {
            return error::unimp("wait -n");
        }
        if self.variable_to_receive_id.is_some() {
            return error::unimp("wait -p");
        }

        if context.shell.is_subshell() {
            let result = self.wait_for_jobs(&mut context).await?;
            return self.finish_wait(&mut context, result);
        }
        let Some(pending) = context.shell.traps().watch_wait_traps()? else {
            let result = self.wait_for_jobs(&mut context).await?;
            return self.finish_wait(&mut context, result);
        };
        let signal = async {
            loop {
                if let Some(signal) = pending() {
                    break signal;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let interrupted = tokio::select! {
            biased;
            signal = signal => signal,
            result = self.wait_for_jobs(&mut context) => match pending() {
                Some(signal) => signal,
                None => return self.finish_wait(&mut context, result?),
            },
        };

        self.set_wait_interrupted(context.shell.jobs_mut(), true);
        // Release the job-table borrow before running the trap. A later wait
        // can still collect the background job's result.
        context
            .shell
            .finish_interrupted_wait(interrupted, &context.params)
            .await
    }
}

impl WaitCommand {
    async fn wait_for_jobs<SE: brush_core::ShellExtensions>(
        &self,
        context: &mut brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, error::Error> {
        let mut result = ExecutionResult::success();

        if !self.ids.is_empty() {
            for id in &self.ids {
                if id.starts_with('%') {
                    // It's a job spec.
                    if let Some(job) = context.shell.jobs_mut().resolve_job_spec(id) {
                        // Take the job's status, but not its control flow: an `exit` in a
                        // background job ends only that job.
                        result = job.wait().await?.exit_code.into();
                    } else {
                        writeln!(
                            context.stderr(),
                            "{}: no such job: {}",
                            context.command_name,
                            id
                        )?;

                        result = ExecutionExitCode::GeneralError.into();
                    }
                } else {
                    // It's a process ID.
                    return error::unimp("wait with process IDs");
                }
            }
        } else {
            // Wait for all jobs.
            context.shell.jobs_mut().wait_for_all().await?;
        }

        Ok(result)
    }

    fn set_wait_interrupted(&self, jobs: &mut brush_core::jobs::JobManager, interrupted: bool) {
        if self.ids.is_empty() {
            for job in &mut jobs.jobs {
                job.set_wait_interrupted(interrupted);
            }
        } else {
            for id in &self.ids {
                if let Some(job) = jobs.resolve_job_spec(id) {
                    job.set_wait_interrupted(interrupted);
                }
            }
        }
    }

    fn finish_wait(
        &self,
        context: &mut brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
        result: ExecutionResult,
    ) -> Result<ExecutionResult, error::Error> {
        self.set_wait_interrupted(context.shell.jobs_mut(), false);
        if self.ids.is_empty() {
            let jobs = context.shell.jobs_mut().take_completed_jobs();
            if context.shell.options().enable_job_control {
                for job in jobs {
                    writeln!(context.stdout(), "{job}")?;
                }
            }
        }
        Ok(result)
    }
}
