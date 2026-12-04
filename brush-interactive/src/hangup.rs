//! Coordinates shutdown when the process's terminal hangs up.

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

#[cfg(unix)]
pub(crate) struct Watch(signal_hook::SigId);

#[cfg(not(unix))]
pub(crate) struct Watch;

#[cfg(unix)]
pub(crate) fn watch(enabled: bool) -> std::io::Result<Option<Watch>> {
    enabled.then(Watch::install).transpose()
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps, reason = "shares the Unix interface")]
pub(crate) const fn watch(_enabled: bool) -> std::io::Result<Option<Watch>> {
    Ok(None)
}

#[cfg(unix)]
impl Watch {
    fn install() -> std::io::Result<Self> {
        use signal_hook::{consts::SIGHUP, low_level::register};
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
        WATCHING.store(true, Ordering::Relaxed);
        Ok(Self(registration))
    }
}

#[cfg(unix)]
impl Drop for Watch {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.0);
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
