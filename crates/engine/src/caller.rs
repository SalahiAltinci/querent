//! Finds out whether an AI agent is behind a process, whatever that process says about itself.
//!
//! It looks at the program and at everything above it, up to the first process of the system.
//! This stops accidents and agents that behave. It can't stop a program that sets out to hide.
//! What is unclear counts as an agent.

use std::fmt;

use crate::process::{self, Process};

/// The names of the programs, without `.exe`, which some packages use on every system.
const AGENTS: [&str; 15] = [
    "aider",
    "amp",
    "auggie",
    "claude",
    "cline",
    "codex",
    "copilot",
    "crush",
    "cursor-agent",
    "droid",
    "gemini",
    "goose",
    "kilocode",
    "opencode",
    "qwen",
];

/// Parts of the path of a program or script, for agents whose file has a common name. Claude Code
/// calls its file `2.1.358` on Linux, and Cursor starts `cursor-agent/versions/.../node index.js`
/// under the name `agent`.
const PLACES: [(&str, &str); 12] = [
    ("/@ampcode/cli", "amp"),
    ("/@augmentcode/auggie/", "auggie"),
    ("/claude/versions/", "claude"),
    ("/@anthropic-ai/claude-code", "claude"),
    ("/@cline/cli", "cline"),
    ("/@openai/codex", "codex"),
    ("/@github/copilot", "copilot"),
    ("/cursor-agent/", "cursor-agent"),
    ("/@google/gemini-cli/", "gemini"),
    ("/@kilocode/cli", "kilocode"),
    ("/opencode-ai/", "opencode"),
    ("/@qwen-code/qwen-code/", "qwen"),
];

/// Variables that agents set for the commands they run. All of these are in the documentation, the
/// change log or the source of the agent, with two exceptions: the developers of Cursor confirm
/// `CURSOR_AGENT` in their forum, and `AMP_CURRENT_THREAD_ID` is in the program of Amp, whose
/// source isn't public. `COPILOT_AGENT` and `CLINE_ACTIVE` are in the terminals that the agent of
/// VS Code and the Cline extension open for themselves, not in those of the user.
const VARIABLES: [(&str, &str); 16] = [
    ("AMP_CURRENT_THREAD_ID", "amp"),
    (CLAUDECODE, "claude"),
    ("CLAUDE_CODE_CHILD_SESSION", "claude"),
    ("CLINE_ACTIVE", "cline"),
    ("CODEX_CI", "codex"),
    ("CODEX_SANDBOX", "codex"),
    ("CODEX_SANDBOX_NETWORK_DISABLED", "codex"),
    ("CODEX_THREAD_ID", "codex"),
    ("COPILOT_AGENT", "copilot"),
    ("COPILOT_AGENT_SESSION_ID", "copilot"),
    ("COPILOT_CLI", "copilot"),
    ("CURSOR_AGENT", "cursor-agent"),
    ("GEMINI_CLI", "gemini"),
    ("GOOSE_TERMINAL", "goose"),
    ("OPENCODE", "opencode"),
    ("QWEN_CODE", "qwen"),
];

/// The extensions of Claude Code for editors also set it in the terminals of the editor, where the
/// user types.
const CLAUDECODE: &str = "CLAUDECODE";
/// How such a terminal tells that it is one.
const EDITOR_TERMINALS: [(&str, &str); 2] = [
    ("TERM_PROGRAM", "vscode"),
    ("TERMINAL_EMULATOR", "JetBrains-JediTerm"),
];

/// This name is so general that somebody else may use it. It counts only with the name of a known
/// agent, such as `goose`.
const AGENT: &str = "AGENT";
/// Several agents have agreed on this one, with their name as the value, so it counts with any.
const AI_AGENT: &str = "AI_AGENT";
/// For an agent that isn't on the list.
const SOME_AGENT: &str = "an AI agent";

/// Programs that pass on what somebody else sends, usually from another machine.
const RELAYS: [&str; 10] = [
    "dropbear",
    "nc",
    "ncat",
    "netcat",
    "plink",
    "socat",
    "ssh",
    "sshd",
    "sshd-session",
    "tsh",
];

