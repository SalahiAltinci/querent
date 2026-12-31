//! The window of macOS, through its framework LocalAuthentication. Tests never get here, see
//! `presence.rs`: this is only compiled and read, and a person tries it with `querent approve
//! --try`.

use std::{
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

use block2::RcBlock;
use objc2::{rc::autoreleasepool, runtime::Bool};
use objc2_foundation::{NSError, NSString};
use objc2_local_authentication::{LAContext, LAError, LAPolicy};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::Proof;

enum Event {
    /// The code is there when it hasn't worked.
    Reply { success: bool, code: Option<isize> },
    /// Nobody waits for the answer any more.
    Close,
}

/// Tells the thread that owns the window to close it, whatever ends the wait.
struct CloseAtTheEnd(Sender<Event>);

impl Drop for CloseAtTheEnd {
    fn drop(&mut self) {
        // The thread is gone when it has its answer.
        let _ = self.0.send(Event::Close);
    }
}

/// Asks for Touch ID or the password, once.
pub async fn ask(question: &str, closed: &CancellationToken) -> Proof {
    let question = question.to_owned();
    let (events, inbox) = mpsc::channel();
    let _close = CloseAtTheEnd(events.clone());
    let (sender, answer) = oneshot::channel();
    // The context has to stay on one thread, and a task of tokio can change its own.
    let started = thread::Builder::new()
        .name("presence".to_owned())
        .spawn(move || sender.send(evaluate(&question, events, &inbox)));
    if started.is_err() {
        return Proof::Missing("this computer can't start another thread".to_owned());
    }
    tokio::select! {
        proof = answer => {
            proof.unwrap_or_else(|_| Proof::Missing("asking the system has crashed".to_owned()))
        }
        () = closed.cancelled() => Proof::Missing("it was closed".to_owned()),
    }
}

fn evaluate(question: &str, events: Sender<Event>, inbox: &Receiver<Event>) -> Proof {
    autoreleasepool(|_| {
        // Always a new one: a context remembers that somebody was there.
        // SAFETY: `new` has no preconditions.
        let context = unsafe { LAContext::new() };
        // Nor does unlocking the screen a moment ago count. This is the default, but it matters.
        // SAFETY: any number of seconds is allowed.
        unsafe { context.setTouchIDAuthenticationAllowableReuseDuration(0.0) };
        let reply = RcBlock::new(move |success: Bool, error: *mut NSError| {
            // SAFETY: the system passes null or an error that lives until the block returns.
            let code = unsafe { error.as_ref() }.map(NSError::code);
            let success = success.as_bool();
            // Nobody listens after the window was closed from here.
            let _ = events.send(Event::Reply { success, code });
        });
        let question = NSString::from_str(question);
        // SAFETY: the text isn't empty, which is what the system insists on. The block can be
        // called on any thread, because all it holds is a `Sender`, and `context` lives until the
        // answer is there.
        unsafe {
            context.evaluatePolicy_localizedReason_reply(
                LAPolicy::DeviceOwnerAuthentication,
                &question,
                &reply,
            );
        }
        match inbox.recv() {
            Ok(Event::Reply { success, code }) => proof(success, code),
            Ok(Event::Close) | Err(_) => {
                // SAFETY: may be called at any time. It closes the window.
                unsafe { context.invalidate() };
                Proof::Missing("it was closed".to_owned())
            }
        }
    })
}

/// Only a success without any error is one.
fn proof(success: bool, code: Option<isize>) -> Proof {
    let code = match (success, code) {
        (true, None) => return Proof::Given,
        (_, code) => LAError(code.unwrap_or(0)),
    };
    Proof::Missing(match code {
        LAError::UserCancel => return Proof::Cancelled,
        LAError::AuthenticationFailed => "the password or the finger was wrong".to_owned(),
        LAError::PasscodeNotSet => "this user of the Mac has no password".to_owned(),
        LAError::NotInteractive => NO_SCREEN.to_owned(),
        LAError::SystemCancel => {
            "the system has closed the window, for example because the screen was locked".to_owned()
        }
        LAError(code) => format!("the system answers with the error {code}"),
    })
}

const NO_SCREEN: &str = "this engine has no screen, for example because it was started over SSH. \
     `querent stop` ends it, and the next command in a terminal of the Mac itself starts a new one";

/// Whether the engine belongs to somebody who sits at the screen. It asks nobody.
pub fn problem() -> Option<String> {
    /// `callerSecuritySession`
    const OWN: u32 = u32::MAX;
    /// `sessionHasGraphicAccess`
    const HAS_SCREEN: u32 = 0x10;
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SessionGetInfo(session: u32, id: *mut u32, attributes: *mut u32) -> i32;
    }
    let (mut id, mut attributes) = (0, 0);
    // SAFETY: both pointers are valid for writing during the call.
    let status = unsafe { SessionGetInfo(OWN, &mut id, &mut attributes) };
    // When it doesn't tell, the window will.
    (status == 0 && attributes & HAS_SCREEN == 0).then(|| NO_SCREEN.to_owned())
}
