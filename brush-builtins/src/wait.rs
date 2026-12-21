use std::io::Write;

use brush_core::{
    ExecutionContext, ExecutionExitCode, ExecutionResult, builtins, error,
    jobs::{Job, JobManager, JobState},
};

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

/// What an operand of `wait` names.
enum Operand<'a> {
    /// A job of the shell's.
    Job(&'a mut Job),
    /// A job spec that names no job.
    NoSuchJob,
    /// A process ID that's no job's.
    NotAChild,
    /// Neither a process ID nor a job spec.
    Invalid,
}

impl<'a> Operand<'a> {
    /// Resolves an operand to the job it names, if any.
    fn resolve(jobs: &'a mut JobManager, operand: &str) -> Self {
        if operand.starts_with('%') {
            return jobs
                .resolve_job_spec(operand)
                .map_or(Self::NoSuchJob, Self::Job);
        }

        if operand.is_empty() || !operand.bytes().all(|byte| byte.is_ascii_digit()) {
            return Self::Invalid;
        }

        let Ok(pid) = operand.parse() else {
            return Self::Invalid;
        };

        if let Some(index) = jobs
            .jobs
            .iter()
            .position(|job| job.process_ids().any(|job_pid| job_pid == pid))
        {
            return Self::Job(&mut jobs.jobs[index]);
        }

        Self::NotAChild
    }
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for WaitCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        if !context.shell.options().interactive {
            return self.wait(context).await;
        }

        let wait = self.wait(context);
        tokio::pin!(wait);

        tokio::select! {
            result = &mut wait => result,
            _ = brush_core::sys::signal::await_ctrl_c() => Ok(ExecutionExitCode::Interrupted.into()),
        }
    }
}

impl WaitCommand {
    /// Waits as the options and operands say.
    async fn wait<SE: brush_core::ShellExtensions>(
        self,
        context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, brush_core::Error> {
        context.shell.jobs_mut().refresh_job_states()?;

        if self.wait_for_terminate {
            return error::unimp("wait -f");
        }
        if self.variable_to_receive_id.is_some() {
            return error::unimp("wait -p");
        }
        if self.wait_for_first_or_next {
            return self.wait_for_first(context).await;
        }
        if self.ids.is_empty() {
            return Self::wait_for_all(context).await;
        }

        let mut result = ExecutionResult::success();

        for id in &self.ids {
            context.shell.jobs_mut().refresh_job_states()?;
            let ended_exit_code = Self::ended_exit_code(&context, id);
            result = match Operand::resolve(context.shell.jobs_mut(), id) {
                // Take the job's status, but not its control flow: an `exit` in a
                // background job ends only that job.
                Operand::Job(job) => {
                    let status_returned = matches!(job.state, JobState::Done);
                    let job_id = job.id;
                    let result = job.wait().await?.exit_code.into();
                    if status_returned && is_process_id(id) {
                        Self::forget_job(context.shell, job_id);
                    }
                    result
                }
                Operand::NotAChild if ended_exit_code.is_some() => {
                    ended_exit_code.map_or_else(ExecutionResult::success, Into::into)
                }
                Operand::NoSuchJob => {
                    writeln!(
                        context.stderr(),
                        "{}: {id}: no such job",
                        context.command_name
                    )?;
                    ExecutionExitCode::NotFound.into()
                }
                Operand::NotAChild => {
                    writeln!(
                        context.stderr(),
                        "{}: pid {id} is not a child of this shell",
                        context.command_name
                    )?;
                    ExecutionExitCode::NotFound.into()
                }
                Operand::Invalid => {
                    writeln!(
                        context.stderr(),
                        "{}: `{id}': not a pid or valid job spec",
                        context.command_name
                    )?;
                    ExecutionExitCode::GeneralError.into()
                }
            };
        }

        Ok(result)
    }

    /// Returns the exit code that the shell kept for the process that an operand names, if the
    /// operand is a process ID and the shell kept one.
    fn ended_exit_code<SE: brush_core::ShellExtensions>(
        context: &ExecutionContext<'_, SE>,
        operand: &str,
    ) -> Option<ExecutionExitCode> {
        if !is_process_id(operand) {
            return None;
        }

        let pid = operand.parse().ok()?;
        if context
            .shell
            .jobs()
            .jobs
            .iter()
            .any(|job| job.process_ids().any(|job_pid| job_pid == pid))
        {
            return None;
        }

        context.shell.ended_process_status(pid)
    }

    /// Stops managing a job whose status was returned again; keeps the exit code of its last
    /// stage, so that `wait PID` can give it again.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `job_id` - The ID of the job.
    fn forget_job<SE: brush_core::ShellExtensions>(
        shell: &mut brush_core::Shell<SE>,
        job_id: usize,
    ) {
        let Some(job) = shell.jobs_mut().forget_job(job_id) else {
            return;
        };
        if let Some((pid, exit_code)) = job.last_stage_status() {
            shell.keep_ended_process_status(pid, exit_code);
        }
    }

    /// Waits for all jobs.
    async fn wait_for_all<SE: brush_core::ShellExtensions>(
        context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, brush_core::Error> {
        let jobs = context.shell.jobs_mut().wait_all().await?;
        context.shell.forget_ended_process_statuses();

        if context.shell.options().enable_job_control {
            for job in jobs {
                writeln!(context.stdout(), "{job}")?;
            }
        }

        Ok(ExecutionResult::success())
    }

    /// Waits for the first of the jobs the operands name, or of all jobs if there are no
    /// operands, to complete; returns 127 if there's no such job.
    async fn wait_for_first<SE: brush_core::ShellExtensions>(
        &self,
        context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, brush_core::Error> {
        if let Some(exit_code) = self
            .ids
            .iter()
            .find_map(|id| Self::ended_exit_code(&context, id))
        {
            return Ok(exit_code.into());
        }

        let mut job_ids = vec![];

        for id in &self.ids {
            match Operand::resolve(context.shell.jobs_mut(), id) {
                Operand::Job(job) => job_ids.push(job.id),
                Operand::NoSuchJob => {
                    writeln!(
                        context.stderr(),
                        "{}: {id}: no such job",
                        context.command_name
                    )?;
                }
                Operand::NotAChild => {
                    writeln!(
                        context.stderr(),
                        "{}: `{id}': not a pid or valid job spec",
                        context.command_name
                    )?;
                }
                Operand::Invalid => {
                    if !id.is_empty() {
                        writeln!(
                            context.stderr(),
                            "{}: warning: {id}: job specification requires leading `%'",
                            context.command_name
                        )?;
                    }
                    writeln!(
                        context.stderr(),
                        "{}: `{id}': not a pid or valid job spec",
                        context.command_name
                    )?;
                }
            }
        }

        if self.ids.is_empty() {
            job_ids = context.shell.jobs().jobs.iter().map(|job| job.id).collect();
        }

        let Some((result, job)) = context.shell.jobs_mut().wait_for_first(&job_ids).await? else {
            return Ok(ExecutionExitCode::NotFound.into());
        };

        if let Some((pid, exit_code)) = job.last_stage_status() {
            context.shell.keep_ended_process_status(pid, exit_code);
        }

        Ok(result.exit_code.into())
    }
}

/// Returns whether an operand is a process ID.
///
/// # Arguments
///
/// * `operand` - The operand.
fn is_process_id(operand: &str) -> bool {
    !operand.is_empty() && operand.bytes().all(|byte| byte.is_ascii_digit())
}
