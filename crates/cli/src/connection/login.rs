//! Runs `ssh` in the terminal of the user and shows what it says. `ssh` asks its questions itself,
//! so no password goes through Querent. Everything else it writes to a file, which it goes on using
//! in the background when the terminal is gone.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    process::{Command, ExitStatus},
    thread::sleep,
    time::Duration,
};

use crate::terminal::{self, SSH_MARGIN, note, note_wrapped, set_behind};

const POLL: Duration = Duration::from_millis(20);

pub fn run(command: &mut Command, log: &Path) -> io::Result<ExitStatus> {
    let mut log = File::open(log)?;
    let mut program = command.spawn()?;
    let mut unfinished = Vec::new();
    loop {
        let ended = program.try_wait()?;
        log.read_to_end(&mut unfinished)?;
        let end = match ended {
            Some(_) => unfinished.len(),
            None => unfinished
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |at| at + 1),
        };
        let new: Vec<u8> = unfinished.drain(..end).collect();
        if !new.is_empty() {
            show(&String::from_utf8_lossy(&new), ended.is_none());
        }
        if let Some(status) = ended {
            return Ok(status);
        }
        sleep(POLL);
    }
}

/// The server decides about some of this text.
fn show(text: &str, is_running: bool) {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let lines = set_behind(SSH_MARGIN, &lines.join("\n"));
    // `ssh` writes this right before the next question, which is then on the screen already.
    if is_running {
        sleep(POLL);
    }
    let is_asked = is_running && terminal::is_asking_for_secret();
    note_wrapped(&format!("{}{lines}", if is_asked { "\n" } else { "" }));
    if is_asked {
        note!("ssh waits for your answer to the question above.");
    }
}
