//! Job management

use std::borrow::Cow;
use std::fmt::Display;

use futures::FutureExt;

use crate::ExecutionResult;
use crate::error;
use crate::processes;
use crate::sys;
use crate::tasks;
use crate::trace_categories;
use crate::traps;

pub(crate) type JobResult = (Job, Result<ExecutionResult, error::Error>);

/// Manages the jobs that are currently managed by the shell.
#[derive(Default)]
pub struct JobManager {
    /// The jobs that are currently managed by the shell.
    pub jobs: Vec<Job>,
}

/// Represents a task that is part of a job.
pub enum JobTask {
    /// An external process.
    External(processes::ChildProcess),
    /// An internal asynchronous task.
    Internal(tasks::TaskHandle<Result<ExecutionResult, error::Error>>),
}

/// Represents the result of waiting on a job task.
pub enum JobTaskWaitResult {
    /// The task has completed.
    Completed(ExecutionResult),
    /// The task was stopped.
    Stopped,
}

impl JobTask {
    /// Returns whether the task is an external process.
    pub const fn is_external(&self) -> bool {
        matches!(self, Self::External(_))
    }

    /// Waits for the task to complete. Returns the result of the wait.
    pub async fn wait(&mut self) -> Result<JobTaskWaitResult, error::Error> {
        match self {
            Self::External(process) => {
                let wait_result = process.wait().await?;
                match wait_result {
                    processes::ProcessWaitResult::Completed(result) => {
                        Ok(JobTaskWaitResult::Completed(result))
                    }
                    processes::ProcessWaitResult::Stopped => Ok(JobTaskWaitResult::Stopped),
                }
            }
            Self::Internal(handle) => Ok(JobTaskWaitResult::Completed(handle.await??)),
        }
    }

    /// Polls the task for completion. Returns `Some(result)` if the task has completed,
    /// or `None` if it is still running. The result is the execution result of the task.
    /// Behaves in a best-effort manner; if an internal error occurs during polling,
    /// it will return `None`.
    fn poll(&mut self) -> Option<Result<ExecutionResult, error::Error>> {
        match self {
            Self::External(process) => process.poll(),
            Self::Internal(handle) => {
                let checkable_handle = handle;
                checkable_handle.now_or_never().and_then(|r| r.ok())
            }
        }
    }
}