/// Programs that say nothing about who has started them.
const SHELLS: [&str; 24] = [
    "ash",
    "bash",
    "busybox",
    "caffeinate",
    "csh",
    "dash",
    "doas",
    "elvish",
    "env",
    "fish",
    "ksh",
    "mksh",
    "nohup",
    "nu",
    "pwsh",
    "querent",
    "setsid",
    "sh",
    "sudo",
    "tcsh",
    "timeout",
    "xargs",
    "xonsh",
    "zsh",
];

/// No real chain of processes is this long.
const LONGEST: usize = 200;

/// Why a client counts as an agent although it doesn't say that it is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sign {
    Program {
        agent: &'static str,
        name: String,
        process: i32,
    },
    Variable {
        agent: &'static str,
        variable: &'static str,
        name: String,
        process: i32,
    },
    Relay {
        name: String,
        process: i32,
    },
    /// Whoever started the shell is gone.
    Orphan,
    /// This process can't be read, not even its name.
    Unreadable(i32),
    /// The system doesn't say which process it is, or it takes too long.
    Unknown,
}

/// Says what was found and what a person can do who was taken for an agent.
impl fmt::Display for Sign {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const TERMINAL: &str = "If you are a person, open a new terminal and try it there.";
        match self {
            Self::Program {
                agent,
                name,
                process,
            } => write!(
                f,
                "it was started by {agent} (process {process}, `{}`). {TERMINAL}",
                visible(name)
            ),
            Self::Variable {
                agent,
                variable,
                name,
                process,
            } => write!(
                f,
                "{agent} sets the variable {variable}, which process {process} (`{}`) has. If you \
                 are a person, open a new terminal without this variable and try it there. A \
                 terminal, tmux or editor that was started by {agent} passes it on.",
                visible(name)
            ),
            Self::Relay { name, process } => write!(
                f,
                "it comes through `{}` (process {process}), and nobody can tell who is at the \
                 other end. If you are a person, run Querent on the machine where the engine runs, \
                 or let the other machine have an engine of its own: `querent connection share` \
                 gives its key access to a connection.",
                visible(name)
            ),
            Self::Orphan => write!(
                f,
                "the program that started it is gone, so nobody can tell who it was. {TERMINAL}"
            ),
            Self::Unreadable(process) => write!(
                f,
                "the system doesn't let Querent look at process {process}, which started it or a \
                 program above it. A sandbox can be the reason. If you are a person, run `querent \
                 stop` in a new terminal, which starts without one, and try again there."
            ),
            Self::Unknown => write!(f, "the system doesn't tell who started it. {TERMINAL}"),
        }
    }
}

/// Who asks for a change, for the user who decides about it. All of it comes from the system and not
/// from the client, which can't choose its words here. But a program can choose its name and its
/// folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asker {
    pub who: String,
    pub folder: Option<String>,
    /// All agents of a kind count as one when the user refuses: an agent can start as many
    /// programs as it likes, but doesn't easily become another one.
    pub kind: String,
}

impl Asker {
    pub fn of(sign: Option<&Sign>, process: Option<i32>) -> Self {
        let named = |kind: &str, agent: &str, name: &str, process: i32| Self {
            who: format!("{agent} (process {process}, `{}`)", visible(name)),
            folder: process::folder(process),
            kind: kind.to_owned(),
        };
        let other = |kind: &str, who: String, folder| Self {
            who,
            folder,
            kind: kind.to_owned(),
        };
        const UNNAMED: &str = "a program that calls itself an AI agent";
        match sign {
            Some(
                Sign::Program {
                    agent,
                    name,
                    process,
                }
                | Sign::Variable {
                    agent,
                    name,
                    process,
                    ..
                },
            ) => named(agent, agent, name, *process),
            Some(Sign::Relay { name, process }) => other(
                "relay",
                format!(
                    "somebody behind `{}` (process {process}), who can be on another computer",
                    visible(name)
                ),
                None,
            ),
            Some(Sign::Orphan) => other(
                "orphan",
                "a program that nobody knows, because whoever started it is gone".to_owned(),
                process.and_then(process::folder),
            ),
            Some(Sign::Unreadable(_) | Sign::Unknown) => other(
                "unknown",
                "a program that the system says nothing about".to_owned(),
                None,
            ),
            None => match process.and_then(|id| process::read(id, &[])) {
                Some(client) => {
                    let above = process::read(client.parent, &[]).map(|above| above.name);
                    named("unnamed", UNNAMED, &above.unwrap_or(client.name), client.id)
                }
                None => other("unnamed", UNNAMED.to_owned(), None),
            },
        }
    }
}

