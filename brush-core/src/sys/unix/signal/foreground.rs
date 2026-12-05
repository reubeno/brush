//! Synchronous SIGINT observation while a foreground trap can run.

use std::{
    io,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use nix::{
    libc,
    sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction},
};

static PENDING: AtomicBool = AtomicBool::new(false);
// Count overlapping pipelines. Restore the original disposition after the
// outermost observer, including when execution unwinds before waiting.
static WATCHERS: Mutex<Option<(usize, SigAction)>> = Mutex::new(None);

extern "C" fn record_interrupt(_: libc::c_int) {
    PENDING.store(true, Ordering::Release);
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "non-Unix targets have no POSIX interrupt trap"
)]
pub(crate) const fn interrupt_trap() -> Option<crate::traps::TrapSignal> {
    Some(crate::traps::TrapSignal::Signal(Signal::SIGINT))
}

pub(crate) struct ForegroundInterrupt {
    pending: &'static AtomicBool,
}

impl ForegroundInterrupt {
    pub(crate) fn watch() -> io::Result<Option<Self>> {
        let mut watchers = WATCHERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((count, _)) = &mut *watchers {
            *count += 1;
        } else {
            if Self::disposition_is_ignored()? {
                return Ok(None);
            }
            PENDING.store(false, Ordering::Relaxed);
            let action = SigAction::new(
                SigHandler::Handler(record_interrupt),
                SaFlags::SA_RESTART,
                SigSet::empty(),
            );
            // SAFETY: the handler only writes one atomic flag and has static lifetime.
            let previous = unsafe { sigaction(Signal::SIGINT, &action) }?;
            *watchers = Some((1, previous));
        }
        drop(watchers);
        Ok(Some(Self { pending: &PENDING }))
    }

    // Do not let a lazy Tokio listener replace the foreground handler or a
    // disposition inherited as SIG_IGN.
    pub(crate) fn suppress_async_listener() -> bool {
        Self::is_watching() || Self::disposition_is_ignored().unwrap_or(false)
    }

    pub(crate) fn is_watching() -> bool {
        WATCHERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    pub(crate) fn take_for_wait() -> bool {
        PENDING.swap(false, Ordering::AcqRel)
    }

    fn disposition_is_ignored() -> io::Result<bool> {
        let mut action = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: the null new action queries the disposition and initializes the output.
        if unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), action.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: sigaction above succeeded.
        Ok(unsafe { action.assume_init() }.sa_sigaction == libc::SIG_IGN)
    }

    pub(crate) fn take(&self) -> bool {
        // Functions and their inner pipelines share one shell. Once the inner
        // pipeline has run the trap, the caller must not deliver it again.
        self.pending.swap(false, Ordering::AcqRel)
    }
}

impl Drop for ForegroundInterrupt {
    fn drop(&mut self) {
        let mut watchers = WATCHERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((count, previous)) = &mut *watchers {
            *count -= 1;
            if *count == 0 {
                // SAFETY: restore the disposition returned when the first observer installed ours.
                let _ = unsafe { sigaction(Signal::SIGINT, previous) };
                *watchers = None;
            }
        }
    }
}