impl JobManager {
    /// Returns a new job manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a job to the job manager and marks it as the current job;
    /// returns an immutable reference to the job.
    ///
    /// # Arguments
    ///
    /// * `job` - The job to add.
    #[allow(
        clippy::missing_panics_doc,
        reason = "push() guarantees the vector length is >= 1"
    )]
    pub fn add_as_current(&mut self, mut job: Job) -> &Job {
        for j in &mut self.jobs {
            if matches!(j.annotation, JobAnnotation::Current) {
                j.annotation = JobAnnotation::Previous;
                break;
            }
        }

        // One more than the highest in use, as in bash. The number of jobs isn't enough: it
        // repeats an ID once an earlier job is gone.
        let id = self.jobs.iter().map(|job| job.id).max().unwrap_or(0) + 1;
        job.id = id;
        job.annotation = JobAnnotation::Current;
        self.jobs.push(job);

        #[allow(clippy::unwrap_used, reason = "we just pushed an element")]
        self.jobs.last().unwrap()
    }

    /// Returns the current job, if there is one.
    pub fn current_job(&self) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|j| matches!(j.annotation, JobAnnotation::Current))
    }

    /// Returns a mutable reference to the current job, if there is one.
    pub fn current_job_mut(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| matches!(j.annotation, JobAnnotation::Current))
    }

    /// Returns the previous job, if there is one.
    pub fn prev_job(&self) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|j| matches!(j.annotation, JobAnnotation::Previous))
    }

    /// Returns a mutable reference to the previous job, if there is one.
    pub fn prev_job_mut(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| matches!(j.annotation, JobAnnotation::Previous))
    }

    /// Tries to resolve the given job specification to a job.
    ///
    /// # Arguments
    ///
    /// * `job_spec` - The job specification to resolve.
    pub fn resolve_job_spec(&mut self, job_spec: &str) -> Option<&mut Job> {
        let remainder = job_spec.strip_prefix('%')?;

        match remainder {
            "%" | "+" => self.current_job_mut(),
            "-" => self.prev_job_mut(),
            s if s.chars().all(char::is_numeric) => {
                let id = s.parse::<usize>().ok()?;
                self.jobs.iter_mut().find(|j| j.id == id)
            }
            _ => {
                tracing::warn!(target: trace_categories::UNIMPLEMENTED, "unimplemented: job spec naming command: '{job_spec}'");
                None
            }
        }
    }

    /// Waits for all managed jobs to complete.
    pub async fn wait_all(&mut self) -> Result<Vec<Job>, error::Error> {
        for job in &mut self.jobs {
            // The caller wants the jobs, not their statuses: `wait` with no operands returns 0
            // whatever they were.
            let _ = job.wait().await?;
        }

        Ok(self.sweep_completed_jobs())
    }

    /// Polls all managed jobs for completion.
    pub fn poll(&mut self) -> Result<Vec<JobResult>, error::Error> {
        let mut results = Vec::with_capacity(self.jobs.len());

        let mut i = 0;
        while i != self.jobs.len() {
            if let Some(result) = self.jobs[i].poll_done()? {
                let job = self.jobs.remove(i);
                results.push((job, result));
            } else if matches!(self.jobs[i].state, JobState::Done) {
                // TODO(jobs): This is a workaround to remove jobs that are done but for which we
                // don't know what happened.
                results.push((self.jobs.remove(i), Ok(ExecutionResult::success())));
            } else {
                i += 1;
            }
        }

        Ok(results)
    }

    fn sweep_completed_jobs(&mut self) -> Vec<Job> {
        let mut completed_jobs = vec![];

        let mut i = 0;
        while i != self.jobs.len() {
            if self.jobs[i].stages.is_empty() {
                completed_jobs.push(self.jobs.remove(i));
            } else {
                i += 1;
            }
        }

        completed_jobs
    }
}

/// Represents the current execution state of a job.
#[derive(Clone)]
pub enum JobState {
    /// Unknown state.
    Unknown,
    /// The job is running.
    Running,
    /// The job is stopped.
    Stopped,
    /// The job has completed.
    Done,
}

impl Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => write!(f, "Unknown"),
            Self::Running => write!(f, "Running"),
            Self::Stopped => write!(f, "Stopped"),
            Self::Done => write!(f, "Done"),
        }
    }
}

/// Represents an annotation for a job.
#[derive(Clone)]
pub enum JobAnnotation {
    /// No annotation.
    None,
    /// The job is the current job.
    Current,
    /// The job is the previous job.
    Previous,
}

impl Display for JobAnnotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => write!(f, ""),
            Self::Current => write!(f, "+"),
            Self::Previous => write!(f, "-"),
        }
    }
}

/// Represents a command in the pipeline that a job runs.
pub(crate) enum JobStage {
    /// The command has not completed.
    Pending(JobTask),
    /// The command completed with the given result.
    Completed(Result<ExecutionResult, error::Error>),
}

impl JobStage {
    /// Returns a stage for a command that completed with the given exit status.
    ///
    /// # Arguments
    ///
    /// * `exit_status` - The exit status of the command.
    pub(crate) fn completed(exit_status: u8) -> Self {
        Self::Completed(Ok(ExecutionResult::new(exit_status)))
    }
}

/// Selects the command that gives a job its result.
#[derive(Clone, Copy)]
pub(crate) enum JobResultSource {
    /// The last command of the pipeline.
    LastStage,
    /// The last command that failed, or the last command if none failed; this is
    /// the behavior of the `pipefail` option.
    LastFailure,
}

/// Encapsulates a set of processes managed by the shell as a single unit.
pub struct Job {
    /// The commands that make up the job, in pipeline order. Empty once the job's
    /// result was taken.
    stages: Vec<JobStage>,

    /// The command that gives the job its result.
    result_source: JobResultSource,

    /// The annotation of the job (e.g., current, previous).
    annotation: JobAnnotation,