/// A program can choose its name, and this one goes to terminals and to agents.
fn visible(name: &str) -> String {
    let is_plain = |c: char| c.is_ascii_graphic() && c != '`' || c == ' ';
    name.chars()
        .take(40)
        .map(|c| if is_plain(c) { c } else { '?' })
        .collect()
}

/// Looks at a client. `None` means that it is a person, as far as anybody can tell.
pub fn sign_of(process: Option<i32>) -> Option<Sign> {
    let Some(process) = process else {
        return Some(Sign::Unknown);
    };
    match chain(process) {
        Ok(chain) => judge(&chain),
        Err(sign) => Some(sign),
    }
}

/// Looks at this program itself. On Linux others can't see the variables of a `querent` that is
/// about to handle a password.
pub fn own_sign() -> Option<Sign> {
    let mut chain = match chain(std::process::id() as i32) {
        Ok(chain) => chain,
        Err(sign) => return Some(sign),
    };
    chain[0].variables = variables()
        .filter_map(|name| {
            let value = std::env::var_os(name)?;
            Some((name.to_owned(), value.to_string_lossy().into_owned()))
        })
        .collect();
    judge(&chain)
}

fn variables() -> impl Iterator<Item = &'static str> {
    let of_agents = VARIABLES.iter().map(|(name, _)| *name);
    let of_editors = EDITOR_TERMINALS.iter().map(|(name, _)| *name);
    of_agents.chain([AGENT, AI_AGENT]).chain(of_editors)
}

/// The process and all that are above it. Never empty.
fn chain(process: i32) -> Result<Vec<Process>, Sign> {
    let variables: Vec<&str> = variables().collect();
    chain_of(
        process,
        |id| process::read(id, &variables),
        process::belongs_to_another_user,
    )
}

fn chain_of(
    process: i32,
    read: impl Fn(i32) -> Option<Process>,
    belongs_to_another_user: impl Fn(i32) -> bool,
) -> Result<Vec<Process>, Sign> {
    let mut failed = process;
    let mut chain: Vec<Process> = Vec::new();
    // A parent can end at this moment, and then the process gets another one.
    for _ in 0..3 {
        chain.clear();
        let mut next = process;
        loop {
            let Some(process) = read(next) else {
                failed = next;
                break;
            };
            next = process.parent;
            chain.push(process);
            if next <= 0 {
                return Ok(chain);
            }
            if chain.len() > LONGEST {
                return Err(Sign::Unknown);
            }
        }
    }
    // With the option `hidepid` of /proc, Linux hides the processes of other users, and some of
    // the same one. An agent runs as this user and stays visible, or at least what it starts.
    let is_end = chain.last().is_some_and(|last| {
        belongs_to_another_user(failed)
            // sshd becomes the user too, and hides like `querent` itself.
            || last.leads_terminal && is_login_shell(last)
    });
    if cfg!(target_os = "linux") && is_end && read(1).is_none() {
        return Ok(chain);
    }
    Err(Sign::Unreadable(failed))
}

/// Whoever signs somebody in puts a hyphen in front of the name.
fn is_login_shell(process: &Process) -> bool {
    let called = process.arguments.first();
    called.is_some_and(|name| name.starts_with('-'))
        && names(process).any(|name| SHELLS.contains(&name.as_str()))
}

/// Begins with the client. Ends with the first process of the system.
fn judge(chain: &[Process]) -> Option<Sign> {
    for process in chain {
        if let Some(agent) = agent(process) {
            return Some(Sign::Program {
                agent,
                name: process.name.clone(),
                process: process.id,
            });
        }
    }
    for process in chain {
        if let Some((variable, agent)) = revealing_variable(process) {
            return Some(Sign::Variable {
                agent,
                variable,
                name: process.name.clone(),
                process: process.id,
            });
        }
    }
    let client = chain.first()?;
    if names(client).any(|name| RELAYS.contains(&name.as_str())) {
        return Some(Sign::Relay {
            name: client.name.clone(),
            process: client.id,
        });
    }
    is_orphan(chain).then_some(Sign::Orphan)
}

