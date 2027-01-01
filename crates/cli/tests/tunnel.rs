//! Databases behind the SSH server of `scripts/test-db.sh`. Its `localhost:5432` is the test
//! database, and no port of that is open under this name anywhere else. The others it reaches by
//! the names of their services.
//!
//! `ssh` reads only the folder `config/ssh` of each test, see `Files` in the engine.
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread::{sleep, spawn},
    time::{Duration, Instant},
};

use common::{CTRL_C, Terminal};
use tempfile::TempDir;

const PORT: u16 = 22229;

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        // SAFETY: this only changes a number of the process, to the same value in every test.
        unsafe { libc::umask(0o022) };
        // The path of a control socket is short.
        let home = Self(tempfile::Builder::new().tempdir_in("/tmp").unwrap());
        fs::create_dir_all(home.path("config/ssh")).unwrap();
        for key in ["key", "config/ssh/key"] {
            let made = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
                .arg(home.path(key))
                .status();
            assert!(made.unwrap().success());
        }
        fs::write(home.path("config/ssh/known_hosts"), server_keys()).unwrap();
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(common::person());
        command
            .args(arguments)
            .env("QUERENT_STATE_DIR", self.path("state"))
            .env("QUERENT_CONFIG_DIR", self.path("config"))
            .env("QUERENT_SSH_KEY", self.path("key"))
            .env_remove("QUERENT_SOCKET")
            .env_remove("QUERENT_DEMO")
            .env_remove("SSH_AUTH_SOCK")
            .env_remove("SSH_ASKPASS")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().unwrap()
    }

    /// `ssh` holds the values for the SSH server.
    fn add(&self, name: &str, database: &str, ssh: &str) {
        self.add_kind("postgres", name, database, ssh);
    }

    fn add_kind(&self, kind: &str, name: &str, database: &str, ssh: &str) {
        let toml = format!(
            "kind = \"{kind}\"\nuser = \"querent\"\npassword = \"querent\"\n{database}\n[ssh]\n{ssh}"
        );
        let mut program = self
            .command(&["connection", "add", name, "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = program.stdin.take().unwrap();
        input.write_all(toml.as_bytes()).unwrap();
        drop(input);
        let output = program.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
    }

    fn select(&self, name: &str, sql: &str) -> String {
        good(&self.run(&["run", name, sql]))
    }

    /// The process ids of all `ssh` that this engine has started.
    fn tunnels(&self) -> Vec<i32> {
        let folders = fs::read_dir(self.path("state/ssh")).unwrap().flatten();
        folders
            .filter_map(|folder| fs::read_to_string(folder.path().join("pid")).ok())
            .map(|text| text.parse().unwrap())
            .collect()
    }

    fn engine(&self) -> i32 {
        let status = good(&self.run(&["status"]));
        let mut lines = status.lines();
        let line = lines.find_map(|line| line.strip_prefix("process"));
        line.unwrap().trim().parse().unwrap()
    }

    fn assert_nothing_is_left(&self, tunnels: &[i32]) {
        wait_until("ssh ends", || {
            !tunnels.iter().any(|process| is_alive(*process))
        });
        let folder = self.path("state/ssh");
        wait_until("the folder is empty", || {
            fs::read_dir(&folder).unwrap().next().is_none()
        });
    }
}

/// Waits until a server answers a question about itself in the way that is looked for. It is asked
/// directly, not through a tunnel. How long a program takes to get to its statement depends on how
/// busy the computer is.
fn wait_until_the_server_shows(toml: &str, question: &str, is_there: impl Fn(&str) -> bool) {
    let direct = Home::new();
    let mut program = direct
        .command(&["connection", "add", "direct", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = program.stdin.take().unwrap();
    input.write_all(toml.as_bytes()).unwrap();
    drop(input);
    assert!(program.wait().unwrap().success());
    wait_until("the statement runs", || {
        is_there(&direct.select("direct", question))
    });
}

/// Whether the one number of an answer is more than none.
fn counts_some(answer: &str) -> bool {
    answer.lines().nth(1) != Some("0")
}

/// Waits until PostgreSQL runs a statement with this text.
fn wait_until_it_runs(text: &str) {
    let toml = "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 54329\ndatabase = \"querent\"\n\
                user = \"querent\"\npassword = \"querent\"";
    let question = format!(
        "select count(*) from pg_stat_activity where state = 'active' and pid <> pg_backend_pid() \
         and query like '%{text}%'"
    );
    wait_until_the_server_shows(toml, &question, counts_some);
}

impl Drop for Home {
    fn drop(&mut self) {
        self.run(&["stop"]);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn good(output: &Output) -> String {
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

fn bad(output: &Output) -> String {
    assert!(!output.status.success(), "{}", text(&output.stdout));
    text(&output.stderr)
}

fn is_alive(process: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(process, 0) == 0 }
}

fn kill(process: i32) {
    // SAFETY: the callers pass a process that belongs to the test.
    assert_eq!(unsafe { libc::kill(process, libc::SIGKILL) }, 0);
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    // Only a failure takes this long.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "waited too long: {what}");
        sleep(Duration::from_millis(20));
    }
}

/// The keys of the test server, as lines for `known_hosts`. Trusting it without a look is fine
/// here, because there is nothing to protect.
fn server_keys() -> &'static str {
    static KEYS: OnceLock<String> = OnceLock::new();
    KEYS.get_or_init(|| {
        let scanned = Command::new("ssh-keyscan")
            .args(["-p", &PORT.to_string(), "127.0.0.1"])
            .output()
            .unwrap();
        let keys = text(&scanned.stdout);
        assert!(keys.contains("ssh-ed25519"), "run scripts/test-db.sh up");
        keys
    })
}

fn server(user: &str) -> String {
    format!("host = \"127.0.0.1\"\nport = {PORT}\nuser = \"{user}\"")
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn sessions_share_a_tunnel_and_certificates_are_checked_against_the_database() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    let certificate = home.select("shop", "select pg_read_file('/tls/ca.pem')");
    let certificate = certificate.lines().nth(1).unwrap().replace("\\n", "\n");
    fs::write(home.path("ca.pem"), certificate).unwrap();
    let verify = |host: &str| {
        let file = home.path("ca.pem");
        format!(
            "host = \"{host}\"\ntls = \"verify-full\"\nca-file = \"{}\"",
            file.display()
        )
    };
    home.add("safe", &verify("localhost"), &server("querent"));
    let ssl = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";
    assert_eq!(home.select("safe", ssl), "ssl\nt\n");
    // The same database under a name that isn't in its certificate.
    home.add("wrong", &verify("postgres"), &server("querent"));
    let error = bad(&home.run(&["connection", "test", "wrong"]));
    assert!(
        error.contains("postgres") && !error.contains("SSH"),
        "{error}"
    );

    let count = "300000";
    let many = format!("select i, repeat('x', 100) from generate_series(1, {count}) i");
    let running = |sql: &str| {
        let mut command = home.command(&["run", "shop", sql, "--max-rows", count]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    };
    let both = [running(&many), running(&many)];
    for program in both {
        let rows = good(&program.wait_with_output().unwrap());
        assert_eq!(rows.lines().count(), 300_001);
    }
    assert_eq!(home.tunnels().len(), 1);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn files_go_through_a_tunnel_in_both_directions() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    let table = format!("querent_tunnel_{}", std::process::id());
    let file = home.path("a.csv");
    fs::write(&file, "id,day\n1,2024-01-31\n2,\n").unwrap();
    let import = [
        "import",
        "shop",
        &table,
        file.to_str().unwrap(),
        "--create",
        "--yes",
    ];
    let imported = home.run(&import);
    let exported = home.run(&["export", "shop", &table]);
    home.run(&["run", "shop", &format!("drop table {table}")]);
    good(&imported);
    assert_eq!(good(&exported), "id,day\n1,2024-01-31\n2,\n");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn ctrl_c_cancels_a_statement_behind_a_tunnel() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    home.select("shop", "select 1");
    let mark = format!("cancel {}", std::process::id());
    let sql = format!("select pg_sleep(50) /* {mark} */");
    let mut terminal = Terminal::start(home.command(&["run", "shop", &sql]));
    wait_until_it_runs(&mark);
    let started = Instant::now();
    terminal.press(CTRL_C);
    let (_, seen) = terminal.end();
    assert!(seen.contains("the statement was cancelled"), "{seen}");
    assert!(started.elapsed() < Duration::from_secs(30));
}

/// `redis` is its name as the SSH server knows it. Nothing here writes.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn redis_behind_a_tunnel_runs_cancels_and_says_why_it_cannot_be_reached() {
    let home = Home::new();
    // A database of its own for this process, in which the server can be seen to wait.
    let number = 1 + std::process::id() % 15;
    let database = format!("host = \"redis\"\ndatabase = \"{number}\"");
    home.add_kind("redis", "cache", &database, &server("querent"));
    let output = home.run(&["run", "cache", "client info"]);
    assert!(good(&output).contains(&format!("db={number}")));
    // `prefer` found no TLS, and the server is another machine than the SSH server.
    let notices = text(&output.stderr);
    assert!(notices.contains("from the SSH server"), "{notices}");
    assert_eq!(home.tunnels().len(), 1);

    // It waits for a key that nobody makes, until a second connection wakes it.
    let waiting = format!("blpop querent_nobody_{} 0", std::process::id());
    let mut terminal = Terminal::start(home.command(&["run", "cache", &waiting]));
    let direct = "kind = \"redis\"\nhost = \"127.0.0.1\"\nport = 63799\nuser = \"querent\"\n\
                  password = \"querent\"";
    wait_until_the_server_shows(direct, "client list", |clients| {
        clients.lines().any(|client| {
            client.contains(&format!(" db={number} ")) && client.contains("cmd=blpop")
        })
    });
    let started = Instant::now();
    terminal.press(CTRL_C);
    let (_, seen) = terminal.end();
    assert!(seen.contains("the statement was cancelled"), "{seen}");
    assert!(started.elapsed() < Duration::from_secs(30));

    for (name, tls) in [
        ("plain", "disable"),
        ("probed", "prefer"),
        ("tls", "require"),
    ] {
        let closed = format!("host = \"redis\"\nport = 1\ntls = \"{tls}\"");
        home.add_kind("redis", name, &closed, &server("querent"));
        let error = bad(&home.run(&["connection", "test", name]));
        let expected = "works, but it can't reach the database";
        assert!(error.contains(expected), "{tls}: {error}");
    }
}

/// `mysql` is its name as the SSH server knows it.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn mysql_behind_a_tunnel_runs_and_cancels() {
    let home = Home::new();
    let database = "host = \"mysql\"\ndatabase = \"querent\"";
    home.add_kind("mysql", "shop", database, &server("querent"));
    // `prefer` uses TLS through a tunnel, which is also how the password gets there.
    let status = home.select("shop", "show status like 'Ssl_version'");
    assert!(status.contains("TLSv1"), "{status}");
    assert_eq!(home.tunnels().len(), 1);

    // A read that goes on for hours and ends with an error when it is stopped.
    let mark = format!("tunnel {}", std::process::id());
    let endless = format!(
        "select /* {mark} */ count(*) from information_schema.columns a, \
         information_schema.columns b, information_schema.columns c"
    );
    let mut terminal = Terminal::start(home.command(&["run", "shop", &endless]));
    let direct = "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = 33069\ndatabase = \"querent\"\n\
                  user = \"querent\"\npassword = \"querent\"";
    let question = format!(
        "select count(*) from information_schema.processlist where id <> connection_id() \
         and info like '%{mark}%'"
    );
    wait_until_the_server_shows(direct, &question, counts_some);
    let started = Instant::now();
    terminal.press(CTRL_C);
    let (_, seen) = terminal.end();
    assert!(seen.contains("the statement was cancelled"), "{seen}");
    assert!(started.elapsed() < Duration::from_secs(30));
}

/// `oracle` is its name as the SSH server knows it.
#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn oracle_behind_a_tunnel_runs_cancels_and_says_why_it_cannot_be_reached() {
    let home = Home::new();
    let database = "host = \"oracle\"\ndatabase = \"querent\"";
    home.add_kind("oracle", "shop", database, &server("querent"));
    let output = home.run(&["run", "shop", "select 'far away' a from dual"]);
    assert_eq!(good(&output), "A\nfar away\n");
    // `prefer` found no TLS, and the server is another machine than the SSH server.
    let notices = text(&output.stderr);
    assert!(notices.contains("from the SSH server"), "{notices}");
    assert_eq!(home.tunnels().len(), 1);

    let mark = format!("tunnel {}", std::process::id());
    let endless = format!("begin /* {mark} */ loop null; end loop; end;");
    let mut terminal = Terminal::start(home.command(&["run", "shop", &endless]));
    // Only an administrator can look at the sessions of others.
    let direct = "kind = \"oracle\"\nhost = \"127.0.0.1\"\nport = 15219\ndatabase = \"querent\"\n\
                  user = \"system\"\npassword = \"querent\"";
    let question = format!(
        "select count(*) from v$session s join v$sqlarea q on q.sql_id = s.sql_id \
         where s.status = 'ACTIVE' and s.sid <> sys_context('userenv', 'sid') \
         and q.sql_text like '%{mark}%'"
    );
    wait_until_the_server_shows(direct, &question, counts_some);
    let started = Instant::now();
    terminal.press(CTRL_C);
    let (_, seen) = terminal.end();
    assert!(seen.contains("the statement was cancelled"), "{seen}");
    assert!(started.elapsed() < Duration::from_secs(30));

    for (name, tls) in [("closed", "prefer"), ("closed-tls", "require")] {
        let closed = format!("host = \"oracle\"\nport = 1\ndatabase = \"x\"\ntls = \"{tls}\"");
        home.add_kind("oracle", name, &closed, &server("querent"));
        let error = bad(&home.run(&["connection", "test", name]));
        let expected = "works, but it can't reach the database";
        assert!(error.contains(expected), "{tls}: {error}");
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_broken_tunnel_is_reported_and_the_next_connection_makes_a_new_one() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    home.select("shop", "select 1");
    let old = home.tunnels();
    let mark = format!("broken tunnel {}", std::process::id());
    let sql = format!("select pg_sleep(50) /* {mark} */");
    let mut waiting = home.command(&["run", "shop", &sql]);
    let waiting = waiting.stderr(Stdio::piped()).spawn().unwrap();
    wait_until_it_runs(&mark);
    kill(old[0]);
    let error = bad(&waiting.wait_with_output().unwrap());
    let expected = "the connection to the SSH server `127.0.0.1` has ended";
    assert!(error.contains(expected), "{error}");
    home.select("shop", "select 1");
    let new = home.tunnels();
    assert!(new.len() == 1 && new != old);
    good(&home.run(&["stop"]));
    home.assert_nothing_is_left(&new);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_password_that_was_wrong_once_is_no_reason_for_the_end_of_the_tunnel() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("typed"));
    let mut terminal = Terminal::start(home.command(&["connection", "login", "shop"]));
    terminal.answer("password: ", "wrong");
    terminal.wait_for("ssh: Permission denied, please try again.");
    terminal.answer("password: ", "querent");
    let (status, seen) = terminal.end();
    assert!(status.success(), "{seen}");
    let mark = format!("wrong once {}", std::process::id());
    let sql = format!("select pg_sleep(50) /* {mark} */");
    let mut waiting = home.command(&["run", "shop", &sql]);
    let waiting = waiting.stderr(Stdio::piped()).spawn().unwrap();
    wait_until_it_runs(&mark);
    kill(home.tunnels()[0]);
    let error = bad(&waiting.wait_with_output().unwrap());
    assert!(error.contains("has ended"), "{error}");
    assert!(!error.contains("Permission denied"), "{error}");
}

/// The network between here and the SSH server.
struct Network {
    port: u16,
    /// Connections with a lower number get nothing through any more, and nobody tells them.
    first_alive: Arc<AtomicUsize>,
    made: Arc<AtomicUsize>,
}

impl Network {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let network = Self {
            port: listener.local_addr().unwrap().port(),
            first_alive: Arc::default(),
            made: Arc::default(),
        };
        let (first_alive, made) = (network.first_alive.clone(), network.made.clone());
        spawn(move || {
            for near in listener.incoming() {
                let near = near.unwrap();
                let far = TcpStream::connect(("127.0.0.1", PORT)).unwrap();
                let number = made.fetch_add(1, Ordering::SeqCst);
                for (mut from, mut to) in [
                    (near.try_clone().unwrap(), far.try_clone().unwrap()),
                    (far, near),
                ] {
                    let first_alive = Arc::clone(&first_alive);
                    spawn(move || {
                        let mut buffer = [0; 16 * 1024];
                        while let Ok(length @ 1..) = from.read(&mut buffer) {
                            let is_alive = number >= first_alive.load(Ordering::SeqCst);
                            if is_alive && to.write_all(&buffer[..length]).is_err() {
                                break;
                            }
                        }
                        if number >= first_alive.load(Ordering::SeqCst) {
                            let _ = to.shutdown(std::net::Shutdown::Both);
                        }
                    });
                }
            }
        });
        network
    }

    /// As when the computer has slept, or is in another network.
    fn forget_connections(&self) {
        let made = self.made.load(Ordering::SeqCst);
        self.first_alive.store(made, Ordering::SeqCst);
    }
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_tunnel_that_died_without_a_word_is_replaced_quickly() {
    let home = Home::new();
    let network = Network::new();
    let here = format!("]:{}", network.port);
    let keys = server_keys().replace(&format!("]:{PORT}"), &here);
    fs::write(home.path("config/ssh/known_hosts"), keys).unwrap();
    // A common setting, with which ssh would notice it after minutes.
    fs::write(home.path("config/ssh/config"), "ServerAliveInterval 60\n").unwrap();
    let ssh = server("querent").replace(&PORT.to_string(), &network.port.to_string());
    home.add("shop", "host = \"localhost\"", &ssh);
    home.select("shop", "select 1");
    let old = home.tunnels();
    network.forget_connections();
    let started = Instant::now();
    assert_eq!(home.select("shop", "select 1 as one"), "one\n1\n");
    assert!(started.elapsed() < Duration::from_secs(30));
    wait_until("the old one is gone", || !home.tunnels().contains(&old[0]));
    assert_eq!(home.tunnels().len(), 1);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn an_ssh_that_hangs_holds_up_nobody() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    home.add("other", "host = \"postgres\"", &server("querent"));
    home.select("shop", "select 1");
    let old = home.tunnels();
    // SAFETY: the process belongs to this test.
    assert_eq!(unsafe { libc::kill(old[0], libc::SIGSTOP) }, 0);
    let started = Instant::now();
    home.select("other", "select 1");
    assert!(started.elapsed() < Duration::from_secs(30));
    wait_until("the old one is gone", || !home.tunnels().contains(&old[0]));

    let new = home.tunnels();
    assert_eq!(new.len(), 1);
    // SAFETY: as above.
    assert_eq!(unsafe { libc::kill(new[0], libc::SIGSTOP) }, 0);
    good(&home.run(&["stop"]));
    home.assert_nothing_is_left(&new);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn first_sessions_at_the_same_moment_share_a_tunnel() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    good(&home.run(&["connection", "list"]));
    let programs: Vec<Child> = (0..5)
        .map(|_| {
            let mut command = home.command(&["run", "shop", "select pg_sleep(0.5)"]);
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            command.spawn().unwrap()
        })
        .collect();
    for program in programs {
        good(&program.wait_with_output().unwrap());
    }
    assert_eq!(home.tunnels().len(), 1);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_killed_engine_leaves_no_ssh_behind() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    home.select("shop", "select 1");
    let tunnels = home.tunnels();
    assert_eq!(tunnels.len(), 1);
    kill(home.engine());
    home.assert_nothing_is_left(&tunnels);
    // The next engine works as usual.
    home.select("shop", "select 1");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn each_part_of_the_way_has_its_own_error() {
    let home = Home::new();
    // Accepts connections and says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = silent.local_addr().unwrap().port();
    let near = "host = \"localhost\"";
    let closed = "host = \"localhost\"\nport = 1";
    let unknown = format!("host = \"localhost\"\nport = {PORT}\nuser = \"querent\"");
    let nobody = "host = \"127.0.0.1\"\nport = 1".to_owned();
    let silent = format!("host = \"127.0.0.1\"\nport = {silent}");
    for (name, database, ssh, expected) in [
        ("unknown", near, unknown, "isn't known yet"),
        ("user", near, server("somebody"), "didn't let you in"),
        (
            "password",
            near,
            server("typed"),
            "querent connection login",
        ),
        ("nobody", near, nobody, "no connection to the SSH server"),
        ("silent", near, silent, "no connection to the SSH server"),
        ("closed", closed, server("querent"), "Connection refused"),
        ("forbidden", near, server("closed"), "AllowTcpForwarding"),
    ] {
        home.add(name, database, &ssh);
        let error = bad(&home.run(&["connection", "test", name]));
        assert!(error.contains(expected), "{name}: {error}");
        let is_behind = error.contains("works, but it can't reach the database");
        assert_eq!(is_behind, matches!(name, "closed" | "forbidden"), "{error}");
    }

    home.add("shop", near, &server("querent"));
    let other = fs::read_to_string(home.path("key.pub")).unwrap();
    let changed = format!("[127.0.0.1]:{PORT} {other}");
    fs::write(home.path("config/ssh/known_hosts"), changed).unwrap();
    // Even if the user has told ssh to accept everything.
    fs::write(home.path("config/ssh/config"), "StrictHostKeyChecking no\n").unwrap();
    good(&home.run(&["stop"]));
    let error = bad(&home.run(&["connection", "test", "shop"]));
    assert!(error.contains("another key than before"), "{error}");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_new_server_that_wants_a_password_is_reached_with_a_login_at_a_terminal() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("typed"));
    fs::write(home.path("config/ssh/known_hosts"), "").unwrap();
    let error = bad(&home.run(&["connection", "test", "shop"]));
    assert!(error.contains("isn't known yet"), "{error}");
    let login = || Terminal::start(home.command(&["connection", "login", "shop"]));

    // An engine elsewhere must not say what runs here.
    let mut elsewhere = home.command(&["connection", "login", "shop"]);
    elsewhere.env("QUERENT_SOCKET", home.path("state/engine.sock"));
    let (status, seen) = Terminal::start(elsewhere).end();
    assert!(
        !status.success() && seen.contains("QUERENT_SOCKET"),
        "{seen}"
    );

    // Leaving in the middle leaves nothing behind.
    let mut terminal = login();
    terminal.wait_for("(yes/no");
    // A signal between the question of `ssh` and the moment it begins to read can be lost.
    sleep(Duration::from_millis(300));
    terminal.press(CTRL_C);
    terminal.end();
    home.assert_nothing_is_left(&[]);

    let mut terminal = login();
    terminal.answer("(yes/no", "yes");
    terminal.answer("password: ", "querent");
    let (status, seen) = terminal.end();
    assert!(
        status.success() && seen.contains("Connected to the SSH"),
        "{seen}"
    );
    assert!(seen.contains("SHA256:"), "{seen}");
    // The terminal is gone by now.
    home.select("shop", "select 1");
    let (_, seen) = login().end();
    assert!(seen.contains("is open already"), "{seen}");
    let tunnels = home.tunnels();
    assert_eq!(tunnels.len(), 1);
    kill(home.engine());
    home.assert_nothing_is_left(&tunnels);

    let mut terminal = login();
    terminal.answer("password: ", "wrong");
    // Otherwise only the same question would appear again.
    terminal.wait_for("ssh: Permission denied, please try again.");
    for _ in 0..2 {
        terminal.answer("password: ", "wrong");
    }
    let (status, seen) = terminal.end();
    assert!(
        !status.success() && seen.contains("Permission denied"),
        "{seen}"
    );
    home.assert_nothing_is_left(&[]);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn a_login_that_the_engine_does_not_live_to_see_leaves_no_ssh_behind() {
    let home = Home::new();
    home.add("typed", "host = \"localhost\"", &server("typed"));
    let mut terminal = Terminal::start(home.command(&["connection", "login", "typed"]));
    terminal.wait_for("password: ");
    kill(home.engine());
    terminal.press(b"querent\n");
    let (status, seen) = terminal.end();
    assert!(!status.success(), "{seen}");
    home.assert_nothing_is_left(&[]);
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn names_and_jump_hosts_come_from_the_configuration_of_ssh() {
    let home = Home::new();
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().unwrap();
    // The inner server is the same one, seen from itself.
    let config = format!(
        "Host outer\nHostName 127.0.0.1\nPort {PORT}\nUser querent\n\
         Host inner\nHostName 127.0.0.1\nPort 22\nUser querent\nHostKeyAlias inner\n\
         ProxyJump outer\nLocalForward {taken} localhost:1\nExitOnForwardFailure yes\n"
    );
    fs::write(home.path("config/ssh/config"), config).unwrap();
    home.add("shop", "host = \"localhost\"", "host = \"inner\"");
    let known = server_keys();
    let write = |keys: &str| fs::write(home.path("config/ssh/known_hosts"), keys).unwrap();
    let inner = known.replace(&format!("[127.0.0.1]:{PORT}"), "inner");

    // Neither of the two may be unknown.
    for keys in [known, &inner] {
        write(keys);
        let error = bad(&home.run(&["connection", "test", "shop"]));
        assert!(
            error.contains("one on the way to it, isn't known"),
            "{error}"
        );
    }
    write(&format!("{known}{inner}"));
    assert_eq!(home.select("shop", "select 1 as one"), "one\n1\n");
    let tunnels = home.tunnels();
    kill(home.engine());
    home.assert_nothing_is_left(&tunnels);
}

/// Newer versions of `ssh-agent` delete old sockets in `~/.ssh/agent` when they start. `-U` turns
/// that off, and the older ones, which don't know it, don't do it. Another home is there in case
/// that ever changes.
fn start_agent(home: &Home) -> Child {
    let socket = home.path("config/ssh/agent");
    for more in [&["-U"][..], &[]] {
        let mut agent = Command::new("ssh-agent")
            .args(more)
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .env("HOME", home.0.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while agent.try_wait().unwrap().is_none() {
            if socket.exists() {
                return agent;
            }
            sleep(Duration::from_millis(10));
        }
    }
    panic!("ssh-agent did not start");
}

#[test]
#[ignore = "needs scripts/test-db.sh up"]
fn an_agent_for_ssh_is_found_although_another_client_has_started_the_engine() {
    let home = Home::new();
    home.add("shop", "host = \"localhost\"", &server("querent"));
    let key = home.path("config/ssh/key");
    let socket = home.path("config/ssh/agent");
    let mut agent = start_agent(&home);
    let added = Command::new("ssh-add")
        .arg(&key)
        .env("SSH_AUTH_SOCK", &socket)
        .stderr(Stdio::null())
        .status();
    assert!(added.unwrap().success());
    // Only the agent has it now.
    fs::remove_file(&key).unwrap();
    let config = "IdentityAgent SSH_AUTH_SOCK\nIdentitiesOnly no\n";
    fs::write(home.path("config/ssh/config"), config).unwrap();

    let refused = || {
        let error = bad(&home.run(&["connection", "test", "shop"]));
        assert!(error.contains("ssh-add"), "{error}");
    };
    refused();
    // An AI agent can't choose who signs in for the user.
    let mut client = UnixStream::connect(home.path("state/engine.sock")).unwrap();
    let hello = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":\
         {{\"initializationOptions\":{{\"client\":\"agent\",\"protocol\":1,\"sshAuthSock\":\"{}\"}}}}}}",
        socket.display()
    );
    write!(client, "Content-Length: {}\r\n\r\n{hello}", hello.len()).unwrap();
    let mut answer = [0; 1024];
    let length = client.read(&mut answer).unwrap();
    assert!(text(&answer[..length]).contains("Content-Length"));
    refused();
    let mut with_agent = home.command(&["connection", "test", "shop"]);
    good(&with_agent.env("SSH_AUTH_SOCK", &socket).output().unwrap());
    kill(home.tunnels()[0]);
    home.select("shop", "select 1");
    agent.kill().unwrap();
    agent.wait().unwrap();
}
