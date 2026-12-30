//! Talks to the person at the terminal.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, IsTerminal, Read, Write},
    mem::MaybeUninit,
    os::fd::AsRawFd,
};

use querent_core::Secret;

/// Whether somebody is there to answer a question.
pub fn can_ask() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Asks without showing what is typed.
///
/// `rpassword` alone asks first and hides afterwards. What a password manager types in between
/// would be on the screen. So this hides first, and `rpassword` only reads.
pub fn ask_secret(question: &str) -> io::Result<Secret> {
    let mut hidden = Hidden::new()?;
    hidden.terminal.write_all(question.as_bytes())?;
    let config = rpassword::ConfigBuilder::new()
        .input_reader(&mut hidden)
        .output_discard()
        .build();
    let answer = rpassword::read_password_with_config(config).map(Secret::new);
    hidden.terminal.write_all(b"\n")?;
    let interrupted = hidden.interrupted;
    // Before anything can end the program, or the terminal would stay as it is now.
    drop(hidden);
    if interrupted {
        // SAFETY: no handler of this program does anything that isn't allowed in one.
        unsafe { libc::raise(libc::SIGINT) };
    }
    answer
}

/// The terminal while it doesn't show what is typed. It is back to normal when this is dropped.
struct Hidden {
    terminal: File,
    normal: libc::termios,
    /// Ctrl-C was pressed. It arrives as a character, not as a signal.
    interrupted: bool,
}

impl Hidden {
    fn new() -> io::Result<Self> {
        let terminal = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
        let mut normal = MaybeUninit::uninit();
        // SAFETY: the pointer is valid for writing one `termios`.
        if unsafe { libc::tcgetattr(terminal.as_raw_fd(), normal.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let hidden = Self {
            terminal,
            // SAFETY: `tcgetattr` has filled it, because it reported no error.
            normal: unsafe { normal.assume_init() },
            interrupted: false,
        };
        let mut settings = hidden.normal;
        settings.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG);
        settings.c_cc[libc::VMIN] = 1;
        settings.c_cc[libc::VTIME] = 0;
        hidden.set(&settings)?;
        Ok(hidden)
    }

    fn set(&self, settings: &libc::termios) -> io::Result<()> {
        // SAFETY: the pointer comes from a reference, and the call only reads it.
        match unsafe { libc::tcsetattr(self.terminal.as_raw_fd(), libc::TCSANOW, settings) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        // An error means that the terminal is gone.
        let _ = self.set(&self.normal);
    }
}

impl Read for Hidden {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = self.terminal.read(buffer)?;
        if buffer[..length].contains(&0x03) {
            self.interrupted = true;
            return Err(io::Error::other("interrupted"));
        }
        Ok(length)
    }
}

/// Asks a question. Ctrl-D is an error, because an empty answer often means "as it is".
pub fn ask(question: &str) -> io::Result<String> {
    eprint!("{question}");
    io::stderr().flush()?;
    let mut answer = String::new();
    if io::stdin().lock().read_line(&mut answer)? == 0 {
        eprintln!();
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the input has ended, nothing was changed",
        ));
    }
    Ok(answer.trim().to_owned())
}

/// Asks a question whose answer is no, unless the person says yes.
pub fn confirm(question: &str) -> io::Result<bool> {
    eprint!("{question} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Shows control characters instead of sending them. A text from a database could otherwise
/// move the cursor, change the title of the window or worse.
pub fn printable(text: &str) -> String {
    escape(text, char::is_control)
}

/// The same, but leaves line breaks alone.
pub fn printable_lines(text: &str) -> String {
    escape(text, |c| c.is_control() && c != '\n')
}

fn escape(text: &str, is_bad: impl Fn(char) -> bool) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        // The two marks that turn the direction of the text around can make it look like
        // something else.
        if is_bad(c) || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            result.extend(c.escape_default());
        } else {
            result.push(c);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_become_visible() {
        assert_eq!(printable("a\x1b[2Jb\nc\tü"), "a\\u{1b}[2Jb\\nc\\tü");
        assert_eq!(printable_lines("a\nb\r"), "a\nb\\r");
        assert_eq!(printable("a\u{202e}b"), "a\\u{202e}b");
    }
}
