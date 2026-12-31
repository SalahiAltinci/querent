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

use crate::terminal::{self, SSH_MARGIN, note, set_behind};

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
    // Broken into rows here, each behind its margin, so that they can also be counted.
    let lines = set_behind(SSH_MARGIN, &lines.join("\n"));
    let lines = match terminal::width() {
        Some(width) => terminal::wrap(&lines, width),
        None => lines,
    };
    let lines: Vec<String> = lines.split('\n').map(ToOwned::to_owned).collect();
    // `ssh` writes this right before the next question, which is then on the screen already.
    if is_running {
        sleep(POLL);
    }
    if is_running && terminal::is_asking_for_secret() {
        terminal::write_as_is(&above_question(&lines, terminal::columns()));
    } else {
        note!("{}", lines.join("\n"));
    }
}

/// Puts lines above the one with the cursor, which has the question of `ssh`. The cursor stays
/// behind the question.
fn above_question(lines: &[String], columns: usize) -> String {
    let rows = |line: &str| line.chars().count().div_ceil(columns.max(1)).max(1);
    let lines: Vec<&str> = lines.iter().flat_map(|text| text.split('\n')).collect();
    let count: usize = lines.iter().map(|line| rows(line)).sum();
    // Makes room below first, because the question can stand in the last line of the screen. Then
    // it moves down by as many lines, and what is new takes their place. Restoring the cursor
    // brings back its column, but the line of before.
    format!(
        "\x1b7{}\x1b[{count}A\x1b[{count}L{}\x1b8\x1b[{count}B",
        "\r\n".repeat(count),
        lines.join("\r\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_ssh_says_moves_its_question_down_by_as_many_lines() {
        let long = "x".repeat(25);
        let lines = ["a".to_owned(), long.clone()];
        assert_eq!(
            above_question(&lines, 10),
            format!("\x1b7\r\n\r\n\r\n\r\n\x1b[4A\x1b[4La\r\n{long}\x1b8\x1b[4B")
        );
    }
}
