//! One lock helper for the daemon's state mutexes (issue #9): every lock here
//! holds derived, bounded state, so a panicking holder must not cascade into a
//! dead daemon where every later `lock()` panics with no diagnostic.
//!
//! [`lock_state`] recovers a poisoned lock with a once-per-panic stderr
//! diagnostic and hands the inner state back. The recovered state is sound per
//! lock: the hub's `register`/`unregister` only ever write whole
//! `Option<ActiveSession>` values, a close request is a single `DeviceId` and a
//! stale `GrantWatch` is corrected by the tick's reload (its mtime moved) or by
//! the next `current_grant` re-read; the control channel's slot and pending
//! consent are whole `Option` values and its writer serializes bounded lines
//! the app ignores when malformed; the frame source's queue is count- and
//! age-bounded, its waker coalesces tokens and its ages a fixed sample window;
//! the zenity strip is a whole `Option<Child>` that `hide_strip` kills and
//! reaps. So the next acquirer logs a warn and carries on; the happy path is
//! unchanged. The poison is cleared, so the diagnostic fires once per panic
//! rather than on every later acquire.

use std::sync::{Mutex, MutexGuard};

/// Lock one of the daemon's state mutexes, recovering from poison with a
/// diagnostic (issue #9). `what` names the state in the warning.
pub(crate) fn lock_state<'a, T>(lock: &'a Mutex<T>, what: &str) -> MutexGuard<'a, T> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("warning: the {what} state lock was poisoned; recovering its state");
            lock.clear_poison();
            poisoned.into_inner()
        }
    }
}

/// Poison a lock the way a panicking holder does: take the guard, panic while
/// still holding it. The panic stays inside the scoped thread; the poison
/// remains. The recovery tests use it to prove [`lock_state`] end to end.
#[cfg(test)]
pub(crate) fn poison<T: Send>(lock: &Mutex<T>) {
    let _ = std::panic::catch_unwind(|| {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _guard = lock.lock().unwrap();
                panic!("poison on purpose");
            });
        });
    });
}
