//! Job management

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::Display;

use futures::FutureExt;

use crate::ExecutionExitCode;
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

    const fn process_id(&self) -> Option<sys::process::ProcessId> {
        match self {
            Self::External(process) => process.pid(),
            Self::Internal(_) => None,
        }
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
    /// First, the jobs whose status was already returned are no longer managed. The old current
    /// job becomes the previous job. The new job gets the ID after the highest ID of the managed
    /// jobs.
    ///
    /// # Arguments
    ///
    /// * `job` - The job to add.
    #[allow(
        clippy::missing_panics_doc,
        reason = "push() guarantees the vector length is >= 1"
    )]
    pub fn add_as_current(&mut self, mut job: Job) -> &Job {
        while let Some(index) = self.jobs.iter().position(Job::is_done) {
            self.remove_job(index);
        }

        for j in &mut self.jobs {
            j.annotation = match j.annotation {
                JobAnnotation::Current => JobAnnotation::Previous,
                JobAnnotation::Previous | JobAnnotation::None => JobAnnotation::None,
            };
        }

        job.id = self.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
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

    /// Waits for the first of the given running jobs to complete, and returns its result; that
    /// job is then no longer managed. A job that stops stays managed, and the wait goes on for
    /// the others. Returns `None` if no running job has one of the given IDs, or if each of them
    /// stops.
    ///
    /// # Arguments
    ///
    /// * `job_ids` - The IDs of the jobs to wait for.
    pub async fn wait_for_first(
        &mut self,
        job_ids: &[usize],
    ) -> Result<Option<ExecutionResult>, error::Error> {
        loop {
            let waits: Vec<_> = self
                .jobs
                .iter_mut()
                .filter(|job| job_ids.contains(&job.id) && matches!(job.state, JobState::Running))
                .map(|job| Box::pin(async move { (job.id, job.wait().await) }))
                .collect();

            if waits.is_empty() {
                return Ok(None);
            }

            let ((job_id, result), _, _) = futures::future::select_all(waits).await;
            let result = result?;

            let Some(index) = self
                .jobs
                .iter()
                .position(|job| job.id == job_id && job.is_done())
            else {
                continue;
            };

            self.remove_job(index);
            return Ok(Some(result));
        }
    }

    /// Polls all managed jobs for completion.
    pub fn poll(&mut self) -> Result<Vec<JobResult>, error::Error> {
        let mut results = Vec::with_capacity(self.jobs.len());

        let mut i = 0;
        while i != self.jobs.len() {
            if let Some(result) = self.jobs[i].poll_done()? {
                let job = self.remove_job(i);
                results.push((job, result));
            } else if matches!(self.jobs[i].state, JobState::Done) {
                // TODO(jobs): This is a workaround to remove jobs that are done but for which we
                // don't know what happened.
                results.push((self.remove_job(i), Ok(ExecutionResult::success())));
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
            if self.jobs[i].tasks.is_empty() {
                completed_jobs.push(self.remove_job(i));
            } else {
                i += 1;
            }
        }

        completed_jobs
    }

    fn remove_job(&mut self, index: usize) -> Job {
        let job = self.jobs.remove(index);
        self.clear_marks_of_done_jobs();
        self.restore_current_job();
        self.restore_previous_job();
        job
    }

    fn clear_marks_of_done_jobs(&mut self) {
        for job in self.jobs.iter_mut().filter(|job| job.is_done()) {
            job.annotation = JobAnnotation::None;
        }
    }

    fn restore_current_job(&mut self) {
        if self.current_job().is_some() {
            return;
        }

        let Some(index) = self
            .jobs
            .iter()
            .position(Job::is_prev)
            .or_else(|| self.jobs.iter().rposition(|job| !job.is_done()))
        else {
            return;
        };

        self.jobs[index].annotation = JobAnnotation::Current;
    }

    fn restore_previous_job(&mut self) {
        if self.prev_job().is_some() {
            return;
        }

        let Some(job) = self
            .jobs
            .iter_mut()
            .rev()
            .find(|job| !job.is_current() && !job.is_done())
        else {
            return;
        };

        job.annotation = JobAnnotation::Previous;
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

/// Encapsulates a set of processes managed by the shell as a single unit.
pub struct Job {
    /// The tasks that make up the job.
    tasks: VecDeque<JobTask>,

    /// The annotation of the job (e.g., current, previous).
    annotation: JobAnnotation,

    /// The shell-internal ID of the job.
    pub id: usize,

    /// The command line of the job.
    pub command_line: String,

    /// The current operational state of the job.
    pub state: JobState,

    /// The process IDs of the job's processes, those that have ended included.
    process_ids: Vec<sys::process::ProcessId>,

    /// The exit code of the job, once a wait has returned it.
    exit_code: Option<ExecutionExitCode>,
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
    /// * `children` - The job's known child processes.
    /// * `command_line` - The command line of the job.
    /// * `state` - The current operational state of the job.
    pub(crate) fn new<I>(tasks: I, command_line: String, state: JobState) -> Self
    where
        I: IntoIterator<Item = JobTask>,
    {
        let tasks: VecDeque<JobTask> = tasks.into_iter().collect();
        let process_ids = tasks.iter().filter_map(JobTask::process_id).collect();

        Self {
            id: 0,
            tasks,
            annotation: JobAnnotation::None,
            command_line,
            state,
            process_ids,
            exit_code: None,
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

    const fn is_done(&self) -> bool {
        matches!(self.state, JobState::Done)
    }

    /// Polls whether the job has completed.
    pub fn poll_done(
        &mut self,
    ) -> Result<Option<Result<ExecutionResult, error::Error>>, error::Error> {
        let mut result: Option<Result<ExecutionResult, error::Error>> = None;

        tracing::debug!(target: trace_categories::JOBS, "Polling job {} for completion...", self.id);

        while !self.tasks.is_empty() {
            let task = &mut self.tasks[0];
            match task.poll() {
                Some(r) => {
                    self.tasks.remove(0);
                    result = Some(r);
                }
                None => {
                    return Ok(None);
                }
            }
        }

        tracing::debug!(target: trace_categories::JOBS, "Job {} has completed.", self.id);

        self.state = JobState::Done;

        Ok(result)
    }

    /// Waits for the job to complete or stop. Returns at once for a job that is already stopped.
    pub async fn wait(&mut self) -> Result<ExecutionResult, error::Error> {
        if matches!(self.state, JobState::Stopped) {
            return Ok(ExecutionResult::stopped());
        }

        if let Some(exit_code) = self.exit_code {
            return Ok(exit_code.into());
        }

        let mut result = ExecutionResult::success();

        while let Some(task) = self.tasks.back_mut() {
            match task.wait().await? {
                JobTaskWaitResult::Completed(execution_result) => {
                    result = execution_result;
                    self.tasks.pop_back();
                }
                JobTaskWaitResult::Stopped => {
                    self.state = JobState::Stopped;
                    return Ok(ExecutionResult::stopped());
                }
            }
        }

        self.state = JobState::Done;
        self.exit_code = Some(result.exit_code);

        Ok(result)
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

        if sys::signal::ends_stop(signal) && matches!(self.state, JobState::Stopped) {
            self.state = JobState::Running;
        }

        Ok(())
    }

    /// Tries to retrieve a "representative" pid for the job.
    pub fn representative_pid(&self) -> Option<sys::process::ProcessId> {
        self.tasks.iter().find_map(JobTask::process_id)
    }

    /// Returns the known process IDs of the job's processes, those that have ended included.
    pub fn process_ids(&self) -> impl Iterator<Item = sys::process::ProcessId> + '_ {
        self.process_ids.iter().copied()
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
        self.tasks.iter().find_map(|task| match task {
            JobTask::External(child) => child.pgid(),
            JobTask::Internal(_) => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutionExitCode;

    fn job_with_task(
        future: impl Future<Output = Result<Result<ExecutionResult, error::Error>, error::Error>>
        + Send
        + Sync
        + 'static,
    ) -> Job {
        Job::new(
            [JobTask::Internal(tasks::TaskHandle::from_future(future))],
            String::from("job"),
            JobState::Running,
        )
    }

    fn running_job() -> Job {
        job_with_task(futures::future::pending())
    }

    fn stopped_job() -> Job {
        Job {
            state: JobState::Stopped,
            ..running_job()
        }
    }

    fn finished_job(exit_code: u8) -> Job {
        job_with_task(async move { Ok(Ok(ExecutionExitCode::Custom(exit_code).into())) })
    }

    fn job_ids(manager: &JobManager) -> Vec<usize> {
        manager.jobs.iter().map(|job| job.id).collect()
    }

    fn annotations(manager: &JobManager) -> Vec<String> {
        manager
            .jobs
            .iter()
            .map(|job| job.annotation.to_string())
            .collect()
    }

    #[test]
    fn add_as_current_leaves_one_previous_job() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(running_job());
        manager.add_as_current(running_job());

        assert_eq!(annotations(&manager), vec!["", "-", "+"]);
    }

    #[test]
    fn add_as_current_gives_a_new_job_the_id_after_the_highest_id() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(4));
        manager.add_as_current(running_job());
        futures::executor::block_on(manager.wait_for_first(&[2])).unwrap();

        manager.add_as_current(running_job());

        assert_eq!(job_ids(&manager), vec![1, 3, 4]);
    }

    #[test]
    fn wait_for_first_skips_a_job_whose_status_was_taken() {
        let mut manager = JobManager::new();
        manager.add_as_current(finished_job(7));
        let taken = futures::executor::block_on(manager.jobs[0].wait()).unwrap();

        let result = futures::executor::block_on(manager.wait_for_first(&[1])).unwrap();

        assert_eq!(u8::from(taken.exit_code), 7);
        assert!(result.is_none());
    }

    #[test]
    fn wait_for_first_skips_a_stopped_job() {
        let mut manager = JobManager::new();
        manager.add_as_current(stopped_job());

        let result = manager.wait_for_first(&[1]).now_or_never();

        assert!(matches!(result, Some(Ok(None))));
        assert_eq!(job_ids(&manager), vec![1]);
    }

    #[test]
    fn removing_the_current_job_makes_the_previous_job_current() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(4));

        futures::executor::block_on(manager.wait_for_first(&[3])).unwrap();

        assert_eq!(annotations(&manager), vec!["-", "+"]);
    }

    #[test]
    fn removing_the_previous_job_makes_the_newest_other_job_previous() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(4));
        manager.add_as_current(running_job());

        futures::executor::block_on(manager.wait_for_first(&[3])).unwrap();

        assert_eq!(annotations(&manager), vec!["", "-", "+"]);
    }

    #[test]
    fn poll_makes_the_previous_job_current_when_it_removes_the_current_job() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(4));

        manager.poll().unwrap();

        assert_eq!(annotations(&manager), vec!["-", "+"]);
    }

    #[test]
    fn wait_for_first_returns_the_first_job_to_complete_and_stops_managing_it() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(4));

        let result = futures::executor::block_on(manager.wait_for_first(&[1, 2])).unwrap();

        assert_eq!(result.map(|result| u8::from(result.exit_code)), Some(4));
        assert_eq!(job_ids(&manager), vec![1]);
    }

    #[test]
    fn wait_for_first_waits_only_for_the_given_jobs() {
        let mut manager = JobManager::new();
        manager.add_as_current(finished_job(5));
        manager.add_as_current(finished_job(6));

        let result = futures::executor::block_on(manager.wait_for_first(&[2])).unwrap();

        assert_eq!(result.map(|result| u8::from(result.exit_code)), Some(6));
        assert_eq!(job_ids(&manager), vec![1]);
    }

    #[test]
    fn wait_for_first_returns_none_when_no_job_has_a_given_id() {
        let mut manager = JobManager::new();
        manager.add_as_current(finished_job(5));

        let result = futures::executor::block_on(manager.wait_for_first(&[9])).unwrap();

        assert!(result.is_none());
        assert_eq!(job_ids(&manager), vec![1]);
    }

    #[test]
    fn wait_returns_at_once_for_a_stopped_job() {
        let mut job = stopped_job();

        let result = job.wait().now_or_never().unwrap().unwrap();

        assert_eq!(
            u8::from(result.exit_code),
            u8::from(ExecutionResult::stopped().exit_code)
        );
        assert!(matches!(job.state, JobState::Stopped));
    }

    #[test]
    fn wait_returns_the_status_again_for_a_job_whose_status_was_taken() {
        let mut job = finished_job(7);

        let first = futures::executor::block_on(job.wait()).unwrap();
        let again = futures::executor::block_on(job.wait()).unwrap();

        assert_eq!(u8::from(first.exit_code), 7);
        assert_eq!(u8::from(again.exit_code), 7);
    }

    #[test]
    fn add_as_current_removes_a_job_whose_status_was_taken() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(2));
        let taken = futures::executor::block_on(manager.jobs[1].wait()).unwrap();

        manager.add_as_current(running_job());

        assert_eq!(u8::from(taken.exit_code), 2);
        assert_eq!(job_ids(&manager), vec![1, 2]);
        assert_eq!(annotations(&manager), vec!["-", "+"]);
    }

    #[test]
    fn removing_a_job_clears_the_marks_of_jobs_whose_status_was_taken() {
        let mut manager = JobManager::new();
        manager.add_as_current(running_job());
        manager.add_as_current(finished_job(2));
        manager.add_as_current(finished_job(3));
        let taken = futures::executor::block_on(manager.jobs[1].wait()).unwrap();

        futures::executor::block_on(manager.wait_for_first(&[3])).unwrap();

        assert_eq!(u8::from(taken.exit_code), 2);
        assert_eq!(job_ids(&manager), vec![1, 2]);
        assert_eq!(annotations(&manager), vec!["+", ""]);
    }
}
