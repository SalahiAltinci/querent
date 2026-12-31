//! `querent lsp`: copies bytes between an editor and the engine, which it starts if needed.

use std::{
    io::{self, Read, Write},
    net::Shutdown,
    thread,
};

use querent_protocol::{ClientKind, ConnectError, Connector};

use crate::{Failure, caller, client::block_on};

pub fn run() -> Result<(), Failure> {
    let socket = block_on(async {
        let connector = Connector::from_environment()?;
        // The editor introduces itself, but it doesn't know which files Querent would use here.
        // If the engine uses others, this says so.
        drop(connector.connect(caller::kind(ClientKind::Editor)).await?);
        let stream = connector.open().await?;
        stream.into_std().map_err(ConnectError::Spawn)
    })??;
    socket.set_nonblocking(false)?;
    let mut to_engine = socket.try_clone()?;
    // Blocking threads do this with the least delay. When the engine hangs up, the program
    // ends without waiting for the thread that still reads from the editor.
    thread::spawn(move || {
        // Errors mean that one of the two is gone, which the other direction notices too.
        let _ = copy(&mut io::stdin().lock(), &mut to_engine);
        // The engine then ends the sessions and closes its side.
        let _ = to_engine.shutdown(Shutdown::Write);
    });
    copy(&mut &socket, &mut io::stdout().lock())?;
    Ok(())
}

fn copy(from: &mut impl Read, to: &mut impl Write) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let length = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        to.write_all(&buffer[..length])?;
        to.flush()?;
    }
}
