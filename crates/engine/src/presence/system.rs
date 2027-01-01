//! The window of macOS, through its framework LocalAuthentication. Tests never get here, see
//! `presence.rs`: this is only compiled and read, and a person tries it with `querent approve
//! --try`.

use std::{sync::mpsc, thread};

use block2::RcBlock;
use objc2::{rc::autoreleasepool, runtime::Bool};
use objc2_foundation::{NSError, NSString};
use objc2_local_authentication::{LAContext, LAError, LAPolicy};
use tokio::sync::oneshot;

use super::{
    AUTHENTICATION_FAILED, NO_SCREEN, NOT_INTERACTIVE, PASSCODE_NOT_SET, Proof, SYSTEM_CANCEL,
    USER_CANCEL, proof,
};

const _: () = {
    assert!(LAError::AuthenticationFailed.0 == AUTHENTICATION_FAILED);
    assert!(LAError::UserCancel.0 == USER_CANCEL);
    assert!(LAError::SystemCancel.0 == SYSTEM_CANCEL);
    assert!(LAError::PasscodeNotSet.0 == PASSCODE_NOT_SET);
    assert!(LAError::NotInteractive.0 == NOT_INTERACTIVE);
};

/// Asks for Touch ID or the password, once. There is no way to close the window from here, see
/// `Presence::ask`: also a future that is dropped leaves it open.
pub async fn ask(question: &str) -> Proof {
    let question = question.to_owned();
    let (sender, answer) = oneshot::channel();
    // The context has to stay on one thread, and a task of tokio can change its own.
    let started = thread::Builder::new()
        .name("presence".to_owned())
        .spawn(move || sender.send(evaluate(&question)));
    if started.is_err() {
        return Proof::Missing("this computer can't start another thread".to_owned());
    }
    let proof = answer.await;
    proof.unwrap_or_else(|_| Proof::Missing("asking the system has crashed".to_owned()))
}

fn evaluate(question: &str) -> Proof {
    let (sender, answer) = mpsc::channel();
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
            // The thread below waits for this for as long as it takes.
            let _ = sender.send((success.as_bool(), code));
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
        match answer.recv() {
            Ok((success, code)) => proof(success, code),
            // The system has thrown the block away without calling it.
            Err(_) => Proof::Missing("the system gave no answer".to_owned()),
        }
    })
}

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
