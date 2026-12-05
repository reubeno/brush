//! Coordinates shutdown when the process's terminal hangs up.

#[cfg(unix)]
use std::io::IsTerminal as _;

use brush_core::traps::{TrapHandlerConfig, TrapSignal};

#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(unix)]
static WATCHING: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(all(unix, reedline_backend))]
pub(crate) fn editor_break_flag() -> std::sync::Arc<AtomicBool> {
    static FLAG: std::sync::LazyLock<std::sync::Arc<AtomicBool>> =
        std::sync::LazyLock::new(Default::default);
    FLAG.clone()
}

pub(crate) struct Watch {
    pub(crate) signal: TrapSignal,
    pub(crate) shutdown: std::sync::Arc<tokio::sync::Notify>,
    #[cfg(unix)]
    handle: signal_hook::iterator::Handle,
    #[cfg(unix)]
    wake_read: Option<ReadWake>,
    #[cfg(unix)]
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
struct ReadWake(signal_hook::SigId);

#[cfg(unix)]
impl Drop for ReadWake {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.0);
    }
}

#[cfg(unix)]
pub(crate) fn watch(
    enabled: bool,
    traps: &mut TrapHandlerConfig,
) -> std::io::Result<Option<Watch>> {
    enabled.then(|| Watch::install(traps)).transpose()
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps, reason = "shares the Unix interface")]
pub(crate) const fn watch(
    _enabled: bool,
    _traps: &mut TrapHandlerConfig,
) -> std::io::Result<Option<Watch>> {
    Ok(None)
}

#[cfg(unix)]
impl Watch {
    fn install(traps: &mut TrapHandlerConfig) -> std::io::Result<Self> {
        use signal_hook::{consts::SIGHUP, iterator::Signals};
        use std::sync::Arc;

        REQUESTED.store(false, Ordering::Relaxed);
        #[cfg(reedline_backend)]
        let editor_break = editor_break_flag();
        #[cfg(reedline_backend)]
        editor_break.store(false, Ordering::Relaxed);

        // A terminal read can fail as soon as the terminal hangs up, before
        // the worker runs. Record the request in the signal handler itself.
        // SAFETY: the handler only writes to atomics.
        let wake_read = ReadWake(unsafe {
            signal_hook::low_level::register(SIGHUP, move || {
                REQUESTED.store(true, Ordering::Release);
                #[cfg(reedline_backend)]
                editor_break.store(true, Ordering::Release);
            })
        }?);
        let signal = "HUP".parse().map_err(std::io::Error::other)?;
        let handled = traps.observe_handler(signal);
        let mut signals = Signals::new([SIGHUP])?;
        let handle = signals.handle();
        let shutdown = Arc::new(tokio::sync::Notify::new());
        let wake = shutdown.clone();
        let worker = std::thread::Builder::new()
            .name("brush-hangup".into())
            .spawn(move || {
                for _ in signals.forever() {
                    // A trap runs after the foreground command returns. The default
                    // action must wake the shell immediately, even if the child ignores HUP.
                    if pending_request() && !handled() {
                        signal_foreground_job(signal);
                        wake.notify_one();
                    }
                }
            })?;
        WATCHING.store(true, Ordering::Relaxed);
        Ok(Self {
            signal,
            shutdown,
            handle,
            wake_read: Some(wake_read),
            worker: Some(worker),
        })
    }
}

#[cfg(unix)]
fn signal_foreground_job(signal: TrapSignal) {
    use brush_core::sys::{signal::kill_process, terminal};

    if let (Some(foreground), Some(shell_group)) = (
        terminal::get_foreground_pid(),
        terminal::get_process_group_id(),
    ) && foreground > 0
        && foreground != shell_group
    {
        // A negative PID addresses the process group. Never target our own group.
        let _ = kill_process(-foreground, signal);
    }
}

#[cfg(unix)]
impl Drop for Watch {
    fn drop(&mut self) {
        drop(self.wake_read.take());
        self.handle.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        WATCHING.store(false, Ordering::Relaxed);
        REQUESTED.store(false, Ordering::Relaxed);
        #[cfg(reedline_backend)]
        editor_break_flag().store(false, Ordering::Relaxed);
    }
}

#[cfg(unix)]
fn pending_request() -> bool {
    REQUESTED.load(Ordering::Acquire)
}

#[cfg(unix)]
pub(crate) fn take_request() -> bool {
    REQUESTED.swap(false, Ordering::AcqRel)
}

#[cfg(not(unix))]
pub(crate) const fn take_request() -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn take_foreground_request() -> bool {
    // A closed terminal must go through the input loop's hangup cleanup.
    if !pending_request() || !std::io::stdin().is_terminal() || !take_request() {
        return false;
    }
    #[cfg(reedline_backend)]
    editor_break_flag().store(false, Ordering::Release);
    true
}

#[cfg(not(unix))]
pub(crate) const fn take_foreground_request() -> bool {
    false
}

/// Waits for native terminal input or the shutdown request, without polling
/// redirected input or terminal implementations owned by an embedder.
#[cfg(all(unix, any(feature = "vt", feature = "minimal")))]
pub(crate) fn wait_for_stdin() -> std::io::Result<bool> {
    use brush_core::{openfiles::OpenFile, sys::poll::poll_for_input};
    use std::time::Duration;

    if !WATCHING.load(Ordering::Relaxed) {
        return Ok(true);
    }

    let input = OpenFile::from(std::io::stdin());
    while !pending_request() {
        if poll_for_input(&input, Duration::from_millis(100))? {
            return Ok(!pending_request());
        }
    }
    Ok(false)
}
