//! A terminal for tests, with the program in it and the test as the person.
#![allow(dead_code, reason = "not every test uses all of it")]

pub mod home;
pub mod screen;
pub mod script;

use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

/// The program that takes its caller for a person, also when an agent runs the tests. Builds it,
/// because `cargo test --test` doesn't, and an old one would test old code.
pub fn person() -> &'static str {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    let program = PROGRAM.get_or_init(|| {
        let folder = Path::new(env!("CARGO_BIN_EXE_querent")).parent().unwrap();
        let mut build = Command::new(env!("CARGO"));
        build
            .args(["build", "--quiet", "--locked", "--example", "person"])
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if folder.ends_with("release") {
            build.arg("--release");
        }
        assert!(build.status().unwrap().success());
        folder.join("examples/person")
    });
    program.to_str().unwrap()
}

pub const CTRL_C: &[u8] = b"\x03";

/// For one thing to happen, on a computer that is busy with other tests.
pub const PATIENCE: Duration = Duration::from_secs(90);

/// The text with each line break, and the indent of the row after it, as one blank, and for each
/// of its bytes where that byte ends in the original.
fn joined(text: &str) -> (String, Vec<usize>) {
    let mut joined = String::new();
    let mut ends = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        if let Some(after) = rest.strip_prefix("\r\n") {
            let indent = after.len() - after.trim_start_matches(' ').len();
            at += 2 + indent;
            joined.push(' ');
            ends.push(at);
        } else if let Some(c) = rest.chars().next() {
            at += c.len_utf8();
            joined.push(c);
            ends.extend(std::iter::repeat_n(at, c.len_utf8()));
        }
    }
    (joined, ends)
}

/// A program with a terminal of its own, seen from the side of the person.
pub struct Terminal {
    keyboard_and_screen: File,
    program: Child,
    seen: String,
    /// How much of it has been answered.
    answered: usize,
    /// The beginning of a character whose end hasn't arrived yet.
    piece: Vec<u8>,
    /// For how long nothing may come.
    silence: Duration,
}

impl Terminal {
    pub fn start(command: Command) -> Self {
        Self::sized(command, 0)
    }

