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

        let Some(pending) = context.shell.traps().foreground_wait_interrupt() else {
            return self.wait_for_jobs(&mut context).await;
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
                None => return result,
            },
        };

        // A trapped signal interrupts the wait, not the background jobs. Run
        // the trap after the wait has released its borrow of the job table.
        let exit_code = i32::try_from(interrupted)
            .ok()
            .and_then(|number| u8::try_from(128 + number).ok())
            .ok_or_else(|| error::ErrorKind::InvalidSignal(interrupted.to_string()))?;
        context.shell.set_last_exit_status(exit_code);
        let result = context
            .shell
            .invoke_trap_handler(interrupted, &context.params)
            .await?;
        if result.is_normal_flow() {
            Ok(ExecutionResult::new(exit_code))
        } else {
            Ok(result)
        }
    }
}

impl WaitCommand {
    async fn wait_for_jobs<SE: brush_core::ShellExtensions>(
        &self,
        context: &mut brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, brush_core::Error> {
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
            let jobs = context.shell.jobs_mut().wait_all().await?;

            if context.shell.options().enable_job_control {
                for job in jobs {
                    writeln!(context.stdout(), "{job}")?;
                }
            }
        }

        Ok(result)
    }
}
