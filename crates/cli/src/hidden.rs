//! Questions whose answers must not be on the screen.
//!
//! `rpassword` alone asks first and hides afterwards, and shows again what is typed while an
//! answer is checked. So this module hides, and `rpassword` only reads and edits the line.

use std::{
    fs::{File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    mem::MaybeUninit,
    os::fd::AsRawFd,
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

use libc::{c_int, sigaction, termios};
use querent_core::Secret;

use crate::terminal::{self, NOT_UTF8, end_of_input};

/// Bracketed paste: the terminal then says where a pasted text begins and ends, so that its line
/// breaks don't answer questions.
const PASTE_ON: &[u8] = b"\x1b[?2004h";
const PASTE_OFF: &[u8] = b"\x1b[?2004l";

/// The terminal while it doesn't show what is typed. It is back to normal when this is dropped,
/// and also when a signal ends the program.
pub struct Hidden {
    terminal: File,
    modes: &'static Modes,
    /// What the signals did before.
    actions: Vec<(c_int, sigaction)>,
}

struct Modes {
    file: c_int,
    normal: termios,
    hidden: termios,
    /// For a line editor, which wants to know what is pasted.
    is_editor: bool,
}

/// For the signal handler. Null while nothing is hidden.
static HIDDEN: AtomicPtr<Modes> = AtomicPtr::new(ptr::null_mut());

impl Hidden {
    pub fn new() -> io::Result<Self> {
        Self::with(true)
    }

    /// For a line editor: Ctrl-C arrives as a key, so that the editor can say what it leaves
    /// undone. Signals that others send still show the terminal again and end the program.
    pub fn for_editing() -> io::Result<Self> {
        Self::with(false)
    }

    fn with(ctrl_c_is_a_signal: bool) -> io::Result<Self> {
        let terminal = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
        let mut normal = MaybeUninit::uninit();
        // SAFETY: the pointer is valid for writing one `termios`.
        if unsafe { libc::tcgetattr(terminal.as_raw_fd(), normal.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `tcgetattr` has filled it, because it reported no error.
        let normal: termios = unsafe { normal.assume_init() };
        let mut hidden = normal;
        hidden.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::IEXTEN);
        hidden.c_cc[libc::VMIN] = 1;
        hidden.c_cc[libc::VTIME] = 0;
        if !ctrl_c_is_a_signal {
            hidden.c_lflag &= !libc::ISIG;
        }
        // Ctrl-C still sends its signal. Stopping the program would show the terminal again.
        hidden.c_cc[libc::VSUSP] = libc::_POSIX_VDISABLE;
        hidden.c_cc[libc::VQUIT] = libc::_POSIX_VDISABLE;
        // Never given back, because a signal can arrive at any time. That is a few bytes for
        // each question.
        let modes = Box::leak(Box::new(Modes {
            file: terminal.as_raw_fd(),
            normal,
            hidden,
            is_editor: !ctrl_c_is_a_signal,
        }));
        HIDDEN.store(modes, Ordering::Release);
        let mut hidden = Self {
            terminal,
            modes,
            actions: Vec::new(),
        };
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            hidden.catch(signal, restore_and_end);
        }
        // Only so that it interrupts reading, see there.
        hidden.catch(libc::SIGCONT, do_nothing);
        hidden.hide()?;
        Ok(hidden)
    }

    /// Asks one question. Between two of them the terminal stays hidden.
    pub fn ask(&mut self, question: &str) -> io::Result<Secret> {
        loop {
            let answer = self.ask_once(question)?;
            // `rpassword` puts this in the place of what isn't UTF-8.
            if !answer.expose().contains(char::REPLACEMENT_CHARACTER) {
                return Ok(answer);
            }
            self.say(NOT_UTF8)?;
        }
    }

    fn ask_once(&mut self, question: &str) -> io::Result<Secret> {
        terminal::blank_now();
        self.hide()?;
        self.terminal.write_all(question.as_bytes())?;
        let config = rpassword::ConfigBuilder::new()
            .input_reader(self)
            .output_discard()
            .build();
        let answer = rpassword::read_password_with_config(config).map(Secret::new);
        self.terminal.write_all(b"\n")?;
        answer.map_err(|error| match error.kind() {
            ErrorKind::UnexpectedEof => end_of_input(),
            _ => error,
        })
    }

    /// Whether a key arrives within this time.
    pub fn has_input(&self, milliseconds: i32) -> bool {
        // `select`, because `poll` on macOS can't watch `/dev/tty`: it says at once that the
        // file is not valid, and reading then blocks.
        let file = self.terminal.as_raw_fd();
        if usize::try_from(file).is_ok_and(|file| file >= libc::FD_SETSIZE) {
            return true;
        }
        // `select` refuses a million microseconds or more.
        let mut time = libc::timeval {
            tv_sec: (milliseconds / 1000).into(),
            tv_usec: (milliseconds % 1000 * 1000) as libc::suseconds_t,
        };
        // SAFETY: all zeros is an empty `fd_set`, the file is below its size, and all pointers
        // are valid for the call or null.
        unsafe {
            let mut files: libc::fd_set = MaybeUninit::zeroed().assume_init();
            libc::FD_SET(file, &mut files);
            let none = ptr::null_mut();
            libc::select(file + 1, &mut files, none, none, &mut time) > 0
        }
    }

    pub fn say(&mut self, line: &str) -> io::Result<()> {
        terminal::blank_now();
        writeln!(self.terminal, "{line}")
    }

    fn hide(&self) -> io::Result<()> {
        set(self.modes.file, &self.modes.hidden, libc::TCSANOW)?;
        if self.modes.is_editor {
            (&self.terminal).write_all(PASTE_ON)?;
        }
        Ok(())
    }

    fn catch(&mut self, signal: c_int, handler: extern "C" fn(c_int)) {
        // SAFETY: all zeros is a valid `sigaction`: no flags and no blocked signals.
        let mut new: sigaction = unsafe { MaybeUninit::zeroed().assume_init() };
        new.sa_sigaction = handler as *const () as libc::sighandler_t;
        let mut old = MaybeUninit::uninit();
        // SAFETY: both pointers are valid, and the handlers only do what is allowed in one.
        if unsafe { sigaction(signal, &new, old.as_mut_ptr()) } != 0 {
            return;
        }
        // SAFETY: the call has filled it, because it reported no error.
        let old: sigaction = unsafe { old.assume_init() };
        if old.sa_sigaction == libc::SIG_IGN {
            // As under `nohup`. It stays ignored.
            // SAFETY: the action comes from the system.
            unsafe { sigaction(signal, &old, ptr::null_mut()) };
        } else {
            self.actions.push((signal, old));
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        // What was typed ahead goes away: it may be a passphrase, and whoever reads next would
        // show it. An error means that the terminal is gone.
        if self.modes.is_editor {
            let _ = self.terminal.write_all(PASTE_OFF);
        }
        let _ = set(self.modes.file, &self.modes.normal, libc::TCSAFLUSH);
        HIDDEN.store(ptr::null_mut(), Ordering::Release);
        for (signal, old) in &self.actions {
            // SAFETY: the action comes from the system.
            unsafe { sigaction(*signal, old, ptr::null_mut()) };
        }
    }
}

impl Read for Hidden {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.terminal.read(buffer) {
                // The program was stopped and goes on. The shell has changed the terminal.
                Err(error) if error.kind() == ErrorKind::Interrupted => self.hide()?,
                result => return result,
            }
        }
    }
}

fn set(file: c_int, modes: &termios, when: c_int) -> io::Result<()> {
    // SAFETY: the pointer comes from a reference, and the call only reads it.
    match unsafe { libc::tcsetattr(file, when, modes) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Everything in here is allowed in a signal handler.
extern "C" fn restore_and_end(signal: c_int) {
    // SAFETY: the pointer is null or points to something that is never freed. The calls get
    // valid values. In the background the terminal belongs to another program by now, and
    // changing it would stop this one instead of ending it.
    unsafe {
        if let Some(modes) = HIDDEN.load(Ordering::Acquire).as_ref()
            && libc::tcgetpgrp(modes.file) == libc::getpgrp()
        {
            if modes.is_editor {
                libc::write(modes.file, PASTE_OFF.as_ptr().cast(), PASTE_OFF.len());
            }
            libc::tcsetattr(modes.file, libc::TCSANOW, &modes.normal);
        }
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

extern "C" fn do_nothing(_: c_int) {}