/// Whether nothing but shells is between the client and the program that adopts processes whose
/// parent has ended. A terminal, an editor, tmux or sshd would be there if a person had started it.
fn is_orphan(chain: &[Process]) -> bool {
    let is_shell = |process: &Process| names(process).any(|name| SHELLS.contains(&name.as_str()));
    let above = &chain[1..];
    let shells = above.iter().take_while(|process| is_shell(process)).count();
    // The shell that a container starts for somebody at a terminal.
    if shells > 0 && above[shells - 1].leads_terminal {
        return false;
    }
    let Some(adopter) = above.get(shells) else {
        // The first process can't be read, or a shell is the first process of a container.
        return chain[shells].parent == 1;
    };
    // Next to the first process, systemd has one for each user that does the same.
    adopter.id == 1 || adopter.name == "systemd"
}

fn agent(process: &Process) -> Option<&'static str> {
    let script = script(process);
    let named = names(process)
        .chain(script.map(base_name))
        .find_map(|name| AGENTS.into_iter().find(|agent| *agent == name));
    if named.is_some() {
        return named;
    }
    let paths = [process.program.as_deref(), script];
    paths.into_iter().flatten().find_map(|path| {
        let (_, agent) = PLACES.iter().find(|(place, _)| path.contains(place))?;
        Some(*agent)
    })
}

/// All the names of a program: the one in the list of processes, the one of its file, and the one
/// under which it was called.
fn names(process: &Process) -> impl Iterator<Item = String> + '_ {
    let called = process.arguments.first();
    [
        Some(&process.name),
        process.program.as_ref(),
        called.map(|name| name as &String),
    ]
    .into_iter()
    .flatten()
    .map(|name| base_name(name))
}

/// `/opt/bin/Codex.exe` is `codex`, and `-zsh`, as a login shell calls itself, is `zsh`.
fn base_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or_default();
    let name = name.to_ascii_lowercase();
    let name = [".exe", ".js", ".mjs", ".cjs", ".py"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(&name);
    name.trim_start_matches(['-', '.']).to_owned()
}

/// The script that an interpreter runs, or the name of the module.
fn script(process: &Process) -> Option<&str> {
    let is = |start: &str| names(process).any(|name| name.starts_with(start));
    let (with_value, command): (&[&str], &[&str]) = if is("python") || is("pypy") {
        (&["-W", "-X", "--check-hash-based-pycs"], &["-c"])
    } else if is("node") || is("bun") || is("deno") {
        (
            &[
                "-r",
                "--require",
                "--import",
                "--loader",
                "--experimental-loader",
                "-C",
                "--conditions",
                "--env-file",
            ],
            &["-e", "--eval", "-p", "--print"],
        )
    } else {
        return None;
    };
    let mut arguments = process.arguments.iter().skip(1).map(String::as_str);
    while let Some(argument) = arguments.next() {
        if command.contains(&argument) {
            return None;
        }
        if with_value.contains(&argument) {
            arguments.next();
        } else if argument == "-m" {
            return arguments.next();
        } else if !argument.starts_with('-') && !matches!(argument, "run" | "x") {
            return Some(argument);
        }
    }
    None
}

