//! What became of a change that was asked for. The tool `request_change` and `querent request`
//! share this.

use querent_protocol::methods::{ChangeOutcome, ChangeResult};

/// In Querent's words, with nothing from the database.
pub fn words(result: &ChangeResult) -> Vec<String> {
    let said = result.said.as_ref();
    let said = said.map(|said| format!("The user says: \"{said}\""));
    let words = [Some(result.message.clone()), said, changed(result)];
    let advice = match (&result.said, result.outcome) {
        (Some(_), ChangeOutcome::Refused) => Some("Do what they say. You may ask for that."),
        (_, outcome) => advice(outcome),
    };
    let advice = advice.map(ToOwned::to_owned);
    words.into_iter().flatten().chain(advice).collect()
}

/// How many rows each statement has changed.
pub fn changed(result: &ChangeResult) -> Option<String> {
    let rows = |affected: &Option<u64>| match affected {
        Some(1) => "1 row".to_owned(),
        Some(rows) => format!("{rows} rows"),
        None => "no number".to_owned(),
    };
    match &result.affected[..] {
        [one @ Some(_)] => Some(format!("Changed: {}.", rows(one))),
        all if all.iter().any(Option::is_some) => {
            let each = all.iter().enumerate();
            let each = each.map(|(at, one)| format!("{}: {}", at + 1, rows(one)));
            let each = each.collect::<Vec<_>>().join(", ");
            Some(format!("Changed by each statement: {each}."))
        }
        _ => None,
    }
}

/// What the agent should do now, for the outcomes that tempt it to do something else.
fn advice(outcome: ChangeOutcome) -> Option<&'static str> {
    match outcome {
        ChangeOutcome::Done | ChangeOutcome::Failed => None,
        ChangeOutcome::Refused => Some(
            "That is the decision. Don't look for another way to do it. The same can't be asked \
             for again within 10 minutes, unless the user allows it with `o` in `querent approve`.",
        ),
        ChangeOutcome::Expired | ChangeOutcome::Unproven | ChangeOutcome::Ended => {
            Some("Talk to the user before you ask again.")
        }
        ChangeOutcome::Partly | ChangeOutcome::Unknown => Some(
            "Read what is in the database now, and tell the user about it, before you ask for \
             anything else.",
        ),
    }
}

/// Whether the change isn't what the agent has to believe now.
pub fn is_error(outcome: ChangeOutcome) -> bool {
    matches!(
        outcome,
        ChangeOutcome::Failed | ChangeOutcome::Partly | ChangeOutcome::Unknown
    )
}

/// What to say when the engine ends before its answer.
pub const NO_ANSWER: &str = "Querent's engine has ended before it could answer. If the user hadn't \
     agreed yet, nothing was run. Otherwise nobody knows whether the change is saved. Read what is \
     in the database now before you ask again.";

/// What to say when the engine that runs doesn't know this yet.
pub const OLD_ENGINE: &str = "The engine that is running is older than this program and can't do this yet. Ask \
     the user to run `querent stop` in a terminal, then try again.";

pub const TAKEN_BACK: &str = "The request is taken back. If the user had agreed already, nobody knows \
     whether the change is saved.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_of_the_user_reaches_the_agent() {
        let result = |said: Option<&str>| ChangeResult {
            outcome: ChangeOutcome::Refused,
            message: "Refused.".to_owned(),
            affected: Vec::new(),
            error: None,
            failed: None,
            said: said.map(ToOwned::to_owned),
            notices: Vec::new(),
        };
        let words = words(&result(Some("wrong table"))).join(" ");
        assert!(
            words.contains("The user says: \"wrong table\" Do what"),
            "{words}"
        );
        let words = super::words(&result(None)).join(" ");
        assert!(words.contains("Don't look for another way"), "{words}");
    }

    #[test]
    fn the_answer_counts_the_rows_of_each_statement() {
        let words = |affected: Vec<Option<u64>>| {
            let result = ChangeResult {
                outcome: ChangeOutcome::Done,
                message: "Saved.".to_owned(),
                affected,
                error: None,
                failed: None,
                said: None,
                notices: Vec::new(),
            };
            super::words(&result).join(" ")
        };
        assert_eq!(words(vec![Some(1)]), "Saved. Changed: 1 row.");
        assert_eq!(words(vec![None]), "Saved.");
        assert_eq!(
            words(vec![Some(0), None]),
            "Saved. Changed by each statement: 1: 0 rows, 2: no number."
        );
    }
}
