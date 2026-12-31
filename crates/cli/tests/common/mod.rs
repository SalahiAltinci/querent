//! A terminal for tests, with the program in it and the test as the person.
#![allow(dead_code, reason = "not every test uses all of it")]

use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::OnceLock,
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

/// A program with a terminal of its own, seen from the side of the person.
pub struct Terminal {
    keyboard_and_screen: File,
    program: Child,
    seen: String,
    /// How much of it has been answered.
    answered: usize,
}

impl Terminal {
    pub fn start(mut command: Command) -> Self {
        let (mut ours, mut theirs) = (-1, -1);
        let nothing = std::ptr::null_mut();
        // SAFETY: the two numbers are valid for writing, and the other arguments may be null.
        let opened = unsafe {
            libc::openpty(
                &mut ours,
                &mut theirs,
                nothing,
                nothing.cast(),
                nothing.cast(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: `openpty` has just created both, and nobody else owns them.
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        // The program must not get this end, or it would keep its own terminal open.
        // SAFETY: only sets a flag of a descriptor that is open.
        unsafe {
            libc::fcntl(
                std::os::fd::AsRawFd::as_raw_fd(&ours),
                libc::F_SETFD,
                libc::FD_CLOEXEC,
            )
        };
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
            answered: 0,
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

    /// False at the end of the program.
    fn read(&mut self) -> bool {
        let mut ready = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&self.keyboard_and_screen),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the pointer is valid for the one entry it stands for.
        let count = unsafe { libc::poll(&mut ready, 1, 30_000) };
        assert_ne!(count, 0, "nothing new for 30 seconds after `{}`", self.seen);
        let mut buffer = [0; 4096];
        // Linux reports an error at the end, macOS nothing.
        let length = self.keyboard_and_screen.read(&mut buffer).unwrap_or(0);
        self.seen += &String::from_utf8_lossy(&buffer[..length]);
        length > 0
    }

    /// Reads no further than that, so a program that prints a lot has to wait.
    pub fn wait_for(&mut self, text: &str) {
        while !self.seen.contains(text) {
            assert!(self.read(), "no `{text}` in `{}`", self.seen);
        }
    }

    /// Waits for a new question and answers it.
    pub fn answer(&mut self, question: &str, answer: &str) {
        let end = loop {
            if let Some(at) = self.seen[self.answered..].find(question) {
                break self.answered + at + question.len();
            }
            assert!(self.read(), "no `{question}` in `{}`", self.seen);
        };
        self.answered = end;
        self.press(format!("{answer}\n").as_bytes());
    }

    pub fn end(mut self) -> (ExitStatus, String) {
        while self.read() {}
        (self.program.wait().unwrap(), self.seen)
    }
}