fn revealing_variable(process: &Process) -> Option<(&'static str, &'static str)> {
    let value = |wanted: &str| {
        let mut variables = process.variables.iter();
        let (_, value) = variables.find(|(name, _)| name == wanted)?;
        Some(value.as_str()).filter(|value| !matches!(*value, "" | "0" | "false"))
    };
    let in_editor = EDITOR_TERMINALS
        .iter()
        .any(|(name, expected)| value(name) == Some(expected));
    let own = VARIABLES
        .into_iter()
        .filter(|(name, _)| !(in_editor && *name == CLAUDECODE))
        .find(|(name, _)| value(name).is_some());
    let named = |variable: &str| {
        let value = value(variable)?.to_ascii_lowercase();
        // As GitHub calls its agent there.
        let value = value
            .trim_start_matches("github")
            .trim_start_matches(['-', '_']);
        // Such as `claude-code_2-1-358_agent`.
        let name = value.split(['-', '_', ' ', '/', '@']).next()?;
        AGENTS.into_iter().find(|agent| *agent == name)
    };
    own.or_else(|| Some((AGENT, named(AGENT)?)))
        .or_else(|| value(AI_AGENT).map(|_| (AI_AGENT, named(AI_AGENT).unwrap_or(SOME_AGENT))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(id: i32, name: &str) -> Process {
        Process {
            id,
            name: name.to_owned(),
            ..Process::default()
        }
    }

    fn called(id: i32, name: &str, program: &str, arguments: &str) -> Process {
        Process {
            program: Some(program.to_owned()),
            arguments: arguments.split(' ').map(str::to_owned).collect(),
            ..process(id, name)
        }
    }

    fn with(name: &str, variables: &[(&str, &str)]) -> Process {
        let owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        Process {
            variables: variables.iter().map(owned).collect(),
            ..process(50, name)
        }
    }

    /// The client below a shell below this process, which a terminal has started.
    fn below(process_above: Process) -> Option<Sign> {
        judge(&[
            process(90, "querent"),
            process(80, "zsh"),
            process_above,
            process(20, "Terminal"),
            process(1, "launchd"),
        ])
    }

    fn agent_above(process: Process) -> Option<&'static str> {
        match below(process) {
            Some(Sign::Program { agent, .. } | Sign::Variable { agent, .. }) => Some(agent),
            None => None,
            sign => panic!("{sign:?}"),
        }
    }

    #[test]
    fn the_user_learns_from_the_system_who_asks_and_where() {
        let own = std::process::id() as i32;
        let program = Sign::Program {
            agent: "claude",
            name: "cl\u{1b}[2Jaude`".to_owned(),
            process: own,
        };
        let Asker { who, folder, kind } = Asker::of(Some(&program), Some(1));
        assert_eq!(kind, "claude");
        assert_eq!(who, format!("claude (process {own}, `cl?[2Jaude?`)"));
        // Of the agent, not of the shell that it has sent somewhere else.
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(folder.as_deref(), here.to_str());
        let relay = Sign::Relay {
            name: "ssh".to_owned(),
            process: own,
        };
        let Asker { who, folder, .. } = Asker::of(Some(&relay), Some(own));
        assert!(
            who.contains("another computer") && folder.is_none(),
            "{who}"
        );
        assert!(Asker::of(None, Some(own)).who.contains("calls itself"));
    }

    #[test]
    fn agents_are_recognized_the_way_they_really_run() {
        for (agent, name, program, arguments) in [
            // Claude Code: its app on macOS, its file on Linux, and the npm package.
            (
                "claude",
                "claude",
                "/Users/x/.local/share/claude/versions/bundles/2.1.358@2e/claude.app/Contents/MacOS/claude",
                "claude --resume",
            ),
            (
                "claude",
                "2.1.358",
                "/home/x/.local/share/claude/versions/2.1.358",
                "/home/x/.local/bin/c",
            ),
            (
                "claude",
                "node",
                "/usr/bin/node",
                "node --max-old-space-size=8192 /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            ),
            (
                "codex",
                "codex",
                "/usr/lib/node_modules/@openai/codex/vendor/x/codex/codex",
                "codex",
            ),
            (
                "codex",
                "MainThread",
                "/usr/bin/node",
                "node /usr/bin/codex",
            ),
            (
                "gemini",
                "node",
                "/usr/bin/node",
                "node /usr/local/bin/gemini",
            ),
            (
                "gemini",
                "node",
                "/usr/bin/node",
                "/usr/bin/node --max-old-space-size=9 /x/@google/gemini-cli/bundle/gemini.js -p hi",
            ),
            (
                "opencode",
                "opencode.exe",
                "/usr/lib/node_modules/opencode-ai/bin/opencode.exe",
                "opencode",
            ),
            (
                "copilot",
                "copilot",
                "/usr/lib/node_modules/@github/copilot-linux-x64/copilot",
                "copilot",
            ),
            (
                "cursor-agent",
                "node",
                "/Users/x/.local/share/cursor-agent/versions/2026.12.29/node",
                "/Users/x/.local/bin/agent --use-system-ca /x/index.js",
            ),
            (
                "aider",
                "python3.12",
                "/usr/bin/python3.12",
                "/usr/bin/python3 -X utf8 /home/x/.local/bin/aider",
            ),
            ("aider", "Python", "/x/Python", "python -m aider --model x"),
            ("goose", "goose", "/usr/bin/goose", "goose session"),
            ("crush", "crush", "/usr/bin/crush", "crush"),
            ("qwen", "node", "/usr/bin/node", "node /usr/bin/qwen"),
            ("amp", "amp", "/home/x/.amp/bin/amp", "amp"),
            (
                "auggie",
                "node",
                "/usr/bin/node",
                "node /usr/lib/node_modules/@augmentcode/auggie/auggie-v2.mjs",
            ),
            (
                "cline",
                "cline",
                "/x/@cline/cli-linux-x64/bin/cline",
                "cline",
            ),
            (
                "droid",
                "droid",
                "/x/@factory/cli-linux-x64/bin/droid",
                "droid",
            ),
            (
                "kilocode",
                "kilo",
                "/x/@kilocode/cli-linux-x64/bin/kilo",
                "kilo",
            ),
        ] {
            let found = agent_above(called(50, name, program, arguments));
            assert_eq!(found, Some(agent), "{arguments}");
        }
    }

    #[test]
    fn programs_that_only_mention_an_agent_are_none() {
        for (name, program, arguments) in [
            ("nvim", "/usr/bin/nvim", "nvim claude"),
            ("nvim", "/usr/bin/nvim", "nvim /home/x/codex/gemini.js"),
            ("node", "/usr/bin/node", "node server.js claude"),
            ("node", "/usr/bin/node", "node -e claude"),
            ("node", "/usr/bin/node", "node -r claude app.js"),
            ("python3", "/usr/bin/python3", "python3 -c aider aider"),
            ("claudette", "/usr/bin/claudette", "claudette"),
            (
                "Terminal",
                "/Applications/claude-notes/Terminal",
                "Terminal",
            ),
        ] {
            let found = agent_above(called(50, name, program, arguments));
            assert_eq!(found, None, "{arguments}");
        }
    }

    #[test]
    fn variables_reveal_an_agent_that_is_gone() {
        for (agent, name, value) in [
            (Some("claude"), "CLAUDECODE", "1"),
            (Some("claude"), "AI_AGENT", "claude-code_2-1-358_agent"),
            (Some("copilot"), "AI_AGENT", "github-copilot-cli"),
            (Some("goose"), "AGENT", "goose"),
            (Some("copilot"), "AI_AGENT", "github_copilot_vscode_agent"),
            (Some("copilot"), "COPILOT_AGENT", "1"),
            (Some("cline"), "CLINE_ACTIVE", "true"),
            (Some("amp"), "AGENT", "amp"),
            (Some(SOME_AGENT), "AI_AGENT", "new-agent"),
            (Some(SOME_AGENT), "AI_AGENT", "1"),
            (Some("codex"), "CODEX_THREAD_ID", "0199-x"),
            (Some("gemini"), "GEMINI_CLI", "1"),
            // Somebody else's idea of an agent, or none at all.
            (None, "AGENT", "1"),
            (None, "AGENT", "Mulder"),
            (None, "AGENT", "amplifier"),
            (None, "AI_AGENT", ""),
            (None, "AI_AGENT", "0"),
            (None, "AI_AGENT", "false"),
            (None, "GEMINI_CLI", "0"),
            (None, "SSH_AGENT_PID", "12"),
        ] {
            let found = agent_above(with("tmux", &[(name, value)]));
            assert_eq!(found, agent, "{name}={value}");
        }
    }

    #[test]
    fn the_terminal_of_an_editor_with_an_extension_of_claude_is_for_people() {
        for terminal in EDITOR_TERMINALS {
            let user = with("zsh", &[(CLAUDECODE, "1"), terminal]);
            assert_eq!(agent_above(user), None);
            let child = ("CLAUDE_CODE_CHILD_SESSION", "1");
            let agent = with("zsh", &[(CLAUDECODE, "1"), terminal, child]);
            assert_eq!(agent_above(agent), Some("claude"));
        }
    }

    #[test]
    fn a_relay_counts_only_when_it_is_the_client_itself() {
        for name in ["ssh", "sshd-session", "tsh", "socat"] {
            let chain = [process(9, name), process(8, "zsh"), process(1, "launchd")];
            assert!(matches!(judge(&chain), Some(Sign::Relay { .. })), "{name}");
            // Somebody who works on a server.
            assert_eq!(below(process(50, name)), None, "{name}");
        }
    }

    #[test]
    fn a_client_whose_starter_is_gone_counts_as_an_agent() {
        let shell = |id| process(id, "sh");
        let first = |name| process(1, name);
        let client = || process(9, "querent");
        for (chain, orphan) in [
            (vec![client(), first("launchd")], true),
            (vec![client(), shell(8), shell(7), first("systemd")], true),
            (
                vec![client(), shell(8), process(5, "systemd"), first("systemd")],
                true,
            ),
            (vec![client(), shell(8), first("tini")], true),
            // An editor or a terminal is there.
            (vec![client(), process(8, "nvim"), first("launchd")], false),
            (
                vec![client(), shell(8), process(7, "login"), first("systemd")],
                false,
            ),
            // `docker run -it debian bash`, and `docker exec`.
            (vec![client(), first("bash")], false),
            (vec![client(), shell(8)], false),
            (vec![client()], false),
        ] {
            let expected = orphan.then_some(Sign::Orphan);
            assert_eq!(judge(&chain), expected, "{chain:?}");
        }
        let in_terminal = Process {
            leads_terminal: true,
            ..shell(8)
        };
        assert_eq!(judge(&[client(), in_terminal, first("tini")]), None);
    }

    /// What `hidepid` shows: numbers of the user's processes that are visible, all others hidden.
    #[cfg(target_os = "linux")]
    #[test]
    fn hidden_processes_of_other_users_end_the_chain() {
        let look = |processes: &[Process], others: &[i32]| {
            let read = |id| processes.iter().find(|process| process.id == id).cloned();
            let chain = chain_of(90, read, |id| others.contains(&id));
            chain.map(|chain| judge(&chain))
        };
        let child = |id, parent, name: &str| Process {
            parent,
            ..process(id, name)
        };
        let client = || child(90, 80, "querent");
        let terminal = || child(80, 70, "tmux: server");
        // `login` belongs to root.
        assert_eq!(look(&[client(), terminal()], &[70, 1]), Ok(None));
        // Without the option this process isn't hidden, only gone or out of reach.
        let first = child(1, 0, "systemd");
        let hidden = Err(Sign::Unreadable(70));
        assert_eq!(look(&[client(), terminal(), first], &[70]), hidden);
        assert_eq!(look(&[client(), terminal()], &[1]), hidden);
        // The client itself has to be readable.
        assert_eq!(look(&[], &[90, 1]), Err(Sign::Unreadable(90)));
        // What is visible still tells.
        let claude = look(&[client(), child(80, 70, "claude")], &[70, 1]);
        assert!(matches!(claude, Ok(Some(Sign::Program { .. }))));
        let orphan = look(&[client(), child(80, 1, "sh")], &[1]);
        assert_eq!(orphan, Ok(Some(Sign::Orphan)));
        // sshd belongs to the user after the login, and hides. An agent can hide too, but it
        // doesn't start a login shell.
        let shell = |called: &str, leads_terminal| Process {
            arguments: vec![called.to_owned()],
            leads_terminal,
            ..child(80, 70, "bash")
        };
        assert_eq!(look(&[client(), shell("-bash", true)], &[1]), Ok(None));
        for shell in [shell("bash", true), shell("-bash", false)] {
            assert_eq!(look(&[client(), shell], &[1]), hidden);
        }
    }

    #[test]
    fn a_process_that_is_gone_counts_as_an_agent() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let id = child.id() as i32;
        child.wait().unwrap();
        assert_eq!(sign_of(Some(id)), Some(Sign::Unreadable(id)));
        assert_eq!(sign_of(None), Some(Sign::Unknown));
    }

    #[test]
    fn a_strange_name_cannot_draw_on_the_terminal() {
        let sign = below(called(50, "a\x1b[2J`\u{202e}", "/x/claude", "claude"));
        let text = sign.unwrap().to_string();
        assert!(text.contains("`a?[2J??`"), "{text}");
    }
}
