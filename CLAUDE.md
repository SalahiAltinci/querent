# Querent

A Neovim plugin and a background engine that give Neovim and AI agents safe access to databases. Written in Rust, the plugin in Lua.

Read `docs/design.md` before you change anything. It holds the decisions that all tasks share. Your own task has a brief that isn't part of the repository; whoever gave you the task says where it is.

## Commands

- `scripts/check.sh` runs everything that must pass: formatting, clippy, and all tests, including those that need a database.
- `scripts/test-db.sh up` starts the test databases in Docker, `down` stops them. They are shared by all worktrees, so never run `down` while you work on a task.
- `scripts/vm.sh run '<command>'` copies your worktree into a virtual machine and runs the command there. Dangerous tests run only this way, see below.
- `scripts/vm.sh run 'scripts/test-oracle.sh'` runs what `scripts/check.sh` leaves out for Oracle: requests to cancel by urgent bytes, 5,000 tables, all kinds of definitions, and nonsense from the server. Run it after a change to `crates/oracle`.
- `cargo test -p querent-core` tests one crate. Prefer this while you work.

Every worktree builds into its own `target` folder. Leave `CARGO_TARGET_DIR` unset.

## How to work on a task

- Change only the files your task owns. If you need something in a shared crate (`core`, `protocol`), add to it. Don't rename or remove anything there, because other agents build on it at the same time.
- Commit to the branch of your worktree, in steps that each pass `scripts/check.sh`. Don't push, and don't touch `main`.
- If the design is wrong or unclear, fix `docs/design.md` in the same commit as the code and say so in your report.
- Run what you built. A task isn't done because it compiles: use it the way a person or an agent would, and look at the output.
- Your report says what works, how you checked it, what doesn't work or wasn't checked, and what you changed in shared crates. State failures plainly.

## Shared with others

- Give every engine you start, in tests and by hand, its own `QUERENT_STATE_DIR`, `QUERENT_CONFIG_DIR` and `QUERENT_SSH_KEY` in a temporary folder. Otherwise all worktrees, and the user, share one engine, and it opens the user's own SSH key. Keep these paths short: a socket path has at most 104 bytes on macOS.
- Docker also holds containers, images and volumes of other projects. Touch only those of the compose project `querent`, and never prune.
- Stop the programs you started, by process id. Never kill by name.
- Nothing may open a window on the user's screen or make macOS ask for a password or for access. That rules out debuggers and profilers such as `lldb`, `sample` and `leaks` on the Mac; use them in the virtual machine.
- Dangerous tests never run on this computer, only in the virtual machine, which sees none of its files. Dangerous are: fuzzing, long stress runs, input that can use up memory or the stack, killing at random, filling a disk, hostile servers, attack code, and anything that makes a database run programs or write files. `scripts/vm.sh up` starts the machine; leave it running, because others use it too. A small version of such a test may be part of `scripts/check.sh` if it is limited in time and memory and touches only its own temporary folder or schema.
- Read only the repository, the folders your brief names, your own temporary folder, `~/.cargo/registry` and the Rust toolchain. Never start `find`, `grep -r`, `rg`, `du` or `mdfind` at `/`, `/Users` or the home folder: macOS then asks the user for access to their private folders, also when the results leave these out.
- Don't install anything outside the repository.
- Don't download anything over 200 MB, such as database images, unless your brief allows it. Leave that part out and name it in your report.
- Neovim 0.13 is installed. Start it with `--clean` and with `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` in a temporary folder, so that you never touch the user's own files.

## Code

- Rust edition 2024, toolchain in `rust-toolchain.toml`. Clippy warnings are errors.
- Each module starts with a `//!` comment that says what it is for. Other comments explain why, not what.
- No `unwrap` or `expect` outside tests, unless a comment or the message says why it can't fail.
- Prefer plain functions and data over new traits, builders and generics. Add an abstraction when a second user needs it.
- Errors tell the reader what happened and what to do about it.
- `unsafe` needs a `// SAFETY:` comment.
- Add a dependency only when it saves real work. Name it in `[workspace.dependencies]`.

## Tests

- Test names state the behavior: `a_closed_client_rolls_back_its_transaction`.
- Tests that need a database are marked `#[ignore = "needs scripts/test-db.sh up"]`. `scripts/check.sh` runs them too. They fail when the database is missing, they never skip themselves.
- Live tests share one server, so each creates its own schema or database with a random name and drops it at the end.
- Never put a real host, user or password in a test. Generate SSH keys for tests in a temporary folder. Never read `~/.ssh`.

## Secrets

- Passwords, passphrases and private keys never appear in logs, errors, protocol messages, process arguments or environment variables. They live in the `Secret` type, which prints as `***` and can't be serialized by accident. The one message that carries a passphrase is `querent/unlock`.
- No test, example or command you run may read the user's own connection files, SSH keys or DataGrip settings.

## Borrowed code

Two projects solve similar problems and may be read and reused: dbento (MIT or Apache-2.0) and OpenGrip (MIT). Your brief says where the copies are.

- Read them as text only. Don't build or run them.
- They are young. Treat their code as a hint, not as proof that something works, and test what you take.
- For code you copy or adapt, add an entry to `THIRD_PARTY.md` with the project, file, license and copyright line.
- Don't use code from DBDelve. It is GPL.

## Commits

One change per commit. The subject is a plain sentence in the imperative, such as "Close sessions when their client disconnects". The body says why when that isn't obvious. End with a `Co-Authored-By` line for the model that wrote it, for example `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
