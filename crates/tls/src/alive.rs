//! Notices a connection whose other end is gone. Not about TLS, but all drivers for a server need
//! it, and they share this crate.

use std::{io, os::fd::AsFd, time::Duration};

use socket2::{SockRef, TcpKeepalive};

const SILENCE: Duration = Duration::from_secs(30);
const BETWEEN: Duration = Duration::from_secs(10);
const ATTEMPTS: u32 = 3;

/// Lets the system ask the other end after 30 seconds of silence, and give up after three
/// questions without an answer. It asks the computer there and not the database, so a statement
/// can take as long as it needs. Firewalls, which forget a connection that is silent for long, see
/// some traffic too.
pub fn keep_alive(connection: &impl AsFd) -> io::Result<()> {
    let settings = TcpKeepalive::new()
        .with_time(SILENCE)
        .with_interval(BETWEEN)
        .with_retries(ATTEMPTS);
    SockRef::from(connection).set_tcp_keepalive(&settings)
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn the_system_asks_a_silent_server_and_gives_up_after_a_minute() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        keep_alive(&stream).unwrap();
        let socket = SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_time().unwrap(), SILENCE);
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), BETWEEN);
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), ATTEMPTS);
    }
}
