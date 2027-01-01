//! What the system tells about a running process: who started it, from which program, and with
//! which variables. Works for the processes of the same user, and tells name and parent of all
//! others too.

/// Names and values.
pub type Variables = Vec<(String, String)>;

/// Whatever can't be read is empty. That is normal: both systems keep the arguments and the
/// environment of some programs to themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Process {
    pub id: i32,
    /// 0 when nobody has started it, or when that somebody lives outside of the container.
    pub parent: i32,
    /// The name in the list of processes, cut to 15 characters. A program can choose it.
    pub name: String,
    /// The path of the program file.
    pub program: Option<String>,
    /// Beginning with the name under which it was called. A program can change them.
    pub arguments: Vec<String>,
    /// Only the variables that were asked for.
    pub variables: Variables,
    /// The first program in a terminal. Only known on Linux.
    pub leads_terminal: bool,
}

/// `None` when there is no such process, or not even its parent can be read.
pub fn read(id: i32, variables: &[&str]) -> Option<Process> {
    let mut process = system::read(id, variables)?;
    if let Some(program) = &mut process.program {
        // An update has replaced the file while the program was running.
        let length = program.trim_end_matches(" (deleted)").len();
        program.truncate(length);
    }
    Some(process)
}

/// The folder in which a process works at this moment.
pub fn folder(id: i32) -> Option<String> {
    system::folder(id).filter(|folder| folder.starts_with('/'))
}

/// Whether there is such a process, and it runs as somebody else. Only Linux tells, because on
/// macOS a sandbox gives the same answer about processes of the same user.
pub fn belongs_to_another_user(id: i32) -> bool {
    // SAFETY: signal 0 only asks whether a signal could be sent.
    let answer = unsafe { libc::kill(id, 0) };
    let error = std::io::Error::last_os_error().raw_os_error();
    cfg!(target_os = "linux") && answer == -1 && error == Some(libc::EPERM)
}

/// Keeps nothing else, because an environment can hold passwords.
fn pick<'a>(environment: impl Iterator<Item = &'a [u8]>, variables: &[&str]) -> Variables {
    environment
        .filter_map(|entry| {
            let at = entry.iter().position(|byte| *byte == b'=')?;
            let name = str::from_utf8(&entry[..at]).ok()?;
            let value = String::from_utf8_lossy(&entry[at + 1..]);
            variables
                .contains(&name)
                .then(|| (name.to_owned(), value.into_owned()))
        })
        .collect()
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(target_os = "macos")]
mod system {
    use std::{
        ffi::{c_int, c_void},
        mem, ptr,
    };

    use super::{Process, Variables, lossy, pick};

