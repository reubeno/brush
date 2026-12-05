//! Coordinates shutdown when the process's terminal hangs up.

#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

use brush_core::traps::{TrapHandlerConfig, TrapSignal};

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

#[cfg(unix)]
pub(crate) struct Watch {
    pub(crate) signal: TrapSignal,
    pub(crate) shutdown: std::sync::Arc<tokio::sync::Notify>,
    registration: signal_hook::SigId,
    handle: signal_hook::iterator::Handle,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(unix))]
pub(crate) struct Watch {
    pub(crate) signal: TrapSignal,
    pub(crate) shutdown: std::sync::Arc<tokio::sync::Notify>,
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
        use signal_hook::{consts::SIGHUP, iterator::Signals, low_level::register};
        let signal = "HUP".parse().map_err(std::io::Error::other)?;
        let handled = traps.observe_handler(signal);
        REQUESTED.store(false, Ordering::Relaxed);
        #[cfg(reedline_backend)]
        let editor_break = editor_break_flag();
        #[cfg(reedline_backend)]
        editor_break.store(false, Ordering::Relaxed);

        // SAFETY: the signal handler only stores to atomics. In particular, saving
        // history and restoring the terminal are deferred to the ordinary exit path.
        let registration = unsafe {
            register(SIGHUP, move || {
                REQUESTED.store(true, Ordering::Relaxed);
                // Reedline clears its break flag once it returns to its caller.
                #[cfg(reedline_backend)]
                editor_break.store(true, Ordering::Relaxed);
            })
        }?;
        let mut signals = match Signals::new([SIGHUP]) {
            Ok(signals) => signals,
            Err(error) => {
                signal_hook::low_level::unregister(registration);
                return Err(error);
            }
        };
        let handle = signals.handle();
        let shutdown = std::sync::Arc::new(tokio::sync::Notify::new());
        let wake = shutdown.clone();
        let worker = std::thread::Builder::new()
            .name("brush-hangup".into())
            .spawn(move || {
                for _ in signals.forever() {
                    if !handled() {
                        let _ = signal_foreground_job(signal);
                        wake.notify_one();
                    }
                }
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                signal_hook::low_level::unregister(registration);
                return Err(error);
            }
        };
        WATCHING.store(true, Ordering::Relaxed);
        Ok(Self {
            signal,
            shutdown,
            registration,
            handle,
            worker: Some(worker),
        })
    }
}

#[cfg(unix)]
impl Drop for Watch {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        signal_hook::low_level::unregister(self.registration);
        WATCHING.store(false, Ordering::Relaxed);
        REQUESTED.store(false, Ordering::Relaxed);
        #[cfg(reedline_backend)]
        editor_break_flag().store(false, Ordering::Relaxed);
    }
}

#[cfg(unix)]
pub(crate) fn requested() -> bool {
    REQUESTED.load(Ordering::Relaxed)
}

#[cfg(not(unix))]
pub(crate) const fn requested() -> bool {
    false
}

pub(crate) fn take_request() -> bool {
    #[cfg(unix)]
    {
        REQUESTED.swap(false, Ordering::AcqRel)
    }
    #[cfg(not(unix))]
    false
}

#[cfg(unix)]
fn signal_foreground_job(signal: TrapSignal) -> Result<(), brush_core::Error> {
    use brush_core::sys::{signal::kill_process, terminal};
    let group = terminal::get_foreground_pid()
        .filter(|&pgid| pgid > 0)
        .or_else(brush_core::terminal::foreground_job_group);
    if let Some(group) = group
        && Some(group) != terminal::get_process_group_id()
    {
        kill_process(-group, signal)?;
    }
    Ok(())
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
    while !requested() {
        if poll_for_input(&input, Duration::from_millis(100))? {
            return Ok(!requested());
        }
    }
    Ok(false)
}
