//! Starts `ssh` so that it asks nobody, trusts no unknown server, and ends with the engine. What
//! it needs beyond that comes from the user's own configuration.

use std::{
    ffi::OsString,
    fmt::Write as _,
    fs::{self, DirBuilder, File, OpenOptions},
    hash::{BuildHasher, RandomState},
    io::{self, ErrorKind as IoErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStringExt,
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use querent_core::{Error, ErrorKind, SshTunnel, resolved};
use querent_protocol::check_socket_path;
use tokio::{
    process::{Child, Command},
    time::timeout,
};

use super::END_TIMEOUT;
use crate::process;

/// Where `ssh` is, and where it finds the programs that the user's configuration names. The
/// engine doesn't take the `PATH` of whoever has started it, which can be an agent.
const FOLDERS: [&str; 9] = [
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/home/linuxbrew/.linuxbrew/bin",
    "/run/current-system/sw/bin",
    "/snap/bin",
];

/// In the folder of a tunnel. Short, because the path of a socket has a low limit, and `ssh` adds
/// 17 characters to this one while it creates it. It is given as a relative path for that reason.
pub const CONTROL: &str = "c";
const CONFIG: &str = "config";
const LOG: &str = "log";
/// What `ssh -G` complains about.
const CHECK: &str = "check";
/// For `ssh` when it only looks at its configuration. That can run commands of the user.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// Answers when `ssh` asks whether somebody may use the control socket. Every program of the user
/// can connect there until the engine deletes it. They get no shell or command on the server, only
/// what the engine itself does: sockets in the folder that lead to a port.
const ASKPASS: &str = "ask";
const ASKPASS_SCRIPT: &str = "\
#!/bin/sh
case $1 in
\"Open local forward ${0%/*}/f\"*) echo yes ;;
*) exit 1 ;;
esac
";
/// Names the process for the next engine, should this one and its watcher be killed.
const PROCESS: &str = "pid";

/// A server decides what is in the log, and could fill the disk.
const LARGEST_FILE: libc::rlim_t = 10 * 1024 * 1024;
/// The end of the log is enough to explain an error.
const MOST_LOG: u64 = 4096;

/// Come before the user's configuration, so they win over it, also for the machines that the
/// user's `ProxyJump` names. After 20 seconds without an answer, the connection counts as broken.
const RULES: &str = "\
VerifyHostKeyDNS no
NoHostAuthenticationForLocalhost no
UpdateHostKeys no
ForwardAgent no
ForwardX11 no
Tunnel no
PermitLocalCommand no
RemoteCommand none
RequestTTY no
ControlMaster no
ControlPersist no
LogLevel INFO
ServerAliveInterval 5
ServerAliveCountMax 3
";

/// The same, but older versions of `ssh` don't know them and would refuse to start.
const NEWER_RULES: [&str; 2] = [
    "ForkAfterAuthentication no",
    "NoHostAuthenticationForProxyCommand no",
];

/// Come after the user's configuration, for what it leaves open.
const DEFAULTS: &str = "\
Host *
ConnectTimeout 10
";

/// Whose configuration, keys and list of known servers `ssh` uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Files {
    /// `~/.ssh` and the system's.
    OfUser,
    /// Only `config`, `known_hosts` and `key` in this folder. For tests, which must never read the
    /// user's.
    Only(PathBuf),
    /// Without folders of its own, a test can't have tunnels.
    None,
}

/// Whether `ssh` may ask something, because a person sits in front of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asking {
    Yes,
    No,
}

impl Files {
    fn configuration(&self, asking: Asking, rules: &[&str]) -> Result<String, Error> {
        // Both also hold for the `ssh` that connects to a jump host.
        let mut text = String::from(match asking {
            Asking::Yes => "StrictHostKeyChecking ask\nBatchMode no\n",
            Asking::No => "StrictHostKeyChecking yes\nBatchMode yes\n",
        });
        text += RULES;
        for rule in rules {
            // Writing to a `String` can't fail.
            let _ = writeln!(text, "{rule}");
        }
        match self {
            Self::OfUser => {
                text += "Include ~/.ssh/config\nInclude /etc/ssh/ssh_config\n";
                text += DEFAULTS;
            }
            Self::Only(folder) => {
                let folder = plain(folder)?;
                let _ = writeln!(text, "Include {folder}/config");
                text += DEFAULTS;
                // Without these, `ssh` would look into `~/.ssh`.
                let _ = write!(
                    text,
                    "UserKnownHostsFile {folder}/known_hosts\n\
                     GlobalKnownHostsFile /dev/null\n\
                     IdentityFile {folder}/key\n\
                     IdentitiesOnly yes\n\
                     IdentityAgent none\n"
                );
            }
            Self::None => {
                return Err(Error::new(
                    ErrorKind::Internal,
                    "this engine is for tests and has no files for SSH",
                ));
            }
        }
        Ok(text)
    }