    pub fn read(id: i32, variables: &[&str]) -> Option<Process> {
        // The long form of this question is refused for processes of other users, such as the
        // `login` between a terminal and its shell.
        // SAFETY: the structure is plain data, for which all zeros is a valid value.
        let mut info: libc::proc_bsdshortinfo = unsafe { mem::zeroed() };
        let size = mem::size_of_val(&info) as c_int;
        // SAFETY: the buffer is `size` bytes long and writable.
        let written = unsafe {
            libc::proc_pidinfo(
                id,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&raw mut info).cast::<c_void>(),
                size,
            )
        };
        if written != size {
            return None;
        }
        let name: Vec<u8> = info
            .pbsi_comm
            .iter()
            .map(|c| c.to_ne_bytes()[0])
            .take_while(|byte| *byte != 0)
            .collect();
        let (arguments, variables) = arguments(id)
            .and_then(|buffer| parse(&buffer, variables))
            .unwrap_or_default();
        Some(Process {
            id,
            parent: info.pbsi_ppid as i32,
            name: lossy(&name),
            program: program(id),
            arguments,
            variables,
            leads_terminal: false,
        })
    }

    fn program(id: c_int) -> Option<String> {
        let mut path = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer has the length that is given.
        let length = unsafe { libc::proc_pidpath(id, path.as_mut_ptr().cast(), path.len() as u32) };
        let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
        Some(lossy(path.get(..length)?))
    }

    pub fn folder(id: c_int) -> Option<String> {
        // SAFETY: the structure is plain data, for which all zeros is a valid value.
        let mut info: libc::proc_vnodepathinfo = unsafe { mem::zeroed() };
        let size = mem::size_of_val(&info) as c_int;
        // SAFETY: the buffer is `size` bytes long and writable.
        let written = unsafe {
            libc::proc_pidinfo(
                id,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&raw mut info).cast::<c_void>(),
                size,
            )
        };
        let path = info.pvi_cdir.vip_path.as_flattened().iter();
        let path = path.map(|c| c.to_ne_bytes()[0]);
        let path: Vec<u8> = path.take_while(|byte| *byte != 0).collect();
        (written == size).then(|| lossy(&path))
    }

    fn arguments(id: c_int) -> Option<Vec<u8>> {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, id];
        let mut ask = |buffer: *mut c_void, size: &mut usize| {
            // SAFETY: `name` has three parts, and `buffer` is null or `size` bytes long.
            let result =
                unsafe { libc::sysctl(name.as_mut_ptr(), 3, buffer, size, ptr::null_mut(), 0) };
            (result == 0).then_some(())
        };
        let mut size = 0;
        ask(ptr::null_mut(), &mut size)?;
        let mut buffer = vec![0_u8; size];
        ask(buffer.as_mut_ptr().cast(), &mut size)?;
        buffer.truncate(size);
        Some(buffer)
    }

    /// The kernel writes the number of arguments, the path of the program, some zero bytes, then
    /// the arguments and the environment, each with a zero byte at the end. An empty text ends
    /// the environment, and more about the program follows.
    pub fn parse(buffer: &[u8], variables: &[&str]) -> Option<(Vec<String>, Variables)> {
        let (count, rest) = buffer.split_first_chunk()?;
        let count = usize::try_from(c_int::from_ne_bytes(*count)).ok()?;
        let rest = &rest[rest.iter().position(|byte| *byte == 0)?..];
        let rest = &rest[rest.iter().position(|byte| *byte != 0)?..];
        let mut texts = rest.split(|byte| *byte == 0);
        let arguments: Vec<String> = texts.by_ref().take(count).map(lossy).collect();
        let environment = texts.take_while(|text| !text.is_empty());
        (arguments.len() == count).then(|| (arguments, pick(environment, variables)))
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs;

    use super::{Process, lossy, pick};

    pub fn read(id: i32, variables: &[&str]) -> Option<Process> {
        let file = |name: &str| fs::read(format!("/proc/{id}/{name}"));
        let mut process = parse(&lossy(&file("stat").ok()?))?;
        // The rest can be missing, also for programs of the same user that don't let others look
        // into their memory. `querent` itself is one.
        let program = fs::read_link(format!("/proc/{id}/exe")).ok();
        process.program = program.map(|path| path.to_string_lossy().into_owned());
        let texts = |name: &str| file(name).unwrap_or_default();
        let arguments = texts("cmdline");
        if !arguments.is_empty() {
            let arguments = arguments.strip_suffix(b"\0").unwrap_or(&arguments);
            process.arguments = arguments.split(|byte| *byte == 0).map(lossy).collect();
        }
        process.variables = pick(texts("environ").split(|byte| *byte == 0), variables);
        Some(process)
    }

    pub fn folder(id: i32) -> Option<String> {
        let folder = fs::read_link(format!("/proc/{id}/cwd")).ok()?;
        Some(folder.to_string_lossy().into_owned())
    }

    /// `1697 (sh) S 1693 1693 1693 0 ...`: id, name, state, parent, group, session, terminal.
    /// The name can contain anything, also spaces and parentheses.
    pub fn parse(stat: &str) -> Option<Process> {
        let (id, rest) = stat.split_once(" (")?;
        let (name, rest) = rest.rsplit_once(") ")?;
        let id = id.parse().ok()?;
        let numbers: Vec<i32> = rest
            .split(' ')
            .skip(1)
            .take(4)
            .map_while(|number| number.parse().ok())
            .collect();
        let [parent, _, session, terminal] = numbers[..] else {
            return None;
        };
        Some(Process {
            id,
            parent,
            name: name.to_owned(),
            leads_terminal: session == id && terminal != 0,
            ..Process::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn a_program_shows_its_starter_its_command_line_and_the_variables_asked_for() {
        // Not a program of macOS itself, whose environment nobody can read.
        let own = std::env::current_exe().unwrap();
        let mut child = Command::new(&own)
            .args(["--ignored", "--exact", "process::tests::sleeps"])
            .env("QUERENT_TEST_A", "x=y")
            .env("QUERENT_TEST_B", "secret")
            .current_dir("/usr")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Until then it is still a copy of this program.
        let process = loop {
            let process = read(child.id() as i32, &["QUERENT_TEST_A", "NOT_SET"]).unwrap();
            if process.arguments.iter().any(|text| text == "--exact") {
                break process;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(folder(child.id() as i32).unwrap(), "/usr");
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(folder(child.id() as i32), None);
        assert_eq!(process.parent, std::process::id() as i32);
        assert_eq!(process.program, own.to_str().map(str::to_owned));
        assert_eq!(process.arguments[1], "--ignored");
        let expected = ("QUERENT_TEST_A".to_owned(), "x=y".to_owned());
        assert_eq!(process.variables, [expected]);
        assert_eq!(read(child.id() as i32, &[]), None);
    }

    #[test]
    #[ignore = "only a program for the test above"]
    fn sleeps() {
        if std::env::var_os("QUERENT_TEST_A").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    }

    #[test]
    fn a_process_of_another_user_still_shows_its_name_and_parent() {
        let first = read(1, &["HOME"]).unwrap();
        assert_eq!((first.id, first.parent), (1, 0));
        assert!(!first.name.is_empty());
        assert_eq!(first.variables, []);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn empty_arguments_and_cut_off_data_are_understood() {
        let mut data = 3_i32.to_ne_bytes().to_vec();
        data.extend(b"/bin/a\0\0\0\0a\0\0b c\0HOME=/x\0A=1\0\0executable_path=/bin/a\0A=2\0");
        let (arguments, variables) = system::parse(&data, &["A"]).unwrap();
        assert_eq!(arguments, ["a", "", "b c"]);
        assert_eq!(variables, [("A".to_owned(), "1".to_owned())]);
        assert_eq!(system::parse(&data[..12], &[]), None);
        assert_eq!(system::parse(&[], &[]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_with_parentheses_does_not_confuse_the_numbers() {
        let process = system::parse("12 (a) S 1 (b)) S 7 8 12 34816 9 0 0").unwrap();
        assert_eq!((process.id, process.parent), (12, 7));
        assert_eq!(process.name, "a) S 1 (b)");
        assert!(process.leads_terminal);
        assert!(!system::parse("12 (a) S 7 8 12 0 9").unwrap().leads_terminal);
        assert!(!system::parse("13 (a) S 7 8 12 1 9").unwrap().leads_terminal);
        assert_eq!(system::parse("12 (a) S"), None);
    }
}
