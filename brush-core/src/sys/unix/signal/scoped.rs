//! Observe signals during a shell operation, restoring prior process dispositions.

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

use crate::traps::TrapSignal;

// Only the ordinary signals represented by nix::Signal are supported.
const SLOTS: usize = 128;
static PENDING: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];
pub(super) static WATCHERS: [Mutex<Option<(usize, SigAction)>>; SLOTS] =
    [const { Mutex::new(None) }; SLOTS];

extern "C" fn receive(signal: libc::c_int) {
    let Ok(index) = usize::try_from(signal) else {
        return;
    };
    if let Some(pending) = PENDING.get(index) {
        pending.store(true, Ordering::Release);
    }
}

pub(crate) struct ScopedSignal {
    signal: Signal,
    index: usize,
}

impl ScopedSignal {
    pub(crate) fn watch_with_disposition(
        signal: TrapSignal,
        ignore: bool,
    ) -> io::Result<Option<Self>> {
        let TrapSignal::Signal(signal) = signal else {
            return Ok(None);
        };
        let index = signal_index(signal);
        let mut watchers = WATCHERS[index]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((count, _)) = &mut *watchers {
            *count += 1;
        } else {
            if disposition_is_ignored(signal)? {
                return Ok(None);
            }
            PENDING[index].store(false, Ordering::Relaxed);
            let action = SigAction::new(
                if ignore {
                    SigHandler::SigIgn
                } else {
                    SigHandler::Handler(receive)
                },
                SaFlags::SA_RESTART,
                SigSet::empty(),
            );
            // SAFETY: receive only stores to a static atomic flag.
            let previous = unsafe { sigaction(signal, &action) }?;
            *watchers = Some((1, previous));
        }
        drop(watchers);
        Ok(Some(Self { signal, index }))
    }

    pub(crate) fn take(&self) -> Option<TrapSignal> {
        // A nested pipeline can consume the notification on behalf of its caller.
        PENDING[self.index]
            .swap(false, Ordering::AcqRel)
            .then_some(TrapSignal::Signal(self.signal))
    }
}

impl Drop for ScopedSignal {
    fn drop(&mut self) {
        let mut watchers = WATCHERS[self.index]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((count, previous)) = &mut *watchers {
            *count -= 1;
            if *count == 0 {
                // SAFETY: this restores the action returned when the first observer started.
                let _ = unsafe { sigaction(self.signal, previous) };
                *watchers = None;
            }
        }
    }
}

pub(super) fn signal_index(signal: Signal) -> usize {
    usize::try_from(signal as i32).unwrap_or_default()
}

pub(super) fn disposition_is_ignored(signal: Signal) -> io::Result<bool> {
    let mut current = std::mem::MaybeUninit::<libc::sigaction>::uninit();
    // SAFETY: a null action queries the disposition and initializes current.
    if unsafe { libc::sigaction(signal as i32, std::ptr::null(), current.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: sigaction succeeded.
    Ok(unsafe { current.assume_init() }.sa_sigaction == libc::SIG_IGN)
}