    /// The shell-internal ID of the job.
    pub id: usize,

    /// The command line of the job.
    pub command_line: String,

    /// The current operational state of the job.
    pub state: JobState,
}

impl Display for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}]{:3}{}\t{}",
            self.id, self.annotation, self.state, self.command_line
        )
    }
}

impl Job {
    /// Returns a new job object.
    ///
    /// # Arguments
    ///
    /// * `stages` - The commands of the job, in pipeline order.
    /// * `result_source` - The command that gives the job its result.
    /// * `command_line` - The command line of the job.
    /// * `state` - The current operational state of the job.
    pub(crate) fn new<I>(
        stages: I,
        result_source: JobResultSource,
        command_line: String,
        state: JobState,
    ) -> Self
    where
        I: IntoIterator<Item = JobStage>,
    {
        Self {
            id: 0,
            stages: stages.into_iter().collect(),
            result_source,
            annotation: JobAnnotation::None,
            command_line,
            state,
        }
    }

    /// Returns a pid-style string for the job.
    pub fn to_pid_style_string(&self) -> String {
        let display_pid = self
            .representative_pid()
            .map_or(Cow::Borrowed("<pid unknown>"), |pid| {
                Cow::Owned(pid.to_string())
            });
        std::format!("[{}]{}\t{}", self.id, self.annotation, display_pid)
    }

    /// Returns the annotation of the job.
    pub fn annotation(&self) -> JobAnnotation {
        self.annotation.clone()
    }

    /// Returns the command name of the job.
    pub fn command_name(&self) -> &str {
        self.command_line
            .split_ascii_whitespace()
            .next()
            .unwrap_or_default()
    }

    /// Returns whether the job is the current job.
    pub const fn is_current(&self) -> bool {
        matches!(self.annotation, JobAnnotation::Current)
    }

    /// Returns whether the job is the previous job.
    pub const fn is_prev(&self) -> bool {
        matches!(self.annotation, JobAnnotation::Previous)
    }

    /// Polls whether the job has completed.
    pub fn poll_done(
        &mut self,
    ) -> Result<Option<Result<ExecutionResult, error::Error>>, error::Error> {
        tracing::debug!(target: trace_categories::JOBS, "Polling job {} for completion...", self.id);

        for stage in &mut self.stages {
            if let JobStage::Pending(task) = stage
                && let Some(result) = task.poll()
            {
                *stage = JobStage::Completed(result);
            }
        }

        if self.pending_tasks().next().is_some() {
            return Ok(None);
        }

        tracing::debug!(target: trace_categories::JOBS, "Job {} has completed.", self.id);

        self.state = JobState::Done;

        Ok(self.take_result())
    }

    /// Waits for the job to complete.
    pub async fn wait(&mut self) -> Result<ExecutionResult, error::Error> {
        for stage in self.stages.iter_mut().rev() {
            let JobStage::Pending(task) = stage else {
                continue;
            };

            match task.wait().await? {
                JobTaskWaitResult::Completed(result) => *stage = JobStage::Completed(Ok(result)),
                JobTaskWaitResult::Stopped => {
                    self.state = JobState::Stopped;
                    return Ok(ExecutionResult::stopped());
                }
            }
        }

        self.state = JobState::Done;

        self.take_result()
            .unwrap_or_else(|| Ok(ExecutionResult::success()))
    }

    /// Returns the tasks of the commands that have not completed.
    fn pending_tasks(&self) -> impl Iterator<Item = &JobTask> {
        self.stages.iter().filter_map(|stage| match stage {
            JobStage::Pending(task) => Some(task),
            JobStage::Completed(_) => None,
        })
    }

