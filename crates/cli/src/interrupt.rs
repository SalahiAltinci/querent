//! Ctrl-C ends the program, except while a statement runs.

use std::{io, mem::MaybeUninit, ptr, sync::OnceLock};

use tokio::signal::unix::{Signal, SignalKind, signal};

/// Receives Ctrl-C until it is dropped. After that Ctrl-C ends the program again, which tokio
/// alone wouldn't do: its handler stays for good, whether somebody listens or not.
pub struct Caught(Signal);

impl Caught {
    pub fn new() -> io::Result<Self> {
        static HANDLER: OnceLock<libc::sigaction> = OnceLock::new();
        // Only the first call sets the handler, and tokio doesn't notice that it is taken away.
        let signal = signal(SignalKind::interrupt())?;
        set(HANDLER.get_or_init(current));
        Ok(Self(signal))
    }

    pub async fn next(&mut self) {
        // `None` can't happen, says its documentation.
        self.0.recv().await;
    }
}

impl Drop for Caught {
    fn drop(&mut self) {
        let mut default = current();
        default.sa_sigaction = libc::SIG_DFL;
        set(&default);
    }
}

fn current() -> libc::sigaction {
    let mut action = MaybeUninit::uninit();
    // SAFETY: without a new action the call only writes the current one to `action`. It fails
    // only for a number that is no signal.
    unsafe {
        libc::sigaction(libc::SIGINT, ptr::null(), action.as_mut_ptr());
        action.assume_init()
    }
}

fn set(action: &libc::sigaction) {
    // SAFETY: the action is the default or the one that tokio has set, whose handler is made
    // for this and never goes away.
    unsafe { libc::sigaction(libc::SIGINT, action, ptr::null_mut()) };
}
