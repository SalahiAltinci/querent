//! `querent request`: asks the user for a change, as an AI agent does with its tool. Also for
//! people on a server who use the engine of their own computer, where everybody counts as an agent.

use std::io::{self, Read};

use querent_core::Error;
use querent_mcp::change;
use querent_protocol::{
    ClientError, REQUESTS,
    methods::{ChangeOutcome, RequestChange, RequestChangeParams},
};

use crate::{
    Failure,
    client::{self, block_on},
    interrupt::Caught,
    run::{describe, error_text},
    terminal::{note, out, printable},
};

#[derive(clap::Args)]
pub struct Args {
    /// Name of the connection
    connection: String,
    /// One or more statements with a semicolon between them and no comments, or `-` to read them
    /// from stdin
    #[arg(allow_hyphen_values = true)]
    statements: String,
    /// What it is for, in one or two sentences to the user who decides
    #[arg(long, value_name = "TEXT")]
    reason: String,
}

pub fn run(args: Args) -> Result<(), Failure> {
    let sql = if args.statements == "-" {
        let mut sql = String::new();
        io::stdin().read_to_string(&mut sql)?;
        sql
    } else {
        args.statements
    };
    block_on(async {
        let client = client::connect_as_anybody().await?;
        if client.requests() < REQUESTS {
            return Err(client::OLD_ENGINE.into());
        }
        let params = RequestChangeParams {
            connection: args.connection,
            sql: sql.clone(),
            reason: args.reason,
        };
        note!("Waiting for the user, who decides in `querent approve`. Ctrl-C takes it back.");
        // The first Ctrl-C takes the request back, so that the answer tells what became of it.
        let caught = Caught::new().ok();
        let mut answer = client.request::<RequestChange>(params)?;
        let result = match caught {
            Some(mut caught) => tokio::select! {
                result = &mut answer => result,
                () = caught.next() => {
                    answer.cancel();
                    answer.await
                }
            },
            None => answer.await,
        };
        let result = match result {
            Err(ClientError::Closed) => return Err(change::NO_ANSWER.into()),
            result => result.map_err(|error| describe(error, &sql))?,
        };
        let words = printable(&change::words(&result).join(" "));
        if result.outcome == ChangeOutcome::Done {
            out!("{words}")?;
            return Ok(());
        }
        // Its place is one in the statement that failed, which isn't known here.
        let error = result.error.map(|error| {
            let error = Error {
                position: None,
                ..error
            };
            error_text(&error, "")
        });
        Err(match error {
            Some(error) => format!("{words}\n{error}"),
            None => words,
        }
        .into())
    })?
}