    /// Removes the results of the job's commands, and returns the one that is the
    /// result of the job. An error takes precedence over the exit status of a command.
    /// Returns `None` if the result was already taken.
    fn take_result(&mut self) -> Option<Result<ExecutionResult, error::Error>> {
        let mut results: Vec<_> = std::mem::take(&mut self.stages)
            .into_iter()
            .filter_map(|stage| match stage {
                JobStage::Pending(_) => None,
                JobStage::Completed(result) => Some(result),
            })
            .collect();

        let last_error = results.iter().rposition(Result::is_err);
        let last_failure = match self.result_source {
            JobResultSource::LastStage => None,
            JobResultSource::LastFailure => results
                .iter()
                .rposition(|result| !result.as_ref().is_ok_and(ExecutionResult::is_success)),
        };

        match last_error.or(last_failure) {
            Some(index) => Some(results.swap_remove(index)),
            None => results.pop(),
        }
    }

    /// Moves the job to execute in the background.
    pub fn move_to_background(&mut self) -> Result<(), error::Error> {
        self.continue_job()
    }

    /// Moves the job to execute in the foreground.
    pub fn move_to_foreground(&mut self) -> Result<(), error::Error> {
        // The job gets the terminal before it's continued, so that it doesn't find itself in the
        // background and stop again on reading from the terminal. (Without a terminal, as in a
        // script that enables job control, there's none to give it, and it's continued anyway.)
        if let Some(pgid) = self.own_process_group()
            && let Err(err) = sys::terminal::move_to_foreground(pgid)
        {
            tracing::debug!(target: trace_categories::JOBS, "not giving job {} the terminal: {err}", self.id);
        }

        self.continue_job()
    }

    /// Continues the job, and records it running.
    fn continue_job(&mut self) -> Result<(), error::Error> {
        if matches!(self.state, JobState::Stopped) {
            self.continue_processes()?;
            self.state = JobState::Running;
        } else {
            // As bash does for `fg`, continue it anyway: it may have been stopped without the
            // shell noticing yet (e.g., by reading from the terminal in the background).
            let _ = self.continue_processes();
        }

        Ok(())
    }

