//! The questions of `export` and `import`, with the same keys as those of `connection add`: Esc and
//! Ctrl-C leave, Up goes back.

use std::io;

use crate::{
    connection::console::Console,
    terminal::{self, printable_lines},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// With Esc or Ctrl-C.
    Left,
}

/// The terminal for some questions. What was typed before is thrown away: nobody can have meant it
/// as the answer.
pub fn console() -> io::Result<Console> {
    let console = Console::new()?;
    terminal::forget_typed();
    Ok(console)
}

/// Asks a question whose answer is `is_yes` when somebody only presses Enter.
pub fn confirm(question: &str, is_yes: bool) -> io::Result<Answer> {
    let mut console = console()?;
    loop {
        match console.confirm(&printable_lines(question), is_yes)? {
            // There is no question before this one.
            None => {}
            Some(None) => return Ok(Answer::Left),
            Some(Some(true)) => return Ok(Answer::Yes),
            Some(Some(false)) => return Ok(Answer::No),
        }
    }
}
