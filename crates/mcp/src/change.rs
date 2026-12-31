//! What became of a change that was asked for. The tool `request_change` and `querent request`
//! share this.

use querent_protocol::methods::{ChangeOutcome, ChangeResult};

/// In Querent's words, with nothing from the database.
pub fn words(result: &ChangeResult) -> Vec<String> {
    let words = [Some(result.message.clone()), changed(result)];
    let advice = advice(result.outcome).map(ToOwned::to_owned);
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
            "That is the decision. Don't ask for the same again and don't look for another way to \
             do it, unless the user tells you to.",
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

pub const TAKEN_BACK: &str = "The request is taken back. If the user had agreed already, nobody knows \
     whether the change is saved.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_counts_the_rows_of_each_statement() {
        let words = |affected: Vec<Option<u64>>| {
            let result = ChangeResult {
                outcome: ChangeOutcome::Done,
                message: "Saved.".to_owned(),
                affected,
                error: None,
                failed: None,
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