    /// A terminal that tells its width. With 0 it tells none, and nothing is wrapped.
    pub fn sized(mut command: Command, columns: u16) -> Self {
        let (mut ours, mut theirs) = (-1, -1);
        let nothing = std::ptr::null_mut();
        // SAFETY: all zeros is a valid `winsize`.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        size.ws_col = columns;
        size.ws_row = if columns == 0 { 0 } else { 50 };
        // One at a time until the program runs: `openpty` of macOS can fail when two threads call
        // it, and a program that another test starts meanwhile would keep this terminal open.
        static STARTING: Mutex<()> = Mutex::new(());
        let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the two numbers are valid for writing, the size for reading, and the other
        // arguments may be null.
        let opened = unsafe {
            libc::openpty(
                &mut ours,
                &mut theirs,
                nothing,
                nothing.cast(),
                &raw mut size,
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: `openpty` has just created both, and nobody else owns them.
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        // The program must not get these, or it would keep its own terminal open. Its standard
        // streams are copies of the second one.
        for end in [&ours, &theirs] {
            // SAFETY: only sets a flag of a descriptor that is open.
            unsafe {
                libc::fcntl(
                    std::os::fd::AsRawFd::as_raw_fd(end),
                    libc::F_SETFD,
                    libc::FD_CLOEXEC,
                )
            };
        }
        command
            .stdin(theirs.try_clone().unwrap())
            .stdout(theirs.try_clone().unwrap())
            .stderr(theirs);
        // SAFETY: all calls are safe between fork and exec, and stdin is the terminal by then.
        unsafe {
            command.pre_exec(|| {
                // A script or a service can have started the tests with these ignored, and
                // programs inherit that.
                for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP, libc::SIGTERM] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let program = command.spawn().unwrap();
        Self {
            keyboard_and_screen: ours.into(),
            program,
            seen: String::new(),
            piece: Vec::new(),
            answered: 0,
            silence: Duration::from_secs(30),
        }
    }

    pub fn send_signal(&self, signal: i32) {
        // SAFETY: the test has started this program itself.
        assert_eq!(unsafe { libc::kill(self.program.id() as i32, signal) }, 0);
    }

    /// Whether the terminal behaves as usual: it shows what is typed, reads whole lines and
    /// sends the signals of its keys.
    pub fn is_normal(&self) -> bool {
        let mut modes = std::mem::MaybeUninit::<libc::termios>::uninit();
        let file = std::os::fd::AsRawFd::as_raw_fd(&self.keyboard_and_screen);
        // SAFETY: the pointer is valid for writing, and is read only when the call has worked.
        let modes = unsafe {
            assert_eq!(libc::tcgetattr(file, modes.as_mut_ptr()), 0);
            modes.assume_init()
        };
        let normal = libc::ECHO | libc::ICANON | libc::ISIG | libc::IEXTEN;
        modes.c_lflag & normal == normal
    }

    pub fn wait(&mut self) -> ExitStatus {
        self.program.wait().unwrap()
    }

    pub fn press(&mut self, keys: &[u8]) {
        // It may have ended already.
        let _ = self.keyboard_and_screen.write_all(keys);
    }

    /// Presses a key until a new text appears, for a program that ignores keys that come too early.
    pub fn press_until(&mut self, key: &[u8], text: &str) {
        for _ in 0..60 {
            self.press(key);
            let wait = Instant::now();
            while wait.elapsed() < Duration::from_secs(1) {
                if self.seen[self.answered..].contains(text) {
                    return self.expect(text);
                }
                if self.has_more(100) {
                    assert!(self.read(), "no `{text}` in `{}`", self.seen);
                }
            }
        }
        panic!("no `{text}` in `{}`", self.seen);
    }

    /// False at the end of the program.
    fn read(&mut self) -> bool {
        let seconds = self.silence.as_secs();
        let has_more = self.has_more(self.silence.as_millis() as i32);
        let seen = &self.seen;
        assert!(has_more, "nothing new for {seconds} seconds after `{seen}`");
        let mut buffer = [0; 4096];
        // Linux reports an error at the end, macOS nothing.
        let length = self.keyboard_and_screen.read(&mut buffer).unwrap_or(0);
        self.piece.extend(&buffer[..length]);
        // Of a character that comes in two pieces, the first one waits for the other.
        let complete = match std::str::from_utf8(&self.piece) {
            Err(error) if error.error_len().is_none() && length > 0 => error.valid_up_to(),
            _ => self.piece.len(),
        };
        let bytes: Vec<u8> = self.piece.drain(..complete).collect();
        self.seen += &String::from_utf8_lossy(&bytes);
        length > 0
    }

    /// Reads no further than that, so a program that prints a lot has to wait.
    pub fn wait_for(&mut self, text: &str) {
        let start = Instant::now();
        while !self.seen.contains(text) {
            assert!(self.read(), "no `{text}` in `{}`", self.seen);
            // Of a program that shows its progress there is always something new.
            let waited = start.elapsed();
            assert!(waited < PATIENCE, "no `{text}` in `{}`", self.seen);
        }
    }

    /// For Oracle, which can take a minute to read its catalog when others keep it busy.
    pub fn wait_longer(&mut self) {
        self.silence = Duration::from_secs(300);
    }

    /// Reads what is there already. Without that, the program can wait for somebody who reads it.
    pub fn catch_up(&mut self) {
        while self.has_more(0) && self.read() {}
    }

    fn has_more(&self, milliseconds: i32) -> bool {
        let mut ready = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&self.keyboard_and_screen),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the pointer is valid for the one entry it stands for.
        unsafe { libc::poll(&mut ready, 1, milliseconds) != 0 }
    }

    /// Waits for a new question and answers it.
    pub fn answer(&mut self, question: &str, answer: &str) {
        self.expect(question);
        self.press(format!("{answer}\n").as_bytes());
    }

    /// Waits for a new question, which a key is then pressed at. In a narrow terminal the words
    /// of a question are on several lines, so the line breaks count as blanks.
    pub fn expect(&mut self, question: &str) {
        let question = &joined(question).0;
        loop {
            let (rest, ends) = joined(&self.seen[self.answered..]);
            if let Some(at) = rest.find(question.as_str()) {
                self.answered += ends[at + question.len() - 1];
                return;
            }
            assert!(self.read(), "no `{question}` in `{}`", self.seen);
        }
    }

    /// Makes the window wider or narrower, as a person does.
    pub fn resize(&mut self, columns: u16) {
        // SAFETY: all zeros is a valid `winsize`, and the call only reads it.
        let done = unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            size.ws_col = columns;
            size.ws_row = 50;
            let file = std::os::fd::AsRawFd::as_raw_fd(&self.keyboard_and_screen);
            libc::ioctl(file, libc::TIOCSWINSZ as _, &size)
        };
        assert_eq!(done, 0);
    }

    /// Everything that has been on the terminal so far.
    pub fn seen(&self) -> &str {
        &self.seen
    }

    pub fn end(mut self) -> (ExitStatus, String) {
        while self.read() {}
        (self.program.wait().unwrap(), self.seen)
    }
}