    /// Whether a socket of an ssh-agent that a client names can be used. Somebody else could have
    /// created one at the path of an agent that is gone.
    pub fn may_use_agent(&self, socket: &Path) -> bool {
        let is_allowed = match self {
            Self::OfUser => true,
            // Without links on both sides: one in there can lead to the agent of the user.
            Self::Only(folder) => resolved(socket).starts_with(resolved(folder)),
            Self::None => false,
        };
        // SAFETY: `geteuid` has no preconditions.
        let own = unsafe { libc::geteuid() };
        is_allowed
            && fs::metadata(socket)
                .is_ok_and(|found| found.file_type().is_socket() && found.uid() == own)
            // An agent that has crashed leaves its socket behind.
            && std::os::unix::net::UnixStream::connect(socket).is_ok()
    }
}

/// Spaces, quotes, percent signs and dollar signs mean something in the configuration of `ssh`.
fn plain(path: &Path) -> Result<&str, Error> {
    let is_plain = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@');
    path.to_str()
        .filter(|path| path.chars().all(is_plain))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Tunnel,
                format!("`{}` has characters that ssh doesn't take", path.display()),
            )
        })
}

/// The folder of one tunnel, with its configuration, its log and its sockets. Nobody else can
/// enter it. It disappears with this value.
pub struct Folder(PathBuf);

