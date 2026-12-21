//! Job management

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::Display;
use std::sync::{Arc, Mutex, PoisonError};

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

/// A future that yields a job's next event, for `JobManager::wait_for_first`: its ID, and its
/// result if it completed, or `None` if it was continued after a stop.
type JobEventFuture<'a> = std::pin::Pin<
    Box<dyn Future<Output = (usize, Result<Option<ExecutionResult>, error::Error>)> + Send + 'a>,
>;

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

/// A stage of the pipeline that a job runs.
pub(crate) enum JobStage {
    /// A stage that ended before the job was made.
    Ended {
        /// The exit code of the stage.
        exit_code: ExecutionExitCode,
        /// The process ID of the stage's process, if it had one.
        process_id: Option<sys::process::ProcessId>,
    },
    /// A stage that has a task to wait for.
    Task(JobTask),
}

/// Where the pipeline of a background job puts the job that it makes when it stops, for the
/// background job to take over.
#[derive(Clone, Default)]
pub(crate) struct StoppedPipelineSlot(Arc<Mutex<Option<Job>>>);

impl StoppedPipelineSlot {
    /// Puts the job of a pipeline that stopped in the slot.
    ///
    /// # Arguments
    ///
    /// * `job` - The job of the pipeline.
    pub(crate) fn put(&self, job: Job) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(job);
    }

    fn take(&self) -> Option<Job> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Which stage of a job's pipeline gives the job its status.
#[derive(Clone, Copy)]
pub(crate) enum StatusStage {
    /// The last stage.
    Last,
    /// The last stage that failed, if one failed; as with `pipefail`.
    LastFailed,
}

/// A task of a job, with whether the job found it stopped. A wait that finds the task stopped
/// records that here, so that a later wait knows it even if the first was cancelled.
struct TrackedTask {
    /// The task.
    task: JobTask,
    /// Whether the task is stopped.
    stopped: bool,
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

    /// Returns whether the task's process stopped since that was last reported.
    fn poll_for_stop(&self) -> Result<bool, error::Error> {
        match self {
            Self::External(process) => process.poll_for_stop(),
            Self::Internal(_) => Ok(false),
        }
    }

    /// Returns whether the task's process was continued since it was last found stopped.
    fn poll_for_continue(&self) -> Result<bool, error::Error> {
        match self {
            Self::External(process) => process.poll_for_continue(),
            Self::Internal(_) => Ok(false),
        }
    }

    /// Polls the task for completion. Returns `Some(result)` if the task has completed,
    /// or `None` if it is still running. The result is the execution result of the task,
    /// or the error of a task that failed.
    fn poll(&mut self) -> Option<Result<ExecutionResult, error::Error>> {
        match self {
            Self::External(process) => process.poll(),
            Self::Internal(handle) => handle
                .now_or_never()
                .map(|result| result.and_then(|task_result| task_result)),
        }
    }
}