    /// Continues the job's stopped processes: all of its process group, if it has one.
    fn continue_processes(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::continue_process_group(pgid)
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::continue_process(pid)
        } else {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }
    }

    /// Checks whether the job can be signaled.
    pub fn check_signalable(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::check_process_group_signalable(pgid)
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::check_signalable(pid)
        } else {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }
    }

    /// Kills the job: sends the signal to all of its process group, if it has one. A job sent
    /// SIGTERM or SIGHUP is also continued, so that it acts on it if it's stopped.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal to send to the job.
    pub fn kill(&mut self, signal: traps::TrapSignal) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::kill_process_group(pgid, signal)?;
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::kill_process(pid, signal)?;
        } else {
            return Err(error::ErrorKind::FailedToSendSignal.into());
        }

        // As bash does, continue a stopped job sent SIGTERM or SIGHUP, so that it acts on it;
        // and one not known to be stopped, which may have stopped without the shell's noticing.
        if sys::signal::continue_stopped_on(signal) {
            self.continue_job()?;
        }

        Ok(())
    }

    /// Tries to retrieve a "representative" pid for the job.
    pub fn representative_pid(&self) -> Option<sys::process::ProcessId> {
        self.pending_tasks().find_map(|task| match task {
            JobTask::External(child) => child.pid(),
            JobTask::Internal(_) => None,
        })
    }

    /// Tries to retrieve the process group ID (PGID) of the job: that of its own process group,
    /// if it has one, or else its representative pid.
    pub fn process_group_id(&self) -> Option<sys::process::ProcessId> {
        self.own_process_group()
            .or_else(|| self.representative_pid())
    }

    /// Returns the job's own process group, if it has one: under job control, its processes
    /// run in a group of their own, which needn't be led by the first of them.
    fn own_process_group(&self) -> Option<sys::process::ProcessId> {
        self.pending_tasks().find_map(|task| match task {
            JobTask::External(child) => child.pgid(),
            JobTask::Internal(_) => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed_task(exit_code: u8) -> JobStage {
        let result = Ok(Ok(ExecutionResult::new(exit_code)));
        JobStage::Pending(JobTask::Internal(tasks::TaskHandle::from_future(
            std::future::ready(result),
        )))
    }

    fn failed_task() -> JobStage {
        let result = Ok(Err(std::io::Error::other("test").into()));
        JobStage::Pending(JobTask::Internal(tasks::TaskHandle::from_future(
            std::future::ready(result),
        )))
    }

    fn task_ended_by(receiver: futures::channel::oneshot::Receiver<()>, exit_code: u8) -> JobStage {
        JobStage::Pending(JobTask::Internal(tasks::TaskHandle::from_future(
            async move {
                let _ = receiver.await;
                Ok(Ok(ExecutionResult::new(exit_code)))
            },
        )))
    }

    fn job(stages: impl IntoIterator<Item = JobStage>, result_source: JobResultSource) -> Job {
        Job::new(stages, result_source, "test".into(), JobState::Running)
    }

    fn wait_now(job: &mut Job) -> Option<u8> {
        let result = job.wait().now_or_never()?;
        Some(result.unwrap().exit_code.into())
    }

    fn poll_now(job: &mut Job) -> Option<u8> {
        let result = job.poll_done().unwrap()?;
        Some(result.unwrap().exit_code.into())
    }

    #[test]
    fn job_result_is_that_of_the_last_stage() {
        let stages = || [completed_task(3), completed_task(4), completed_task(0)];

        assert_eq!(
            wait_now(&mut job(stages(), JobResultSource::LastStage)),
            Some(0)
        );
        assert_eq!(
            poll_now(&mut job(stages(), JobResultSource::LastStage)),
            Some(0)
        );
    }

    #[test]
    fn job_result_with_pipefail_is_that_of_the_last_failure() {
        let stages = || [completed_task(3), completed_task(4), completed_task(0)];

        assert_eq!(
            wait_now(&mut job(stages(), JobResultSource::LastFailure)),
            Some(4)
        );
        assert_eq!(
            poll_now(&mut job(stages(), JobResultSource::LastFailure)),
            Some(4)
        );
        assert_eq!(
            wait_now(&mut job(
                [completed_task(0), completed_task(0)],
                JobResultSource::LastFailure
            )),
            Some(0)
        );
    }

    #[test]
    fn dropped_wait_keeps_the_result_of_a_completed_stage() {
        for finish in [wait_now, poll_now] {
            let (sender, receiver) = futures::channel::oneshot::channel();
            let mut job = job(
                [task_ended_by(receiver, 3), completed_task(7)],
                JobResultSource::LastStage,
            );

            assert_eq!(wait_now(&mut job), None);
            sender.send(()).unwrap();
            assert_eq!(finish(&mut job), Some(7));
            assert!(matches!(job.state, JobState::Done));
        }
    }

    #[test]
    fn partial_poll_keeps_the_result_of_a_completed_stage() {
        for finish in [wait_now, poll_now] {
            let (sender, receiver) = futures::channel::oneshot::channel();
            let mut last_stage_job = job(
                [task_ended_by(receiver, 3), completed_task(7)],
                JobResultSource::LastStage,
            );

            assert_eq!(poll_now(&mut last_stage_job), None);
            sender.send(()).unwrap();
            assert_eq!(finish(&mut last_stage_job), Some(7));

            let (sender, receiver) = futures::channel::oneshot::channel();
            let mut last_failure_job = job(
                [completed_task(3), task_ended_by(receiver, 0)],
                JobResultSource::LastFailure,
            );

            assert_eq!(poll_now(&mut last_failure_job), None);
            sender.send(()).unwrap();
            assert_eq!(finish(&mut last_failure_job), Some(3));
        }
    }

    #[test]
    fn partial_poll_keeps_the_error_of_a_stage() {
        let result_sources = [JobResultSource::LastStage, JobResultSource::LastFailure];
        let finishes: [fn(&mut Job) -> bool; 2] = [
            |job| job.wait().now_or_never().unwrap().is_err(),
            |job| job.poll_done().unwrap().unwrap().is_err(),
        ];

        for result_source in result_sources {
            for finish in finishes {
                let (sender, receiver) = futures::channel::oneshot::channel();
                let mut job = job([failed_task(), task_ended_by(receiver, 7)], result_source);

                assert_eq!(poll_now(&mut job), None);
                sender.send(()).unwrap();
                assert!(finish(&mut job));
            }
        }
    }
}