impl Folder {
    pub fn create(parent: &Path) -> io::Result<Self> {
        // Not a counter: an `ssh` that an earlier engine has lost could delete the socket of a new
        // one when it ends.
        loop {
            let random = RandomState::new().hash_one(0) & 0xffff;
            let folder = parent.join(format!("{random:04x}"));
            match DirBuilder::new().mode(0o700).create(&folder) {
                Ok(()) => return Ok(Self(folder)),
                Err(error) if error.kind() == IoErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn control(&self) -> PathBuf {
        self.0.join(CONTROL)
    }

    pub fn log_size(&self) -> u64 {
        fs::metadata(self.0.join(LOG)).map_or(0, |found| found.len())
    }

    /// What `ssh` has said since the log had this size, or the end of it.
    pub fn log_since(&self, size: u64) -> String {
        let read = || {
            let mut file = File::open(self.0.join(LOG))?;
            let end = file.metadata()?.len();
            file.seek(SeekFrom::Start(size.max(end.saturating_sub(MOST_LOG))))?;
            let mut text = Vec::new();
            file.take(MOST_LOG).read_to_end(&mut text)?;
            Ok::<_, io::Error>(String::from_utf8_lossy(&text).into_owned())
        };
        read().unwrap_or_default()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

fn find_ssh() -> Result<PathBuf, Error> {
    FOLDERS
        .iter()
        .map(|folder| Path::new(folder).join("ssh"))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Tunnel,
                "the program `ssh` is missing on the computer where the engine runs",
            )
            .hint("Install the client of OpenSSH, for example with `apt install openssh-client`.")
        })
}

/// Makes `ssh` start [`ASKPASS`] for the control socket, and never a window. It asks for passwords
/// at the terminal nevertheless, if there is one. `DISPLAY` only has to be there: without it, `ssh`
/// takes the answer for no.
pub fn askpass(folder: &Path) -> [(&'static str, String); 3] {
    [
        ("SSH_ASKPASS", folder.join(ASKPASS).display().to_string()),
        ("SSH_ASKPASS_REQUIRE", String::new()),
        ("DISPLAY", "none:0".to_owned()),
    ]
}

/// All that `ssh` gets to know from the engine.
fn environment(agent: Option<&Path>, folder: &Path) -> Vec<(&'static str, OsString)> {
    let mut variables = vec![("PATH", FOLDERS.join(":").into())];
    variables.extend(askpass(folder).map(|(name, value)| (name, value.into())));
    variables.extend(home().map(|home| ("HOME", home)));
    variables.extend(agent.map(|agent| ("SSH_AUTH_SOCK", agent.as_os_str().to_owned())));
    variables
}

/// From the list of users, as `ssh` itself does it, and not from whoever has started the engine.
fn home() -> Option<OsString> {
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut user = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: all pointers are valid, and the buffer has the length that is given.
    let result = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            user.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    if result != 0 || found.is_null() {
        return None;
    }
    // SAFETY: the call has worked, so `found` points to the filled `user`, whose texts end with a
    // zero byte inside of the buffer, which is still there.
    let home = unsafe { std::ffi::CStr::from_ptr((*found).pw_dir) };
    Some(OsString::from_vec(home.to_bytes().to_vec()))
}

/// A folder with the configuration for one tunnel, and how to call `ssh` with it.
pub struct Call {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
    pub folder: Folder,
}

pub async fn prepare(
    parent: &Path,
    files: &Files,
    ssh: &SshTunnel,
    asking: Asking,
) -> Result<Call, Error> {
    prepare_for(find_ssh()?, parent, files, ssh, asking).await
}

async fn prepare_for(
    program: PathBuf,
    parent: &Path,
    files: &Files,
    ssh: &SshTunnel,
    asking: Asking,
) -> Result<Call, Error> {
    ssh.check()
        .map_err(|error| Error::new(ErrorKind::Profile, error))?;
    let mut rules = Vec::new();
    for rule in NEWER_RULES {
        if knows(&program, rule).await {
            rules.push(rule);
        }
    }
    let configuration = files.configuration(asking, &rules)?;
    // `ssh` hands the path to a shell when it goes through a jump host.
    plain(parent)?;
    let folder = Folder::create(parent).map_err(|error| no_folder(parent, &error))?;
    // The sockets of the forwarded ports.
    check_socket_path(&folder.path().join("f00"))
        .map_err(|error| Error::new(ErrorKind::Tunnel, error))?;
    if *files == Files::OfUser {
        let arguments = ["-G".into(), "--".into(), OsString::from(&ssh.host)];
        check_configuration(&program, &arguments, &folder, CHECK_TIMEOUT).await?;
    }
    let config = folder.path().join(CONFIG);
    write_private(&config, &configuration).map_err(|error| no_folder(&config, &error))?;
    let log = folder.path().join(LOG);
    write_private(&log, "").map_err(|error| no_folder(&log, &error))?;

    let askpass = folder.path().join(ASKPASS);
    write_private(&askpass, ASKPASS_SCRIPT)
        .and_then(|()| fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700)))
        .map_err(|error| no_folder(&askpass, &error))?;

    let mut arguments: Vec<OsString> = vec!["-F".into(), config.into()];
    let mut add = |texts: &[&str]| arguments.extend(texts.iter().map(OsString::from));
    // Not in the configuration, because the user's jump hosts must not get these.
    // The second `-M` makes it ask before anybody uses the control socket.
    add(&["-o", "ClearAllForwardings=yes", "-M", "-M", "-S", CONTROL]);
    add(&["-N", "-T"]);
    if asking == Asking::Yes {
        // It goes to the background once it is connected, and must not write to the terminal then.
        add(&["-f", "-E", LOG]);
    }
    if let Some(port) = ssh.port {
        add(&["-p", &port.to_string()]);
    }
    if let Some(user) = &ssh.user {
        add(&["-l", user]);
    }
    add(&["--", &ssh.host]);
    Ok(Call {
        program,
        arguments,
        folder,
    })
}

fn no_folder(path: &Path, error: &io::Error) -> Error {
    Error::new(
        ErrorKind::Tunnel,
        format!("cannot create `{}`: {error}", path.display()),
    )
}

/// `ssh` refuses a configuration that others can write to, because it can name programs to run. It
/// doesn't look when another file includes that one, as here, so this asks it without ours.
async fn check_configuration(
    program: &Path,
    arguments: &[OsString],
    folder: &Folder,
    limit: Duration,
) -> Result<(), Error> {
    let failed = |error: &io::Error| no_start(program, error);
    let mut running = launch(program, arguments, folder, None, CHECK)
        .await
        .map_err(|error| failed(&error))?;
    let is_done = timeout(limit, running.wait()).await.is_ok();
    running.end().await;
    if !is_done {
        return Err(Error::new(
            ErrorKind::Tunnel,
            format!(
                "ssh wasn't done with your configuration after {} seconds",
                limit.as_secs()
            ),
        )
        .hint("A command in a line `Match exec` of `~/.ssh/config` can be the reason."));
    }
    let printed = fs::read(folder.path().join(CHECK)).map_err(|error| failed(&error))?;
    match permission_problem(&String::from_utf8_lossy(&printed)) {
        Some(problem) => Err(Error::new(
            ErrorKind::Tunnel,
            "ssh doesn't use your configuration, because others can change it",
        )
        .detail(problem)
        .hint("`chmod go-w` on this file closes it.")),
        // Anything else that is wrong comes up again when it connects.
        None => Ok(()),
    }
}

pub fn no_start(program: &Path, error: &io::Error) -> Error {
    let message = format!("cannot start `{}`: {error}", program.display());
    Error::new(ErrorKind::Tunnel, message)
}

fn permission_problem(printed: &str) -> Option<&str> {
    printed
        .lines()
        .find(|line| line.starts_with("Bad owner or permissions"))
}

/// Whether this version of `ssh` has an option. Reads no file and connects to nothing.
async fn knows(program: &Path, rule: &str) -> bool {
    let option = rule.replacen(' ', "=", 1);
    let status = Command::new(program)
        .args(["-F", "none", "-G", "-o", &option, "localhost"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    let status = timeout(CHECK_TIMEOUT, status).await;
    status.is_ok_and(|status| status.is_ok_and(|status| status.success()))
}

/// Ends `ssh` when the engine is gone, however that happened. It is a shell that waits until the
/// engine closes a pipe, which the system does even when the engine is killed.
pub struct Watcher(Child);

impl Watcher {
    pub fn start(process: i32, folder: &Folder) -> io::Result<Self> {
        // `read` also returns when there is nothing to read any more. The minus sign means the
        // whole group: also what `ssh` has started, such as the connection to a jump host.
        const SCRIPT: &str = "read _; kill -TERM \"-$1\" 2>/dev/null || kill -TERM \"$1\"; \
                              rm -rf \"$2\"";
        let process = process.to_string();
        write_private(&folder.path().join(PROCESS), &process)?;
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", SCRIPT, "querent-watcher", &process])
            .arg(folder.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        leave_terminal(&mut command, None);
        command.spawn().map(Self)
    }

    /// Before `ssh` is waited for, because its number can then belong to another program.
    pub async fn dismiss(mut self) {
        let _ = self.0.kill().await;
    }
}

fn leave_terminal(command: &mut Command, largest_file: Option<libc::rlim_t>) {
    // SAFETY: only system calls that are allowed between fork and exec, with a valid pointer.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if let Some(size) = largest_file {
                let limit = libc::rlimit {
                    rlim_cur: size,
                    rlim_max: size,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// A program that the engine has started, with everything that it has started itself. All of it
/// ends with this value.
pub struct Running {
    /// Goes first, so that it can't hit another program that gets the number of this one.
    watcher: Option<Watcher>,
    /// None for an `ssh` that somebody has started in a terminal.
    child: Option<Child>,
}

impl Running {
    /// For an `ssh` that is no child of the engine.
    pub fn watched(watcher: Watcher) -> Self {
        Self {
            watcher: Some(watcher),
            child: None,
        }
    }

    pub fn has_ended(&mut self) -> bool {
        let child = self.child.as_mut();
        child.is_none_or(|child| !matches!(child.try_wait(), Ok(None)))
    }

    /// As when both the engine and the watcher are killed.
    #[cfg(test)]
    pub async fn lose_watcher(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.dismiss().await;
        }
    }

    async fn wait(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.wait().await;
        }
    }

    /// It has a number only as long as nobody has waited for it, so no other program has it.
    fn process(&self) -> Option<i32> {
        let id = self.child.as_ref()?.id()?;
        i32::try_from(id).ok()
    }

    pub async fn end(mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.dismiss().await;
        }
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let Some(process) = self.process() else {
                return;
            };
            end_group(process, signal);
            if timeout(END_TIMEOUT, self.wait()).await.is_ok() {
                return;
            }
        }
    }
}

/// When nobody waits for the connection any more.
impl Drop for Running {
    fn drop(&mut self) {
        if let Some(process) = self.process() {
            end_group(process, libc::SIGKILL);
        }
    }
}

/// Also ends what `ssh` has started, such as the connection to a jump host.
pub fn end_group(process: i32, signal: i32) {
    // SAFETY: takes no pointers.
    unsafe { libc::kill(-process, signal) };
}

impl Call {
    /// Starts it without anybody to ask.
    pub async fn start(&self, agent: Option<&Path>) -> io::Result<Running> {
        launch(&self.program, &self.arguments, &self.folder, agent, LOG).await
    }
}

/// Starts `ssh` in the folder, where it writes what it says to the file `output`.
async fn launch(
    program: &Path,
    arguments: &[OsString],
    folder: &Folder,
    agent: Option<&Path>,
    output: &str,
) -> io::Result<Running> {
    // It waits for a line, so that the watcher is there before `ssh` is. Without that line,
    // because the engine has ended, it never starts.
    const SCRIPT: &str = "read _ && exec \"$@\" </dev/null";
    let output = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(folder.path().join(output))?;
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", SCRIPT, "querent-ssh"])
        .arg(program)
        .args(arguments)
        .current_dir(folder.path())
        .env_clear()
        .envs(environment(agent, folder.path()))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(output)
        .kill_on_drop(true);
    // Without a terminal, not even the `ssh` for a jump host can ask there.
    leave_terminal(&mut command, Some(LARGEST_FILE));
    let mut child = command.spawn()?;
    let start = child.stdin.take();
    let mut running = Running {
        watcher: None,
        child: Some(child),
    };
    let process = running
        .process()
        .ok_or_else(|| io::Error::other("ssh ended at once"))?;
    running.watcher = Some(Watcher::start(process, folder)?);
    if let Some(mut start) = start {
        tokio::io::AsyncWriteExt::write_all(&mut start, b"\n").await?;
    }
    Ok(running)
}

/// Removes what an engine has left behind that was killed together with its watchers. Only for the
/// engine that holds the lock of the state folder.
pub fn clean_up(parent: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(parent)?.flatten() {
        let folder = Folder(entry.path());
        let process = fs::read_to_string(folder.path().join(PROCESS)).ok();
        let process = process.and_then(|text| text.trim().parse::<i32>().ok());
        let process = process.or_else(|| process_behind(&folder.control()));
        let config = folder.path().join(CONFIG);
        // The number can belong to something else by now.
        let is_ours = |process: i32| {
            process::read(process, &[]).is_some_and(|process| {
                let mut arguments = process.arguments.iter();
                arguments.any(|argument| Path::new(argument) == config)
            })
        };
        if let Some(process) = process.filter(|process| *process > 1 && is_ours(*process)) {
            end_group(process, libc::SIGTERM);
        }
    }
    Ok(())
}

/// For a sign-in at a terminal that the engine has not lived to see the end of.
fn process_behind(control: &Path) -> Option<i32> {
    if !control.exists() {
        return None;
    }
    let mut asked = std::process::Command::new(find_ssh().ok()?)
        .args(["-F", "none", "-O", "check", "-S"])
        .arg(control)
        .arg("localhost")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + END_TIMEOUT;
    while asked.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            let _ = asked.kill();
            let _ = asked.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Master running (pid=123)
    let mut printed = String::new();
    asked.stderr?.read_to_string(&mut printed).ok()?;
    let (_, rest) = printed.split_once("pid=")?;
    rest.split(')').next()?.parse().ok()
}

/// Ends the `ssh` of a sign-in at a terminal when the engine has gone away in the meantime.
pub fn end_login(folder: &Path) {
    let folder = Folder(folder.to_owned());
    if let Some(process) = process_behind(&folder.control()) {
        end_group(process, libc::SIGTERM);
    }
}

/// What went wrong, from what `ssh` has printed. Its words go into the details, because some of
/// them come from the server.
pub fn explain(ssh: &SshTunnel, printed: &str) -> Error {
    let has = |text: &str| printed.contains(text);
    let server = &ssh.host;
    let is_changed = has("REMOTE HOST IDENTIFICATION HAS CHANGED") || has("REVOKED HOST KEY");
    let (message, hint) = if is_changed {
        (
            format!(
                "the SSH server `{server}`, or one on the way to it, has another key than before"
            ),
            format!(
                "Somebody could be in between, or the server was set up anew. Nothing was sent. Ask \
                 whoever runs it. If the new key is right, `ssh-keygen -R {}` forgets the old one.",
                changed_name(printed).unwrap_or("<name of the server>")
            ),
        )
    } else if has("Host key verification failed") || has("host key is known for") {
        (
            format!(
                "the SSH server `{server}`, or one on the way to it, isn't known yet, so nobody \
                 can tell whether it is the right one"
            ),
            "`querent connection login <name>` in a terminal shows its key and asks you."
                .to_owned(),
        )
    } else if has("Permission denied") || has("Too many authentication failures") {
        (
            format!("the SSH server `{server}`, or one on the way to it, didn't let you in"),
            format!(
                "{} If your key has a passphrase, open it with `ssh-add`. If the server wants a \
                 password or a code, or you don't use an ssh-agent, run `querent connection login \
                 <name>` in a terminal, where ssh can ask you.",
                match &ssh.user {
                    Some(user) => format!("Is `{user}` the right user there?"),
                    None => "The connection names no user for the SSH server. Without one in \
                             `~/.ssh/config` either, ssh takes the name that you have on this \
                             computer."
                        .to_owned(),
                }
            ),
        )
    } else {
        (
            format!("no connection to the SSH server `{server}`"),
            String::new(),
        )
    };
    let filled = |text: String| Some(text).filter(|text| !text.is_empty());
    Error {
        detail: filled(said(printed)),
        hint: filled(hint),
        ..Error::new(ErrorKind::Tunnel, message)
    }
}

/// How `ssh` calls the server in its list, such as `[jump]:2222`, ready for a shell.
fn changed_name(printed: &str) -> Option<&str> {
    let (_, rest) = printed.split_once("ost key for ")?;
    let (name, _) = rest.split_once(" has changed")?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-:[]".contains(c);
    name.chars().all(is_plain).then_some(name)
}

/// Whether this computer seems to have no network, as in the seconds after it wakes up.
pub fn is_offline(printed: &str) -> bool {
    [
        "Could not resolve hostname",
        "Network is unreachable",
        "Network is down",
        "No route to host",
        "assign requested address",
    ]
    .iter()
    .any(|text| printed.contains(text))
}

/// Whether the server has refused the user. Some block an address after a few such attempts.
pub fn is_refusal(printed: &str) -> bool {
    printed.contains("Permission denied") || printed.contains("Too many authentication failures")
}

/// Without the lines that only draw a frame.
fn said(printed: &str) -> String {
    let lines: Vec<&str> = printed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('@'))
        .collect();
    lines.join("\n")
}

/// Why the machine at the end of the tunnel has not reached the database, from the lines that
/// `ssh` has printed in the meantime.
pub fn refused_forwarding(printed: &str) -> Option<&str> {
    printed
        .lines()
        .filter_map(|line| line.split_once("open failed: "))
        .map(|(_, reason)| reason.trim())
        // The answer when the engine asks whether the server is alive.
        .find(|reason| *reason != "connect failed: open failed")
}

/// The last thing that `ssh` has said before it ended.
pub fn last_words(printed: &str) -> Option<&str> {
    let mut lines = printed.lines().rev().map(str::trim);
    lines.find(|line| !line.is_empty() && !line.contains("open failed: "))
}

/// The SSH server of `scripts/test-db.sh`, and a folder for [`Files::Only`] with a key for it.
#[cfg(test)]
pub async fn way_to_test_server() -> (tempfile::TempDir, SshTunnel) {
    // The path of a socket has to be short.
    let home = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(home.path().join("key"))
        .status();
    assert!(made.await.unwrap().success());
    let scan = Command::new("ssh-keyscan")
        .args(["-p", "22229", "127.0.0.1"])
        .output();
    fs::write(home.path().join("known_hosts"), scan.await.unwrap().stdout).unwrap();
    fs::write(home.path().join("config"), "").unwrap();
    let ssh = SshTunnel {
        host: "127.0.0.1".to_owned(),
        port: Some(22229),
        user: Some("querent".to_owned()),
    };
    (home, ssh)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn server(host: &str) -> SshTunnel {
        SshTunnel {
            host: host.to_owned(),
            port: None,
            user: None,
        }
    }

    /// What `ssh -G` says it would do, without connecting to anything. `config` is what a user
    /// could have in their configuration.
    async fn settings(config: &str, asking: Asking) -> HashMap<String, String> {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("config"), config).unwrap();
        let files = Files::Only(home.path().to_owned());
        let call = prepare(home.path(), &files, &server("jump"), asking)
            .await
            .unwrap();
        let output = Command::new(&call.program)
            .arg("-G")
            .args(&call.arguments)
            .current_dir(call.folder.path())
            .env_clear()
            .envs(environment(None, call.folder.path()))
            .output()
            .await
            .unwrap();
        let printed = String::from_utf8(output.stdout).unwrap();
        let complaints = String::from_utf8(output.stderr).unwrap();
        assert!(
            output.status.success() && complaints.is_empty(),
            "{complaints}"
        );
        let user = super::home().unwrap().into_string().unwrap();
        assert!(
            !printed.contains(&user) && !printed.contains("~/"),
            "{printed}"
        );
        printed
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// The tests must never read the files of whoever runs them, or talk to their ssh-agent.
    #[tokio::test]
    async fn in_tests_ssh_uses_nothing_of_the_user() {
        let settings = settings("", Asking::No).await;
        assert_eq!(settings["identityagent"], "none");
        assert_eq!(settings["identitiesonly"], "yes");
        assert_eq!(settings["globalknownhostsfile"], "/dev/null");
        assert!(settings["identityfile"].ends_with("/key"));
        assert!(settings["userknownhostsfile"].ends_with("/known_hosts"));
    }

    #[tokio::test]
    async fn the_configuration_of_the_user_can_name_servers_but_not_lower_the_guard() {
        let config = "Host jump\nHostName 192.0.2.7\nPort 2222\nUser me\nProxyJump outer\n\
            LocalForward 1234 localhost:1\nRemoteForward 1235 localhost:1\n\
            StrictHostKeyChecking no\nForwardAgent yes\nPermitLocalCommand yes\n\
            LocalCommand touch /tmp/x\nRemoteCommand id\nControlMaster auto\n\
            ControlPath /tmp/cm-%C\nServerAliveInterval 600\nControlPersist yes\nRequestTTY force\nLogLevel QUIET\n\
            NoHostAuthenticationForLocalhost yes\nBatchMode no\n";
        for (asking, strict, batch) in [(Asking::No, "true", "yes"), (Asking::Yes, "ask", "no")] {
            let settings = settings(config, asking).await;
            for (name, value) in [
                ("hostname", "192.0.2.7"),
                ("port", "2222"),
                ("user", "me"),
                ("proxyjump", "outer"),
                ("stricthostkeychecking", strict),
                ("batchmode", batch),
                ("clearallforwardings", "yes"),
                ("forwardagent", "no"),
                ("permitlocalcommand", "no"),
                ("controlpath", CONTROL),
                ("controlpersist", "no"),
                ("requesttty", "false"),
                ("serveraliveinterval", "5"),
                ("nohostauthenticationforlocalhost", "no"),
                ("loglevel", "INFO"),
            ] {
                assert_eq!(settings[name], value, "{name}");
            }
            assert!(!settings.contains_key("remotecommand"));
        }
    }

    /// `ssh` is signed in, but the engine and its watcher are gone before they knew the process.
    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn an_engine_ends_an_ssh_that_an_earlier_one_has_never_met() {
        let (home, ssh) = way_to_test_server().await;
        let files = Files::Only(home.path().to_owned());
        let parent = home.path().join("t");
        fs::create_dir(&parent).unwrap();
        let call = prepare(&parent, &files, &ssh, Asking::No).await.unwrap();
        let mut running = call.start(None).await.unwrap();
        while !call.folder.control().exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        running.lose_watcher().await;
        fs::remove_file(call.folder.path().join(PROCESS)).unwrap();
        clean_up(&parent).unwrap();
        timeout(Duration::from_secs(30), running.wait())
            .await
            .unwrap();
        assert!(!call.folder.path().exists());
    }

    /// `Match exec` runs commands of the user, and one can take for ever.
    #[tokio::test]
    async fn a_command_in_the_configuration_gets_a_limit_and_ends_with_its_programs() {
        let home = tempfile::tempdir().unwrap();
        let (config, pid) = (home.path().join("config"), home.path().join("sleeping"));
        let command = format!("echo $$ > {}; sleep 1000", pid.display());
        fs::write(&config, format!("Match exec \"{command}\"\nUser me\n")).unwrap();
        let program = find_ssh().unwrap();
        let arguments = ["-F".into(), config.into(), "-G".into(), "x".into()];
        let is_gone = async |process: i32| {
            // SAFETY: signal 0 only asks whether the process exists.
            while unsafe { libc::kill(process, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let has_started = async || {
            while fs::read_to_string(&pid).unwrap_or_default().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        for is_dropped in [false, true] {
            let folder = Folder::create(home.path()).unwrap();
            let limit = Duration::from_secs(if is_dropped { 100 } else { 4 });
            let checked = check_configuration(&program, &arguments, &folder, limit);
            if is_dropped {
                // The client goes away.
                tokio::select! {
                    _ = checked => panic!("it ended by itself"),
                    () = has_started() => {}
                }
            } else {
                let error = checked.await.unwrap_err();
                assert!(error.hint.unwrap().contains("Match exec"));
            }
            let process = fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
            fs::remove_file(&pid).unwrap();
            timeout(Duration::from_secs(30), is_gone(process))
                .await
                .unwrap();
        }
    }

    /// Until the engine deletes it, every program of the user can connect to the control socket.
    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn whoever_gets_to_the_control_socket_can_run_nothing_on_the_server() {
        let (home, ssh) = way_to_test_server().await;
        let files = Files::Only(home.path().to_owned());
        let call = prepare(home.path(), &files, &ssh, Asking::No)
            .await
            .unwrap();
        let running = call.start(None).await.unwrap();
        while !call.folder.control().exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let try_it = async |arguments: &[&str]| {
            // It has no key, so it gets nowhere on its own.
            let output = Command::new(&call.program)
                .args([
                    "-F",
                    "none",
                    "-o",
                    "IdentityAgent=none",
                    "-o",
                    "BatchMode=yes",
                ])
                .args(["-o", "IdentitiesOnly=yes", "-o", "IdentityFile=/nowhere"])
                .args(["-o", "UserKnownHostsFile=/dev/null", "-S"])
                .arg(call.folder.control())
                .args(arguments)
                .env_clear()
                .stdin(Stdio::null())
                .output();
            String::from_utf8_lossy(&output.await.unwrap().stderr).into_owned()
        };
        let own = call.folder.path().join("f0").display().to_string() + ":localhost:5432";
        let other = home.path().join("x").display().to_string() + ":localhost:5432";
        for (arguments, is_allowed) in [
            (&["localhost", "id"][..], false),
            (
                &["-O", "forward", "-R", "0:localhost:1", "localhost"],
                false,
            ),
            (&["-O", "forward", "-L", &other, "localhost"], false),
            (&["-O", "forward", "-L", &own, "localhost"], true),
        ] {
            let printed = try_it(arguments).await;
            assert_eq!(
                !printed.contains("refused"),
                is_allowed,
                "{arguments:?}: {printed}"
            );
        }
        running.end().await;
    }

    #[test]
    fn a_configuration_that_others_can_change_is_found() {
        let complaint = "Bad owner or permissions on /home/ada/.ssh/config";
        let printed = format!("debug\n{complaint}\r\n");
        assert_eq!(permission_problem(&printed), Some(complaint));
        assert_eq!(permission_problem("Bad configuration option: x"), None);
    }

    /// Only the configuration of the user is checked by `ssh`, and no test may read that. So this
    /// has a program in its place that complains as `ssh` does, when nobody gives it another one.
    #[tokio::test]
    async fn the_configuration_of_the_user_is_not_used_when_others_can_change_it() {
        let home = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let program = home.path().join("ssh");
        let script = "#!/bin/sh\n[ \"$1\" = -F ] || echo 'Bad owner or permissions on /x' >&2\n";
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let jump = server("jump");
        let call = prepare_for(program, home.path(), &Files::OfUser, &jump, Asking::No).await;
        let error = call.err().unwrap();
        assert!(error.message.contains("others can change it"), "{error}");
    }

    #[test]
    fn errors_of_ssh_are_told_apart() {
        let message = |printed: &str| explain(&server("jump"), printed).message;
        let changed = "@@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\n@@@@@\n\
                       Host key verification failed.\r\n";
        assert!(message(changed).contains("another key than before"));
        let detail = explain(&server("jump"), changed).detail.unwrap();
        assert_eq!(detail, "Host key verification failed.");
        assert!(message("Host key verification failed.").contains("isn't known yet"));
        assert!(message("me@jump: Permission denied (publickey).").contains("didn't let you in"));
        assert!(message("ssh: Could not resolve hostname jump").contains("no connection"));
        assert_eq!(explain(&server("jump"), "").detail, None);
        let hint = |printed: &str| explain(&server("jump"), printed).hint.unwrap();
        let named = format!("{changed}Host key for [jump]:2222 has changed and you have");
        assert!(hint(&named).contains("`ssh-keygen -R [jump]:2222`"));
        assert!(hint("Permission denied (publickey).").contains("names no user"));
    }

    #[test]
    fn a_socket_that_nobody_listens_at_is_no_agent() {
        let folder = tempfile::tempdir().unwrap();
        let files = Files::Only(folder.path().to_owned());
        let socket = folder.path().join("agent");
        assert!(!files.may_use_agent(&socket));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(files.may_use_agent(&socket));
        // The agent of whoever runs the tests is elsewhere.
        assert!(!Files::Only("/nowhere".into()).may_use_agent(&socket));
        assert!(!Files::None.may_use_agent(&socket));
        drop(listener);
        // A program that another test starts at this moment can still hold a copy of it.
        let deadline = Instant::now() + Duration::from_secs(10);
        while files.may_use_agent(&socket) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