impl JobManager {
    /// Returns a new job manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a job to the job manager; returns an immutable reference to the job.
    ///
    /// First, the jobs whose status was already returned are no longer managed. The new job gets
    /// the ID after the highest ID of the managed jobs. It becomes the current job, unless a job
    /// is stopped: as in bash, a stopped job stays the current job.
    ///
    /// # Arguments
    ///
    /// * `job` - The job to add.
    #[allow(
        clippy::missing_panics_doc,
        reason = "push() guarantees the vector length is >= 1"
    )]
    pub fn add_as_current(&mut self, mut job: Job) -> &Job {
        self.remove_done_jobs();

        job.id = self.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
        self.jobs.push(job);
        self.update_marks();

        #[allow(clippy::unwrap_used, reason = "we just pushed an element")]
        self.jobs.last().unwrap()
    }

    /// Stops managing the jobs whose status was already returned; returns them.
    pub fn remove_done_jobs(&mut self) -> Vec<Job> {
        let mut jobs = vec![];
        while let Some(index) = self.jobs.iter().position(Job::is_done) {
            jobs.push(self.remove_job(index));
        }
        jobs
    }

    /// Gives the marks again if a job stopped or ran again since the job manager last gave
    /// them. Otherwise, as in bash, each job keeps its mark, even a job whose status `wait`
    /// returned.
    fn update_marks_if_states_changed(&mut self) {
        if self.jobs.iter().any(|job| job.state_changed) {
            self.update_marks();
        }
    }

    /// Gives the current-job and previous-job marks as bash does. Stopped jobs come first, the
    /// most recently stopped first; then the other jobs, the newest first. A job that has ended
    /// has no mark.
    fn update_marks(&mut self) {
        let mut ranked: Vec<usize> = (0..self.jobs.len())
            .filter(|&index| !self.jobs[index].has_terminated())
            .collect();
        ranked.sort_by_key(|&index| std::cmp::Reverse(self.jobs[index].mark_rank()));

        for job in &mut self.jobs {
            job.annotation = JobAnnotation::None;
            job.state_changed = false;
        }

        if let Some(&index) = ranked.first() {
            self.jobs[index].annotation = JobAnnotation::Current;
        }

        if let Some(&index) = ranked.get(1) {
            self.jobs[index].annotation = JobAnnotation::Previous;
        }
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
            "" | "%" | "+" => self.current_job_mut(),
            "-" if self.prev_job().is_some() => self.prev_job_mut(),
            "-" => self.current_job_mut(),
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
        loop {
            self.refresh_job_states()?;

            let Some(job) = self
                .jobs
                .iter_mut()
                .find(|job| matches!(job.state, JobState::Running))
            else {
                break;
            };

            // The caller wants the jobs, not their statuses: `wait` with no operands returns 0
            // whatever they were.
            let _ = job.wait().await?;
        }

        self.update_marks_if_states_changed();

        Ok(self.sweep_completed_jobs())
    }

    /// Stops managing the job with the given ID, without keeping its status: for a job that
    /// ended in the foreground. Returns the job, if there was one.
    ///
    /// # Arguments
    ///
    /// * `job_id` - The ID of the job.
    pub fn forget_job(&mut self, job_id: usize) -> Option<Job> {
        let index = self.jobs.iter().position(|job| job.id == job_id)?;
        Some(self.remove_job(index))
    }

    /// Waits for the first of the given jobs to complete; returns its result and the job, which
    /// is then no longer managed. As in bash, while a job runs, a given job whose status `wait`
    /// already returned is returned first, once another job ends or stops, unless a given job
    /// already ended. A job that stops stays managed, and the wait goes on for the
    /// others. While one of the given jobs runs, the wait also watches the given stopped jobs,
    /// and waits for one again once it is continued. Returns `None` if none of the given jobs
    /// runs.
    ///
    /// # Arguments
    ///
    /// * `job_ids` - The IDs of the jobs to wait for.
    pub async fn wait_for_first(
        &mut self,
        job_ids: &[usize],
    ) -> Result<Option<(ExecutionResult, Job)>, error::Error> {
        loop {
            self.refresh_job_states()?;

            let selected_job_ended = self
                .jobs
                .iter()
                .any(|job| job_ids.contains(&job.id) && !job.is_done() && job.has_terminated());

            if !selected_job_ended
                && self.jobs.iter().any(Job::has_running_tasks)
                && let Some(job_id) = self
                    .jobs
                    .iter()
                    .find(|job| job_ids.contains(&job.id) && job.is_done())
                    .map(|job| job.id)
            {
                self.wait_for_next_change().await?;

                let Some(index) = self.jobs.iter().position(|job| job.id == job_id) else {
                    continue;
                };
                let job = self.remove_job(index);
                return Ok(Some((job.exit_code().into(), job)));
            }

            let selected_job_runs = self
                .jobs
                .iter()
                .any(|job| job_ids.contains(&job.id) && matches!(job.state, JobState::Running));
            let other_job_runs = self
                .jobs
                .iter()
                .any(|job| !job_ids.contains(&job.id) && job.has_running_tasks());
            let selected_job_stopped = self
                .jobs
                .iter()
                .any(|job| job_ids.contains(&job.id) && matches!(job.state, JobState::Stopped));

            let stopped_job_can_resume = selected_job_stopped && other_job_runs;
            if !selected_job_runs && !stopped_job_can_resume {
                return Ok(None);
            }

            let waits: Vec<JobEventFuture<'_>> = self
                .jobs
                .iter_mut()
                .filter_map(|job| {
                    if job_ids.contains(&job.id) && !job.is_done() {
                        return Some(job.next_event());
                    }
                    if !selected_job_runs && !job_ids.contains(&job.id) && job.has_running_tasks() {
                        return Some(job.next_change());
                    }
                    None
                })
                .collect();

            let ((job_id, result), _, _) = futures::future::select_all(waits).await;
            let Some(result) = result? else {
                continue;
            };

            self.refresh_job_states()?;

            let Some(index) = self
                .jobs
                .iter()
                .position(|job| job.id == job_id && job.is_done())
            else {
                continue;
            };

            let job = self.remove_job(index);
            return Ok(Some((result, job)));
        }
    }

    /// Brings the states of the jobs up to date. Each background job takes over the pipeline
    /// that it ran, if that pipeline stopped. A stopped job whose process was continued or ended
    /// is running again. If a job stopped or ran again, the current-job and previous-job marks
    /// are given again.
    pub fn refresh_job_states(&mut self) -> Result<(), error::Error> {
        for job in &mut self.jobs {
            job.take_over_stopped_pipeline();
            job.notice_continue()?;
        }

        self.update_marks_if_states_changed();

        Ok(())
    }

    /// Polls all managed jobs for completion.
    pub fn poll(&mut self) -> Result<Vec<JobResult>, error::Error> {
        self.refresh_job_states()?;

        let mut results = Vec::with_capacity(self.jobs.len());

        let mut i = 0;
        while i != self.jobs.len() {
            if let Some(result) = self.jobs[i].poll_done()? {
                let job = self.remove_job(i);
                results.push((job, result));
            } else if matches!(self.jobs[i].state, JobState::Done) {
                // TODO(jobs): This is a workaround to remove jobs that are done but for which we
                // don't know what happened.
                let exit_code = self.jobs[i].exit_code();
                results.push((self.remove_job(i), Ok(exit_code.into())));
            } else {
                i += 1;
            }
        }

        self.update_marks_if_states_changed();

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
        if matches!(job.annotation, JobAnnotation::None) {
            self.update_marks_if_states_changed();
        } else {
            self.update_marks();
        }
        job
    }

    /// Waits until one of the jobs whose tasks run ends or stops; then brings the states of
    /// the jobs up to date.
    async fn wait_for_next_change(&mut self) -> Result<(), error::Error> {
        if !self.jobs.iter().any(Job::has_running_tasks) {
            return self.refresh_job_states();
        }

        let changes: Vec<JobEventFuture<'_>> = self
            .jobs
            .iter_mut()
            .filter(|job| job.has_running_tasks())
            .map(Job::next_change)
            .collect();
        let ((_, result), _, _) = futures::future::select_all(changes).await;
        result?;

        self.refresh_job_states()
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
    tasks: VecDeque<TrackedTask>,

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

    /// The process ID of the last stage of the job's pipeline, if that stage has a process.
    last_stage_process_id: Option<sys::process::ProcessId>,

    /// The exit codes of the stages of the job's pipeline, in order: `None` for a stage whose
    /// task has not ended.
    stage_exit_codes: Vec<Option<ExecutionExitCode>>,

    /// Which stage of the job's pipeline gives the job its status.
    status_stage: StatusStage,

    /// For a background job, where its pipeline puts the job that it makes when it stops.
    stopped_pipeline_slot: Option<StoppedPipelineSlot>,

    /// When the job stopped, while it is stopped; the job manager makes the most recently
    /// stopped job the current job.
    stopped_at: Option<std::time::Instant>,

    /// Whether the job stopped or ran again since the job manager last gave the marks.
    state_changed: bool,

    /// Whether the shell reported the job's last stop to the user.
    stop_reported: bool,

    /// The error of a task that a refresh found failed, for the next poll or wait to give.
    task_error: Option<error::Error>,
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
        Self::from_stages(
            tasks.into_iter().map(JobStage::Task),
            command_line,
            state,
            StatusStage::Last,
        )
    }

    /// Returns a new job object for a background job: a task that runs a pipeline, which puts
    /// the job that it makes in the given slot if it stops. The job then takes over that
    /// pipeline's stages, and is stopped.
    ///
    /// # Arguments
    ///
    /// * `task` - The task that runs the background job.
    /// * `command_line` - The command line of the job.
    /// * `stopped_pipeline_slot` - Where the pipeline puts its job if it stops.
    pub(crate) fn new_background(
        task: JobTask,
        command_line: String,
        stopped_pipeline_slot: StoppedPipelineSlot,
    ) -> Self {
        Self {
            stopped_pipeline_slot: Some(stopped_pipeline_slot),
            ..Self::new([task], command_line, JobState::Running)
        }
    }

    /// Returns a new job object for a pipeline, some stages of which may have ended.
    ///
    /// # Arguments
    ///
    /// * `stages` - The stages of the job's pipeline, in order.
    /// * `command_line` - The command line of the job.
    /// * `state` - The current operational state of the job.
    /// * `status_stage` - Which stage gives the job its status.
    pub(crate) fn from_stages<I>(
        stages: I,
        command_line: String,
        state: JobState,
        status_stage: StatusStage,
    ) -> Self
    where
        I: IntoIterator<Item = JobStage>,
    {
        let mut tasks = VecDeque::new();
        let mut stage_exit_codes = vec![];
        let mut process_ids = vec![];
        let mut last_stage_process_id = None;

        for stage in stages {
            match stage {
                JobStage::Ended {
                    exit_code,
                    process_id,
                } => {
                    stage_exit_codes.push(Some(exit_code));
                    process_ids.extend(process_id);
                    last_stage_process_id = process_id;
                }
                JobStage::Task(task) => {
                    stage_exit_codes.push(None);
                    process_ids.extend(task.process_id());
                    last_stage_process_id = task.process_id();
                    tasks.push_back(TrackedTask {
                        task,
                        stopped: matches!(state, JobState::Stopped),
                    });
                }
            }
        }

        let stopped_at = matches!(state, JobState::Stopped).then(std::time::Instant::now);

        Self {
            id: 0,
            tasks,
            annotation: JobAnnotation::None,
            command_line,
            state,
            process_ids,
            last_stage_process_id,
            stage_exit_codes,
            status_stage,
            stopped_pipeline_slot: None,
            stopped_at,
            state_changed: false,
            stop_reported: true,
            task_error: None,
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

    /// Returns whether `wait` returned the job's status.
    pub(crate) const fn is_done(&self) -> bool {
        matches!(self.state, JobState::Done)
    }

    /// Polls whether the job has completed.
    pub fn poll_done(
        &mut self,
    ) -> Result<Option<Result<ExecutionResult, error::Error>>, error::Error> {
        let mut result: Option<Result<ExecutionResult, error::Error>> = None;

        tracing::debug!(target: trace_categories::JOBS, "Polling job {} for completion...", self.id);

        while let Some(task) = self.tasks.front_mut() {
            let Some(task_result) = task.task.poll() else {
                return Ok(None);
            };

            self.tasks.pop_front();
            self.record_exit_code_of_first_task(
                task_result
                    .as_ref()
                    .map_or(ExecutionExitCode::GeneralError, |result| result.exit_code),
            );
            result = Some(task_result);
        }

        tracing::debug!(target: trace_categories::JOBS, "Job {} has completed.", self.id);

        if self.take_over_stopped_pipeline() {
            return Ok(None);
        }

        self.state = JobState::Done;

        if let Some(error) = self.task_error.take() {
            return Ok(Some(Err(error)));
        }

        Ok(result.map(|result| result.map(|_| self.exit_code().into())))
    }

    /// Waits for the job to complete or stop. Returns at once for a job that is already stopped.
    /// The job is stopped only once each of its tasks has stopped or ended.
    pub async fn wait(&mut self) -> Result<ExecutionResult, error::Error> {
        if matches!(self.state, JobState::Stopped) {
            return Ok(ExecutionResult::stopped());
        }

        if self.wait_for_tasks().await? {
            return Ok(ExecutionResult::stopped());
        }

        self.state = JobState::Done;

        if let Some(error) = self.task_error.take() {
            return Err(error);
        }

        Ok(self.exit_code().into())
    }

    /// Waits until each task of the job has stopped or ended, but leaves the job's status to be
    /// returned later; returns whether the job stopped.
    async fn wait_for_tasks(&mut self) -> Result<bool, error::Error> {
        let mut index = self.tasks.len();
        while index > 0 {
            index -= 1;
            if self.tasks[index].stopped {
                continue;
            }

            match self.tasks[index].task.wait().await? {
                JobTaskWaitResult::Completed(result) => {
                    self.tasks.remove(index);
                    self.record_exit_code_of_unfinished_stage(index, result.exit_code);
                }
                JobTaskWaitResult::Stopped => self.tasks[index].stopped = true,
            }
        }

        if self.settle_stopped_stages().await? {
            self.stop();
            return Ok(true);
        }

        Ok(self.take_over_stopped_pipeline())
    }

    /// For a pipeline whose tasks have each stopped or ended: finds each stopped task that
    /// ended, or that was continued, since it stopped. It waits again for a continued task,
    /// until that task ends or stops again, and records the exit code of each stage that ended.
    /// Returns whether a task is still stopped.
    pub(crate) async fn settle_stopped_stages(&mut self) -> Result<bool, error::Error> {
        let mut index = 0;
        while index < self.tasks.len() {
            if let Some(result) = self.tasks[index].task.poll() {
                self.take_ended_task(index, result);
                index = 0;
                continue;
            }

            if !self.tasks[index].task.poll_for_continue()? {
                index += 1;
                continue;
            }

            self.tasks[index].stopped = false;
            match self.tasks[index].task.wait().await? {
                JobTaskWaitResult::Completed(result) => {
                    self.tasks.remove(index);
                    self.record_exit_code_of_unfinished_stage(index, result.exit_code);
                }
                JobTaskWaitResult::Stopped => self.tasks[index].stopped = true,
            }
            index = 0;
        }

        Ok(!self.tasks.is_empty())
    }

    /// Takes over the job that the background job's pipeline made when it stopped, if it made
    /// one: the job then has that pipeline's stages, and is stopped. Returns whether it did.
    fn take_over_stopped_pipeline(&mut self) -> bool {
        let Some(pipeline) = self
            .stopped_pipeline_slot
            .as_ref()
            .and_then(StoppedPipelineSlot::take)
        else {
            return false;
        };

        self.tasks = pipeline.tasks;
        self.process_ids = pipeline.process_ids;
        self.last_stage_process_id = pipeline.last_stage_process_id;
        self.stage_exit_codes = pipeline.stage_exit_codes;
        self.status_stage = pipeline.status_stage;
        self.stop();
        self.stopped_at = pipeline.stopped_at.or(self.stopped_at);
        true
    }

    /// Records that the job stopped.
    fn stop(&mut self) {
        self.state = JobState::Stopped;
        self.stopped_at = Some(std::time::Instant::now());
        self.state_changed = true;
        self.stop_reported = false;
    }

    /// Returns whether the job is stopped, and the shell has not yet reported that stop.
    pub(crate) const fn has_unreported_stop(&self) -> bool {
        matches!(self.state, JobState::Stopped) && !self.stop_reported
    }

    /// Records that the shell reported the job's stop to the user.
    pub const fn mark_stop_reported(&mut self) {
        self.stop_reported = true;
    }

    /// Records that the job and each of its tasks run, and that the marks need to be given
    /// again, as for `bg` and `fg`.
    fn mark_running(&mut self) {
        self.resume_tasks();
        self.state_changed = true;
    }

    /// Records that the job and each of its tasks run, but keeps the marks, as for
    /// `kill -CONT`.
    fn resume_tasks(&mut self) {
        self.state = JobState::Running;
        self.stopped_at = None;
        for task in &mut self.tasks {
            task.stopped = false;
        }
    }

    /// Returns whether the job has ended: whether `wait` returned its status, or each of its
    /// tasks ended.
    pub fn has_terminated(&self) -> bool {
        self.is_done() || self.tasks.is_empty()
    }

    /// Brings the state of the job up to date: records each task that stopped, was continued,
    /// or ended, and the exit code of each stage that ended. The job is stopped only while each
    /// of its tasks is stopped.
    fn notice_continue(&mut self) -> Result<(), error::Error> {
        if matches!(self.state, JobState::Done) {
            return Ok(());
        }

        let mut index = 0;
        while index < self.tasks.len() {
            if let Some(result) = self.tasks[index].task.poll() {
                self.take_ended_task(index, result);
                continue;
            }

            let task = &mut self.tasks[index];
            if task.stopped {
                task.stopped = !task.task.poll_for_continue()?;
            } else {
                task.stopped = task.task.poll_for_stop()?;
            }
            index += 1;
        }

        if self.tasks.is_empty() && self.take_over_stopped_pipeline() {
            return Ok(());
        }

        let each_task_stopped =
            !self.tasks.is_empty() && self.tasks.iter().all(|task| task.stopped);
        if !each_task_stopped {
            if matches!(self.state, JobState::Stopped) {
                self.state_changed = true;
            }
            self.state = JobState::Running;
            self.stopped_at = None;
            return Ok(());
        }

        if !matches!(self.state, JobState::Stopped) {
            self.stop();
        }

        Ok(())
    }

    /// Waits until a stopped job runs again: until one of its stopped tasks is continued or
    /// ends.
    async fn wait_for_continue(&mut self) -> Result<(), error::Error> {
        #[allow(unused_mut, reason = "only mutated on some platforms")]
        let mut sigchld = sys::signal::chld_signal_listener()?;

        loop {
            self.notice_continue()?;
            if !matches!(self.state, JobState::Stopped) {
                return Ok(());
            }

            if sigchld.recv().await.is_none() {
                futures::future::pending::<()>().await;
            }
        }
    }

    /// Returns whether the job has a task that runs.
    fn has_running_tasks(&self) -> bool {
        matches!(self.state, JobState::Running) && self.tasks.iter().any(|task| !task.stopped)
    }

    /// Returns a future that yields when each task of the job has stopped or ended, for
    /// `JobManager::wait_for_first` to watch a job that it does not wait for. The job's status
    /// is left to be returned later.
    fn next_change(&mut self) -> JobEventFuture<'_> {
        Box::pin(async move { (self.id, self.wait_for_tasks().await.map(|_| None)) })
    }

    /// Returns a future for the job's next event, for `JobManager::wait_for_first`: for a
    /// stopped job, that it runs again; otherwise, that it completes or stops.
    fn next_event(&mut self) -> JobEventFuture<'_> {
        if matches!(self.state, JobState::Stopped) {
            return Box::pin(
                async move { (self.id, self.wait_for_continue().await.map(|()| None)) },
            );
        }

        Box::pin(async move { (self.id, self.wait().await.map(Some)) })
    }

    /// Returns the job's rank for the current-job and previous-job marks: a stopped job ranks
    /// above a running one, and a more recently stopped job, or else a newer job, ranks higher.
    const fn mark_rank(&self) -> (Option<std::time::Instant>, usize) {
        (self.stopped_at, self.id)
    }

    /// Removes a task that a poll found ended, and records the exit code of its stage; keeps
    /// the error of a task that failed.
    ///
    /// # Arguments
    ///
    /// * `index` - The index of the task among the job's tasks.
    /// * `result` - The result of the task.
    fn take_ended_task(&mut self, index: usize, result: Result<ExecutionResult, error::Error>) {
        self.tasks.remove(index);
        let exit_code = match result {
            Ok(result) => result.exit_code,
            Err(error) => {
                self.task_error = Some(error);
                ExecutionExitCode::GeneralError
            }
        };
        self.record_exit_code_of_unfinished_stage(index, exit_code);
    }

    /// Records the exit code of the stage of the given task, which has ended.
    ///
    /// # Arguments
    ///
    /// * `task_index` - The index of the task among the job's tasks.
    /// * `exit_code` - The exit code of the stage.
    fn record_exit_code_of_unfinished_stage(
        &mut self,
        task_index: usize,
        exit_code: ExecutionExitCode,
    ) {
        if let Some(stage_exit_code) = self
            .stage_exit_codes
            .iter_mut()
            .filter(|code| code.is_none())
            .nth(task_index)
        {
            *stage_exit_code = Some(exit_code);
        }
    }

    /// Records the exit code of the first of the job's tasks, which has ended.
    fn record_exit_code_of_first_task(&mut self, exit_code: ExecutionExitCode) {
        if let Some(stage_exit_code) = self.stage_exit_codes.iter_mut().find(|code| code.is_none())
        {
            *stage_exit_code = Some(exit_code);
        }
    }

    /// Returns the job's exit code: that of the stage of its pipeline that gives the job its
    /// status, or success if there's no such stage.
    pub(crate) fn exit_code(&self) -> ExecutionExitCode {
        let mut exit_codes = self.stage_exit_codes.iter().rev().flatten();
        let exit_code = match self.status_stage {
            StatusStage::Last => exit_codes.next(),
            StatusStage::LastFailed => exit_codes.find(|exit_code| !exit_code.is_success()),
        };

        exit_code.copied().unwrap_or_default()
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
            self.mark_running();
        } else {
            // As bash does for `fg`, continue it anyway: it may have been stopped without the
            // shell noticing yet (e.g., by reading from the terminal in the background).
            if self.continue_processes().is_ok() {
                self.resume_tasks();
            }
        }

        Ok(())
    }

    /// Continues the job's stopped processes: all of its process group, if it has one.
    fn continue_processes(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            return sys::signal::continue_process_group(pgid);
        }

        let pids: Vec<_> = self.live_process_ids().collect();
        if pids.is_empty() {
            return Err(error::ErrorKind::FailedToSendSignal.into());
        }

        for pid in pids {
            sys::signal::continue_process(pid)?;
        }

        Ok(())
    }

    /// Returns the process IDs of the job's processes that have not ended.
    fn live_process_ids(&self) -> impl Iterator<Item = sys::process::ProcessId> + '_ {
        self.tasks.iter().filter_map(|task| task.task.process_id())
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
        } else {
            let pids: Vec<_> = self.live_process_ids().collect();
            if pids.is_empty() {
                return Err(error::ErrorKind::FailedToSendSignal.into());
            }
            for pid in pids {
                sys::signal::kill_process(pid, signal)?;
            }
        }

        // As bash does, continue a stopped job sent SIGTERM or SIGHUP, so that it acts on it;
        // and one not known to be stopped, which may have stopped without the shell's noticing.
        if sys::signal::continue_stopped_on(signal) {
            self.continue_job()?;
        }

        if sys::signal::ends_stop(signal) {
            self.resume_tasks();
        }

        Ok(())
    }

    /// Tries to retrieve a "representative" pid for the job.
    pub fn representative_pid(&self) -> Option<sys::process::ProcessId> {
        self.tasks.iter().find_map(|task| task.task.process_id())
    }

    /// Returns the known process IDs of the job's processes, those that have ended included.
    pub fn process_ids(&self) -> impl Iterator<Item = sys::process::ProcessId> + '_ {
        self.process_ids.iter().copied()
    }

    /// Returns the process ID of the last stage of the job's pipeline and that stage's own exit
    /// code, if that stage had a process and has ended. bash keeps this status for `wait` with
    /// that process ID.
    pub fn last_stage_status(&self) -> Option<(sys::process::ProcessId, ExecutionExitCode)> {
        let pid = self.last_stage_process_id?;
        let exit_code = (*self.stage_exit_codes.last()?)?;
        Some((pid, exit_code))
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
        self.tasks.iter().find_map(|task| match &task.task {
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
        Job::new(
            [JobTask::Internal(tasks::TaskHandle::from_future(
                futures::future::pending(),
            ))],
            String::from("job"),
            JobState::Stopped,
        )
    }

    fn finished_job(exit_code: u8) -> Job {
        job_with_task(async move { Ok(Ok(ExecutionExitCode::Custom(exit_code).into())) })
    }

    fn task(exit_code: u8) -> JobTask {
        JobTask::Internal(tasks::TaskHandle::from_future(async move {
            Ok(Ok(ExecutionExitCode::from(exit_code).into()))
        }))
    }

    fn task_that_ends_on_signal(exit_code: u8) -> (JobTask, futures::channel::oneshot::Sender<()>) {
        let (sender, receiver) = futures::channel::oneshot::channel();
        let task = JobTask::Internal(tasks::TaskHandle::from_future(async move {
            let _ = receiver.await;
            Ok(Ok(ExecutionExitCode::from(exit_code).into()))
        }));
        (task, sender)
    }

    fn ended(exit_code: u8) -> JobStage {
        JobStage::Ended {
            exit_code: ExecutionExitCode::from(exit_code),
            process_id: None,
        }
    }

    fn pipeline_job(stages: impl IntoIterator<Item = JobStage>, status_stage: StatusStage) -> Job {
        Job::from_stages(stages, String::from("job"), JobState::Running, status_stage)
    }

    fn wait_for_exit_code(job: &mut Job) -> u8 {
        let result = futures::executor::block_on(job.wait()).unwrap();
        u8::from(result.exit_code)
    }

    #[test]
    fn wait_returns_the_status_of_the_last_stage_of_a_pipeline() {
        let mut job = pipeline_job(
            [JobStage::Task(task(4)), JobStage::Task(task(9))],
            StatusStage::Last,
        );

        assert_eq!(wait_for_exit_code(&mut job), 9);
    }

    #[test]
    fn wait_returns_the_status_of_a_last_stage_that_ended_before_the_job_was_made() {
        let mut job = pipeline_job([JobStage::Task(task(4)), ended(9)], StatusStage::Last);

        assert_eq!(wait_for_exit_code(&mut job), 9);
    }

    #[test]
    fn wait_returns_the_status_of_the_last_failed_stage_with_pipefail() {
        let mut job = pipeline_job(
            [
                JobStage::Task(task(5)),
                JobStage::Task(task(7)),
                JobStage::Task(task(0)),
            ],
            StatusStage::LastFailed,
        );

        assert_eq!(wait_for_exit_code(&mut job), 7);
    }

    #[test]
    fn wait_counts_a_failed_stage_that_ended_before_the_job_was_made_with_pipefail() {
        let mut job = pipeline_job([ended(4), JobStage::Task(task(0))], StatusStage::LastFailed);

        assert_eq!(wait_for_exit_code(&mut job), 4);
    }

    #[test]
    fn wait_returns_success_with_pipefail_when_no_stage_failed() {
        let mut job = pipeline_job([ended(0), JobStage::Task(task(0))], StatusStage::LastFailed);

        assert_eq!(wait_for_exit_code(&mut job), 0);
    }

    #[test]
    fn wait_keeps_the_status_of_a_stage_that_ended_in_a_cancelled_wait() {
        let (first, end_first) = task_that_ends_on_signal(4);
        let mut job = pipeline_job(
            [JobStage::Task(first), JobStage::Task(task(9))],
            StatusStage::Last,
        );
        assert!(job.wait().now_or_never().is_none());

        end_first.send(()).unwrap();

        assert_eq!(wait_for_exit_code(&mut job), 9);
    }

    #[test]
    fn poll_done_keeps_the_status_of_a_stage_that_ended_before_the_others() {
        let (last, end_last) = task_that_ends_on_signal(0);
        let mut job = pipeline_job(
            [JobStage::Task(task(4)), JobStage::Task(last)],
            StatusStage::LastFailed,
        );
        assert!(job.poll_done().unwrap().is_none());

        end_last.send(()).unwrap();

        assert_eq!(wait_for_exit_code(&mut job), 4);
    }

    fn poll_for_exit_code(job: &mut Job) -> Option<u8> {
        let result = job.poll_done().unwrap()?;
        Some(u8::from(result.unwrap().exit_code))
    }

    #[test]
    fn poll_done_returns_the_status_of_a_last_stage_that_ended_before_the_job_was_made() {
        let mut job = pipeline_job([JobStage::Task(task(4)), ended(9)], StatusStage::Last);

        assert_eq!(poll_for_exit_code(&mut job), Some(9));
    }

    #[test]
    fn poll_done_counts_a_failed_stage_that_ended_before_the_job_was_made_with_pipefail() {
        let mut job = pipeline_job([ended(4), JobStage::Task(task(0))], StatusStage::LastFailed);

        assert_eq!(poll_for_exit_code(&mut job), Some(4));
    }

    #[test]
    fn poll_returns_the_status_of_a_pipeline_that_has_completed() {
        let mut manager = JobManager::new();
        manager.add_as_current(pipeline_job(
            [ended(4), JobStage::Task(task(0))],
            StatusStage::LastFailed,
        ));

        let exit_codes: Vec<u8> = manager
            .poll()
            .unwrap()
            .into_iter()
            .map(|(_, result)| u8::from(result.unwrap().exit_code))
            .collect();

        assert_eq!(exit_codes, vec![4]);
    }

    #[test]
    fn process_ids_include_the_stages_that_ended_before_the_job_was_made() {
        let process = processes::ChildProcess::from_future(futures::future::pending())
            .native_child(Some(202), Some(202));
        let job = pipeline_job(
            [
                JobStage::Ended {
                    exit_code: ExecutionExitCode::from(4),
                    process_id: Some(101),
                },
                JobStage::Task(JobTask::External(process)),
                JobStage::Ended {
                    exit_code: ExecutionExitCode::from(0),
                    process_id: Some(303),
                },
            ],
            StatusStage::Last,
        );

        assert_eq!(job.process_ids().collect::<Vec<_>>(), vec![101, 202, 303]);
    }

    fn stage_exit_codes(job: &Job) -> Vec<Option<u8>> {
        job.stage_exit_codes
            .iter()
            .map(|exit_code| exit_code.map(u8::from))
            .collect()
    }

    #[test]
    fn settle_stopped_stages_records_the_stages_that_ended_since_the_stop() {
        let mut job = pipeline_job(
            [JobStage::Task(task(4)), JobStage::Task(task(0))],
            StatusStage::LastFailed,
        );

        let still_stopped = futures::executor::block_on(job.settle_stopped_stages()).unwrap();

        assert!(!still_stopped);
        assert!(job.tasks.is_empty());
        assert_eq!(u8::from(job.exit_code()), 4);
    }

    #[test]
    fn settle_stopped_stages_keeps_a_stage_that_is_still_stopped() {
        let mut job = pipeline_job(
            [
                JobStage::Task(JobTask::Internal(tasks::TaskHandle::from_future(
                    futures::future::pending(),
                ))),
                JobStage::Task(task(9)),
            ],
            StatusStage::Last,
        );

        let still_stopped = futures::executor::block_on(job.settle_stopped_stages()).unwrap();

        assert!(still_stopped);
        assert_eq!(stage_exit_codes(&job), vec![None, Some(9)]);
    }

    fn stopped_pipeline_job(
        stages: impl IntoIterator<Item = JobStage>,
        status_stage: StatusStage,
    ) -> Job {
        Job::from_stages(stages, String::from("job"), JobState::Stopped, status_stage)
    }

    fn background_job_whose_pipeline_stops(pipeline: Job) -> Job {
        let slot = StoppedPipelineSlot::default();
        let pipeline_slot = slot.clone();
        let task = JobTask::Internal(tasks::TaskHandle::from_future(async move {
            pipeline_slot.put(pipeline);
            Ok(Ok(ExecutionResult::stopped()))
        }));
        Job::new_background(task, String::from("job"), slot)
    }

    #[test]
    fn wait_takes_over_the_pipeline_of_a_background_job_that_stops() {
        let mut job = background_job_whose_pipeline_stops(stopped_pipeline_job(
            [JobStage::Task(task(7))],
            StatusStage::Last,
        ));

        let result = futures::executor::block_on(job.wait()).unwrap();

        assert_eq!(
            u8::from(result.exit_code),
            u8::from(ExecutionResult::stopped().exit_code)
        );
        assert!(matches!(job.state, JobState::Stopped));
        job.state = JobState::Running;
        assert_eq!(wait_for_exit_code(&mut job), 7);
    }

    #[test]
    fn poll_done_takes_over_the_pipeline_of_a_background_job_that_stops() {
        let mut job = background_job_whose_pipeline_stops(stopped_pipeline_job(
            [JobStage::Task(JobTask::Internal(
                tasks::TaskHandle::from_future(futures::future::pending()),
            ))],
            StatusStage::Last,
        ));

        assert!(job.poll_done().unwrap().is_none());

        assert!(matches!(job.state, JobState::Stopped));
    }

    #[test]
    fn poll_returns_the_error_of_a_task() {
        let mut manager = JobManager::new();
        manager.add_as_current(job_with_task(async {
            Ok(Err(error::ErrorKind::FailedToSendSignal.into()))
        }));

        let results = manager.poll().unwrap();

        assert_eq!(results.len(), 1);
        assert!(results[0].1.is_err());
    }

    #[test]
    fn poll_reports_a_task_that_failed() {
        let mut manager = JobManager::new();
        manager.add_as_current(job_with_task(async {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }));

        let results = manager.poll().unwrap();

        assert_eq!(results.len(), 1);
        assert!(manager.jobs.is_empty());
    }

    #[test]
    fn notice_continue_takes_over_a_pipeline_that_stopped_as_its_task_ended() {
        let stopped_pipeline = stopped_pipeline_job(
            [JobStage::Task(JobTask::Internal(
                tasks::TaskHandle::from_future(futures::future::pending()),
            ))],
            StatusStage::Last,
        );
        let slot = StoppedPipelineSlot::default();
        let mut job = Job::new_background(task(148), String::from("job"), slot.clone());
        slot.put(stopped_pipeline);

        job.notice_continue().unwrap();

        assert!(matches!(job.state, JobState::Stopped));
        assert_eq!(job.tasks.len(), 1);
    }

    #[tokio::test]
    async fn wait_for_first_skips_a_background_job_whose_pipeline_stops() {
        let mut manager = JobManager::new();
        manager.add_as_current(background_job_whose_pipeline_stops(stopped_pipeline_job(
            [JobStage::Task(JobTask::Internal(
                tasks::TaskHandle::from_future(futures::future::pending()),
            ))],
            StatusStage::Last,
        )));
        manager.add_as_current(finished_job(5));

        let result = manager.wait_for_first(&[1, 2]).await.unwrap();

        assert_eq!(
            result.map(|(result, _)| u8::from(result.exit_code)),
            Some(5)
        );
        assert_eq!(job_ids(&manager), vec![1]);
        assert!(matches!(manager.jobs[0].state, JobState::Stopped));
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

        assert_eq!(
            result.map(|(result, _)| u8::from(result.exit_code)),
            Some(4)
        );
        assert_eq!(job_ids(&manager), vec![1]);
    }

    #[test]
    fn wait_for_first_waits_only_for_the_given_jobs() {
        let mut manager = JobManager::new();
        manager.add_as_current(finished_job(5));
        manager.add_as_current(finished_job(6));

        let result = futures::executor::block_on(manager.wait_for_first(&[2])).unwrap();

        assert_eq!(
            result.map(|(result, _)| u8::from(result.exit_code)),
            Some(6)
        );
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
