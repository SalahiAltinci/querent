# Design

Querent gives Neovim and AI agents access to databases. A background program, the engine, holds the connections and passwords. Everything else is a thin client of it.

```
Neovim       -> querent lsp  (stdio) -+
Claude Code  -> querent mcp  (stdio) -+-> engine.sock -> querent engine -> databases
shell        -> querent ...          -+
```

There is one binary, `querent`. It runs on macOS and Linux, needs no Oracle or other client libraries, and does not depend on any terminal.

## Why an engine

- Passwords are unlocked once and stay in one process.
- The rules for agents are enforced in one place that the agent does not control.
- Neovim, agents and the shell see the same connections.
- A server can use the engine on another machine by forwarding one socket over SSH.

## Crates

| Folder | Crate | Holds |
|---|---|---|
| `crates/core` | `querent-core` | Shared types, the `Driver` and `Session` traits, the demo driver. No I/O. |
| `crates/protocol` | `querent-protocol` | Message types, framing, and the client side of the socket. |
| `crates/engine` | `querent-engine` | Socket server, sessions, results, policy, language server glue. |
| `crates/vault` | `querent-vault` | Connection files, encrypted with SSH keys. |
| `crates/postgres` | `querent-postgres` | PostgreSQL driver. Other databases get their own crate. |
| `crates/oracle` | `querent-oracle` | Oracle driver, with the protocol. |
| `crates/sqlite` | `querent-sqlite` | SQLite driver. |
| `crates/redis` | `querent-redis` | Redis driver. |
| `crates/tls` | `querent-tls` | What the TLS modes mean, for all drivers. |
| `crates/sql` | `querent-sql` | Splitting, classifying, completing and checking SQL. No I/O. |
| `crates/mcp` | `querent-mcp` | Tools for agents, see below. A client of the engine. |
| `crates/cli` | `querent` | The binary, and a library `querent_cli` with one module per subcommand. |
| `lua`, `plugin`, `doc` | | The Neovim plugin, see below. Its tests are in `tests/plugin`. |

`core` depends on no other crate here. `vault`, `sql` and `tls` depend only on `core`, drivers on `core` and `tls`. `mcp` depends on `core` and `protocol`, never on `engine`.

## Connection profiles

A profile is everything needed to reach one database: kind, host, port, database, user, password, TLS mode, SSH tunnel, options, and the rules below. Its name is the name of its file. The file repeats it inside, see below.

- `access`: `read-write` (default) or `read-only`, for the user's own sessions.
- `agents`: `none`, `schema` (default) or `rows`. What agents may see. An optional second user and password for agents lets the database limit them too.
- `agent-changes`: `never` (default, also for a file that doesn't mention it) or `ask`. Whether agents may ask the user for a change, see "Approving changes". It has no effect with `agents = "none"` or `access = "read-only"`.
- `production`: when true, a statement that may write needs a confirmation from the user.

A profile with a tunnel never connects directly, see "SSH tunnels": that could send the password to another host.

Host, user and password always travel together. No code path combines a password from one place with a host from another, because an edited host would then receive the password. With another SSH server the same host is another machine, so `edit` asks for the passwords again then, and `edit --stdin` keeps old ones only with `--yes`.

`core` defines a `ProfileStore` trait: list the names, load one profile, tell whether the key is locked, unlock. The vault implements it. The engine only knows the trait, and calls it on threads where it may block.

## Connection files

- One file per connection: `~/.config/querent/connections/<name>.age`. Names match `[A-Za-z0-9][A-Za-z0-9._-]*`.
- The format is standard age, armored, encrypted to one or more SSH public keys. The `age` command line tool can open it: `age -d -i ~/.ssh/id_ed25519 <file>`.
- The content is TOML: the profile with keys in kebab-case, plus `readers`, the full public keys the file is encrypted for. Editing encrypts to exactly these keys again. They are inside the file, because a readable list next to it could be changed to add a stranger's key. A file without `readers`, which somebody has made by hand, can be used; the first change encrypts it for the user's own key alone and says so.
- The content also has the `name` of the connection. A file under another name is refused, except by `remove`: somebody without a key can copy one file over another, and `share dev` would then give away the password of `prod`. `querent connection rename` changes both names. A file made by hand can lack the name and gets it with the first change. The name is the one in the folder, also on a disk that doesn't tell `shop` from `Shop`: there `Shop` doesn't open `shop.age`, but can't be added next to it either.
- A file that opens is no proof of who wrote it, because anybody can encrypt for a public key. Who can write into the folder, for example into a synced copy of it, can't read a password, but can do this:
  - Bring back an old file of the same name, with its old password, its old readers and its old rules, such as `production` and `agents`. Nothing notices this by itself. Querent keeps no record of the state of each file, because that would complain about every change that comes from another computer.
  - Plant a file of their own, with a host, rules and readers of their choice.
  - So `edit` needs a yes before the first question when other keys can open the file, or when it sets `ssh`, `options` or `ca-file`, which have a say in where the password goes. It shows all of them. With `--stdin` it needs `--yes` instead. `share` shows what it hands out and who has it already, and asks too. The user's own key can't be taken out.
- Without the key a file shows its name, how many keys open it, and for each SSH key a short digest. Whoever has a public key can test whether it is one of them. Everything else is encrypted.
- A mistake in the TOML is reported with the line and key, never with the text that the `toml` crate adds to its errors: it quotes the line, which can be the one with the password.
- Files have mode 0600, folders 0700. Writing goes to a temporary file in the same folder, then renames. It fails when the file isn't the one any more that was read before. Every change of a file or a name locks the folder `connections`, then the folder of the target if the file is a link. Folders and files that other users can write to are refused, also for reading. A group with nobody else in it is fine on Linux, see there. This looks at the owner and the mode, not at access control lists.
- A file can be a link, as with many dotfile managers. A change goes to its target and `remove` deletes only the link. `add` refuses a name that is taken, also by a link to nowhere. Only regular files of at most 1 MB are read.
- `querent connection edit <name> --stdin` replaces a connection with a text, for example the changed output of `show`. It is the way to values that have no question. It keeps the readers, and it keeps passwords and options that the text doesn't mention, because `show` can't print them, and says so. An empty text removes one.
- The commands under `querent connection` work on the files themselves and ask for the passphrase each time, because the engine never hands out a password. Only `list` and `test` ask the engine, and only these two work for an agent. No command prints a password: `show` names the options without their values, and leaves out a host that is a URL and other values that look like they contain a password.
- The allocator of the `querent` program wipes every block of memory that is freed, because `age`, `toml` and `rpassword` leave copies of passwords and keys behind. Reading a million rows of the demo takes about 5 percent longer with it. The engine and all commands that touch a password turn off core dumps. Copies on the stack and in swap space stay possible.
- The private key defaults to `~/.ssh/id_ed25519`, `QUERENT_SSH_KEY` overrides it. When `QUERENT_CONFIG_DIR` is in a folder for temporary files, as in a test, the default is `ssh-key` in that folder, and tunnels use its folder `ssh` instead of `~/.ssh` and the ssh-agent. So a test that forgets a variable doesn't open the user's key. ssh-agent can't decrypt, so the key file itself is needed. An engine keeps the open key. When a file isn't encrypted for it and another key is at the path by now, it forgets the old one and counts as locked. ECDSA and hardware keys don't work with age and get a clear error.
- The `age` crate marks SSH recipients as deprecated, because they are not safe against future quantum computers. This was decided on purpose: these are passwords that can be changed, and the SSH key is what the user already has everywhere. Allow the deprecation in one module only.

## Adding connections

- `add` and `edit` ask one question at a time, with a line editor of their own (`connection/console.rs`): Up goes back a question, Esc and Ctrl-C leave without saving anything, text is broken between words, also in the narrow window of an editor, and an answer that is longer than the line scrolls instead of wrapping.
- At the question for the database or the host, a whole address is taken as well: `postgres://`, `mysql://`, `redis://`, `rediss://`, those of JDBC for PostgreSQL, MySQL, MariaDB, Oracle, Redis and SQLite, `sqlite:///path`, and `host:port`. Only what a person types is read as an address, never a value from a file. What is understood is shown without the password, and only the rest is asked; going back asks also what the address had answered.
- Of the parameters of an address only those for the user, the password and TLS are used. The others are named and left out, because many of them name files or classes; what has no `=`, or follows the password, is not named, because it can be a part of a password with an `&`. `rediss://` and `ssl=true` of JDBC mean `verify-full`, as those programs check the certificate then; of several TLS settings the strictest counts.
- A password in an address is used. When Enter is pressed, the line is drawn again with `***` for it, and for the value of every parameter that isn't about the user or TLS. No error about an address quotes it, because a password with a `/` or `?` breaks it apart.
- Nothing can tell for sure whether a line that isn't taken holds a password: an address that is left half typed, `app/secret@db`, the settings of a driver. So a line that is left with Esc, Ctrl-C or Up, or is refused, keeps only what is behind `://`, or behind the first `:`, `/` or `=`, as `***`. What looks like a password is refused at a question that has no place for it, such as the user, and so is anything with `://`.
- A typed line counts as refused from the moment of Enter, and every function that prints first blanks such a line. Only the line editor takes a line, after the question has judged it, so no message can stand below a line that was refused. A judgment only looks; what is to be said about an answer is said after it is taken.
- Signals leave the line as it is: after `kill`, SIGHUP or SIGQUIT, and when the window is closed, a half typed address stays on the screen or in the scrollback.
- A terminal that becomes narrower breaks the line into rows. The editor looks at the width before each drawing and clears the line from its first row. A terminal that cuts lines instead of breaking them can lose the end of the question then.
- The editor turns on bracketed paste, and takes no line break in a pasted text as Enter. It turns it off on every way out, also in the signal handler. Where a terminal has no bracketed paste, what arrives at once behind an address or a refused line is left out, with a note, so that it can't answer the next questions.
- The cursor moves over what a person sees as one character, such as an emoji of several parts.
- What a connection can't work without is asked again: the host, the user for PostgreSQL, MySQL and Oracle, the file for SQLite, a service or SID for Oracle.
- Passwords from the file don't move to a machine behind another SSH server. Those typed in the same run do.
- The connection is saved after the last answer. Then `add` and `edit` offer to test it through the engine. After a test of a new connection that fails, they offer to change the answers. After one of a changed connection, there are three choices: put the old values back, which Enter and Esc take, keep the new ones, or change the answers. Putting back writes the old encrypted file again, which is kept in memory until then, so no old password is needed in the clear. Whatever goes wrong while the answers are changed leads back to the three choices. Where the database was never reached, because the SSH key stayed closed, or only a sign-in at the SSH server is missing, Enter keeps the new values. Ctrl-C while the test connects leaves them saved.

## Taking over connections from DataGrip

`querent connection import datagrip <folder>...` reads a project (`.idea/dataSources.xml` with `dataSources.local.xml`, `sshConfigs.xml`, `databaseColors.xml` and the colors in `workspace.xml`), a folder that holds projects, or the settings folder of the program (`options/` and `projects/*/`). Without a path it says where the folders usually are and reads nothing. What is where in these files was learned from the importers of dbento and DBeaver; see `connection/datagrip.rs`.

- It takes over the name, kind, host, port, database, user, TLS mode, SSH server and "read-only". A red color, or a name, folder or host with `prod`, `production`, `prd` or `live`, asks whether it is production. `agents` is `schema`, as always, and nothing that exists is overwritten.
- **Each folder by itself.** Sources are never merged across folders, because a copied project keeps the ids. The same source with the same values in two folders is one. The SSH server of a source is the one of its own folder; if it has none there, that of another named folder, which is then named. If those disagree, the source is refused. A project often has its SSH servers only in the settings, so both are named.
- Passwords are not in these files but in the Keychain or a KeePass file, and Querent never opens either. It asks for each one. Enter leaves it for later, `-` is none. `=` is offered only when an earlier one goes to the same host, port and SSH server, names it, and copies its password at once. A password that a file does have, for example in an address, is not taken.
- **What there is already** is marked: connections with the same kind, host, port, SSH server, database or SID, and user, for which the connection files are opened, with the passphrase. The default is then only the new ones.
- **Leaving** after something was typed asks first, and can add those that are done.
- The files can come from anywhere, so they are a claim of a stranger:
  - Only the named folders are read. A link is refused however the path is named: a link to a file, or a file or `.idea` folder that leads out of its project. Files are opened without blocking, then looked at: something else can't be read, also when it takes the place of a file in that moment. No file over 8 MB, and XML without a DTD.
  - Values are shown in quotes, short where they only describe, and host, port, TLS and SSH server stand directly above each question for a password. A user name with blanks is refused. Errors name the file and line, never a text.
  - A TLS mode of `disable` or `prefer` that a file asks for, for another computer, is asked about, with `require` as the default.
  - Parameters of the driver, also those that name files and classes, are left out and named. A file with certificates and one with a certificate for signing in are named, never used.
  - Only what a connection needs is taken: no option except the SID of Oracle, and the SSH server must pass the same check as a typed one, so that nothing becomes an argument of `ssh`. A host with letters outside of ASCII, which can look like others, or a path of a socket is refused. A server without a dot may be a name from `~/.ssh/config`, which is said.
  - A source that goes through SSH never becomes a direct connection, also when its SSH server isn't found.
  - The path of a SQLite file is shown without links, as it is stored, and it is said when it is outside of the folder that was named.
- What Querent can't do is listed with the reason: other databases, connect descriptors and names of `tnsnames.ora` for Oracle, several hosts, a proxy before SSH, a way that DataGrip makes itself (such as into Kubernetes), and ways of signing in without a password to type (such as AWS IAM). A source of `pgpass` is taken, with a note; one with `no-auth` without a password.
- A file that can't be read leaves out its folder, not the others. Projects that the settings list elsewhere are named, and nothing is looked at there.

## Engine lifecycle

- State folder: `$QUERENT_STATE_DIR`, else `$XDG_STATE_HOME/querent`, else `~/.local/state/querent`, mode 0700. It holds `engine.sock` (0600), a lock file and the log.
- Config folder: `$QUERENT_CONFIG_DIR`, else `$XDG_CONFIG_HOME/querent`, else `~/.config/querent`.
- `QUERENT_SOCKET` points clients at another socket and turns off starting an engine. Forwarding over SSH uses this.
- These variables hold absolute paths, because the engine runs in another folder than its clients.
- Everybody shares one engine, whoever has started it, and an agent often has another environment than the user. So:
  - A client starts the engine with `HOME`, `QUERENT_DEMO` and its state folder, config folder and key, and nothing else. In particular, `SSL_CERT_FILE` has no effect on it. Whoever needs other certificates sets `ca-file`, and what something else needs has to be added on purpose. The ssh-agent is no part of this: clients name it when they connect, see "SSH tunnels".
  - A client says which config folder and key it would use. If the engine uses others, the answer to `initialize` is an error that names both and what to do. `querent lsp` asks this before it starts to copy, because the editor doesn't know the paths.
  - The engine keeps the sandbox of whoever has started it, and nothing can take that away. At its start it looks whether it can see the processes above itself. If not, it would take everybody for an agent, and says so in the log and in `querent status`. If an agent has started it, `querent status` says that too, and so does the hint of the user's error when a server can't be reached.
  - `querent stop` always works for a person: when the engine refuses because it takes them for an agent, the program ends it with a signal. Before that, it looks at itself, and makes sure that the process at the other end of the socket is called `querent engine` and that the lock of the state folder is taken. It never does this behind `QUERENT_SOCKET`.
- A client that finds no engine starts `querent engine` detached and waits for the socket. Two clients that start at the same time end up with one engine; the lock file decides. The lock file stays when the engine ends.
- macOS allows 104 bytes for the path of a socket. A longer path is an error that says so and names `QUERENT_STATE_DIR`.
- The log holds no SQL, no rows and no texts of database errors, because all of them can contain secrets. It takes only messages from Querent's own crates, because some database libraries log every statement. It does name connections, also those with `agents = "none"` once the user opens them, and an agent that can read the user's files can read that.
- The engine accepts only peers with its own user id, and clients refuse an engine of another user, or one in a state folder that others can write to: they could have put a link there to a socket of the user that leads to them.
- Each session belongs to one client. When the client goes away, its running statement is cancelled, its transaction rolled back and its sessions closed.
- A statement that ignores cancelling for 30 seconds loses its connection.
- The engine exits after 30 minutes without clients.
- When the engine is stopped, its sessions get 10 seconds to roll back. The connection that has sent `querent/shutdown` ends last, when the next engine can start. `querent stop` waits for that, and a client that starts an engine waits up to 30 seconds for the one before to end.

## SSH tunnels

A profile with `ssh` reaches its database through that machine. The engine starts the `ssh` of the system for that and doesn't speak SSH itself. What the user has set up in `~/.ssh/config` (names, jump hosts, hardware keys, certificates) then works as it does in their terminal, and security updates come with the system. The other way, the crate `russh`, would leave the list of known servers, the ways to sign in and the configuration to us. It would also be the only part of Querent that talks to a stranger on the network before a server has shown who it is.

**One `ssh` per server**

- Connections with the same `ssh` values share one. It ends 60 seconds after its last session, and with the engine. Two names in `~/.ssh/config` for the same server count as two.
- It has a folder `ssh/<4 letters>` in the state folder, mode 0700, with a configuration, a log of at most 10 MB, and a Unix socket for each database (`f0`, `f1`). The driver gets such a socket as `tunnel_socket`. A port on 127.0.0.1 would be open to every user of the computer.
- The engine adds these sockets over the control socket of `ssh` (`PROTOCOL.mux` in OpenSSH), so no host of a database appears in a command line. Every program of the user can connect to that control socket until the engine has deleted it, right after connecting. So `ssh` asks before it does anything for somebody there (`-M` twice), and a small script in the folder answers: it allows a socket in this folder that leads to a port, and refuses commands, shells and everything else. The engine ends `ssh` with a signal, because the request for that is refused too.
- A connection can die without a word, above all when a computer has slept or has changed the network. So before a session uses a tunnel that is there already, the server has to answer: the engine asks for a Unix socket that can't exist there (`/dev/null/querent`), and the refusal is the sign of life. That costs one round trip. Without an answer in 3 seconds, nobody gets this tunnel any more and a new one is made. If the computer has no network at that moment, the engine tries again for some 8 seconds, because it takes a moment to come back. A tunnel for which somebody has typed a password gets 10 seconds, because a new one needs them again.
- An error says that the SSH server works only when it has just answered in this way.
- `ssh` itself asks after 5 seconds of silence whether the server is still there, and gives up after three times without an answer. This is how sessions that are open already learn that the connection is gone. The configuration of the user can't change it: a common `ServerAliveInterval 60` would let a statement hang for minutes. When `ssh` has ended, its sessions are lost and say so with the last words of `ssh`. The next connection starts a new one.
- Everything has a time limit: 10 seconds for `ssh` to look at the configuration, 20 to connect, 2 to add a socket, 2 to end before it is killed. An `ssh` that hangs is ended and replaced, and holds up only those who go through the same server, and only for that time. What `ssh` has started itself ends with it, also when the client leaves while it waits.
- A small shell next to each `ssh` waits until the engine is gone and then ends `ssh` and deletes the folder. That also works when the engine is killed. If both are killed, the next engine cleans up.

**Nothing is asked in the dark, and nothing is trusted silently**

- `ssh` runs without a terminal, in a session of its own, with `BatchMode`, also for jump hosts, and never opens a window. The script above says no to whatever else it asks.
- The rules of the engine come before the user's configuration, so they win: `StrictHostKeyChecking yes`, no forwarding of ports, agents or X11, no `LocalCommand`, no use of keys that only DNS vouches for. They hold for the servers of `ProxyJump` too. They don't hold for an `ssh` that a `ProxyCommand` of the user starts; that one follows the user's configuration alone.
- The configuration of the user can name programs, such as `ProxyCommand` and `Match exec`, and `ssh` runs them. `ssh` refuses such a file when others can write to it, but doesn't look when another file includes it, as here. So the engine asks `ssh` about it separately first.
- `querent connection login <name>` is the way on when a server is unknown, or wants a password, a code or the passphrase of a key. It runs `ssh` in the user's terminal, so Querent never sees what is typed. What `ssh` says goes to its log, because it goes on using that in the background, and the command shows it from there with control characters made visible. That comes a moment after the next question, so then the command says that `ssh` still waits for an answer. Then the engine takes over that `ssh`, and keeps it for 30 minutes after its last use. It isn't possible through `QUERENT_SOCKET`, see "Use from a server".
- A changed key is an error with no way around it in Querent. The user has to remove the old key with `ssh-keygen -R`.
- After the server has refused the user, completion and agents get that answer for ten minutes, because some servers block an address after a few attempts. When the user asks for a session, it is tried again at once.
- Errors tell apart whether the SSH server or the database behind it is the problem.

**What `ssh` gets**

- `HOME`, a fixed `PATH`, and the ssh-agent. Clients name the socket of theirs when they connect. The engine believes only clients that count as the user, takes the newest one that belongs to the user and answers, and tells agents nothing about it. The cost: if so far only agents have used an engine, it knows no ssh-agent. Any `querent` command of the user changes that.
- `connection add`, `edit` and `--stdin` also take the SSH server as `me@server:2222`, and show what they have understood.
- `host` and `user` of `ssh` can't begin with a hyphen and have only letters that mean nothing to `ssh` or a shell, and `--` stands before the host.
- `person`, the program for tests, never uses `~/.ssh`. It reads `config`, `known_hosts` and `key` in the folder `ssh` of its config folder, and an ssh-agent only if its socket is in there.

**What remains**

- Programs of the same user, and root, can connect to `f0` and reach the port of the database. They still need a login for it. In the moment before the control socket is deleted, they can also add a socket for another port that the SSH server reaches. A program that changes the files of the tunnel or `~/.ssh/config` in time can do more, and one that can use the ssh-agent can sign in by itself. Nothing here protects from a program of the same user that sets out to do harm.
- The administrator of the SSH server sees which hosts and ports are used and when, and can send the connection to another machine. The password and the rows are safe from them only with `tls = "verify-full"` (or `verify-ca`), because the encryption of SSH ends at that server. The default, `prefer`, accepts any certificate and also none. Then a notice says that the last part of the way isn't encrypted, unless `host` is a loopback address. The database is then on the SSH server as a rule, but something there can also pass the port on to another machine, for example a tunnel of its own. Querent can't see that and says nothing.
- Somebody on the way sees that there is a connection and how much it carries. They can't take the place of the server as long as its key was right the first time.

## Use from a server

Two ways, and they are for different needs.

1. **An engine on the server.** The server has an SSH key of its own, `querent connection share <name> <its public key>` encrypts the file for it too, and the user copies the file there. Everything works as on the user's computer, and somebody who works there over SSH counts as a person. The password is then on that server: its administrator, and everybody who gets hold of that key, can read it. `unshare` doesn't take back what somebody has copied, so afterwards the password has to change.
2. **The engine of the user's computer, through a forwarded socket.** `ssh -R` brings `engine.sock` to the server and `QUERENT_SOCKET` names it there. No password and no key leaves the computer. Another program on the server can answer at that path in place of the engine, because `ssh -R` doesn't replace a socket that is there already. So with `QUERENT_SOCKET` no command asks for the passphrase or sends it, whatever the other side says about itself, and `connection login` doesn't run what it names. The paths of the configuration, the key and the ssh-agent aren't sent either. What such a program does get are the names of connections, the SQL and, from an editor, the text of its buffers, and it can answer with rows it has made up. Everybody on that side counts as an agent, see below, so they can only read, and only where `agents` allows it. Such an engine isn't started from there and has to run already.

Why everybody behind a relay is an agent, for good: the engine sees `ssh` at the other end of its socket and no process behind it. Whatever the server says about who is there, any program on that server that can open the forwarded socket can say too: an agent that runs there under the same user, and root. A token or a key on the server doesn't help, because the agent can read it. The only sound way would be a question on the user's own computer for each connection or statement, where nothing on the server can answer it. For changes there is this question: `querent request` on the server asks for one, and `querent approve` on the user's own computer decides, see "Approving changes". For reading there is none, so everybody behind a relay sees what `agents` allows, and way 1 is there for everybody who needs more.

## Linux

- It runs with glibc and with musl. A build with musl is one file without libraries, for older distributions. The README says how to make one.
- Most distributions give each user a group of their own and let new files be writable for it (umask 002). Querent takes such files as private, as OpenSSH does there: when the group has the name of the user, is their main group in `/etc/passwd`, no other user has it, and it has no other members in `/etc/group`. The system is asked for the members too, because a directory service such as LDAP can add some. When something is unclear, for example for an account that isn't in the file, the group counts as others, and `chmod go-w` helps. Two cases stay hidden: a user whose main group this is only in the directory, and with a build with musl, which reads only the files, all members from there. On macOS everybody is in the group `staff`, so there it always counts as others.

## Protocol

JSON-RPC 2.0 with the framing of the Language Server Protocol (`Content-Length` headers), so that Neovim's language server client can speak it without extra code. `querent lsp` copies bytes between stdio and the socket and starts the engine if needed.

A connection begins with the usual `initialize`. `initializationOptions` carries `{"client": "editor" | "agent" | "cli", "protocol": 1}`. A missing `client` means `editor`. A missing `protocol` means that the client uses only the Language Server Protocol. `configDir` and `sshKey` are the files that the client would use, see "Engine lifecycle", and `sshAuthSock` is the socket of its ssh-agent, see "SSH tunnels"; they are left out for an engine behind `QUERENT_SOCKET`. The result carries `experimental.querent = {"protocol": 1, "version": "...", "requests": 1}`. `requests` grows with every new request or field, so a client can tell an engine that is too old from its version alone; raise it with each change of this table; a test in `crates/protocol` reminds of it. A protocol mismatch is an error that says to run `querent stop`. `querent/shutdown` therefore works without `initialize`, in every version. All other requests before `initialize` fail with `-32600`.

Requests, all with camelCase fields:

| Method | Parameters | Result |
|---|---|---|
| `querent/status` | | `version`, `pid` (0 for an agent), `uptimeSeconds`, `clients`, `sessions`, `locked`, `requests` as above, `agent` when the client counts as one: the reason, `notes` about the engine for a person, and `windowOpen` while the system asks for a proof, which an agent doesn't learn |
| `querent/unlock` | `passphrase` | |
| `querent/connections` | | `locked` and `connections`: the `name` of each, its `rules` (`kind`, `access`, `agents`, `production`) once unlocked, `agentLogin`, `takesRequests` when agents may ask for changes, `via` for the SSH server on the way (not for agents), or the `problem` with its file |
| `querent/open` | `connection` | `session`, and the `version` of the connection file: a text that changes when somebody edits it |
| `querent/testAgentLogin` | `connection` | `exists`: whether agents have a login of their own. If so, it has worked. Only for the user. |
| `querent/sshLogin` | `connection` | `server`, and `command` with `login`, `program`, `arguments`, `environment` and `folder`: what to run in a terminal to sign in at the SSH server. `command` is null when the tunnel is open already. Only for the user, on the machine of the engine. |
| `querent/sshLoginDone` | `login` | The command has ended well, and the engine takes over. Only for the user. |
| `querent/close` | `session` | |
| `querent/run` | `session`, `sql` (one statement), `maxRows?`, `maxCell?`, `showCell?`, `confirmed?`, `connection?`, `version?`, `needsEscapes?` | see below |
| `querent/endTransaction` | `session`, `how` (`commit` or `rollback`) | As `querent/run`. The engine sends the statement that the database has for it: Redis knows `exec` and `discard`. |
| `querent/rows` | `result`, `offset`, `limit` | `rows` |
| `querent/cell` | `result`, `row`, `column` | `value`: one whole cell |
| `querent/export` | `result`, `format` (`csv`, `json` or `insert`), `offset?`, `limit?`, `withoutHeader?` | `text`, `rows`, and `cut`: how many values lack their end. `insert` needs a `table`, see below. At most 16 MB, more is an error. |
| `querent/release` | `result` | |
| `querent/origin` | `result`, `hold?` | Which table the rows are from and what of them can be changed, see "Changing rows": `table`, `key`, `columns`, each with its `source`, or a `problem`. With `hold`, newer results don't push this one out. Only for the user, as the next two. |
| `querent/changes` | `result`, `changes` | `statements`: what the changes mean, for the user to read, or `problems`; and `notes`, `rules` and `version`. Nothing runs. |
| `querent/save` | `session`, `result`, `changes`, `statements`, `connection`, `version`, `confirmed?` | Runs exactly these statements, all or none. `outcome` is `saved`, `open`, `notSaved` or `unknown`; `problems` with single changes, or an `error`; and a new `result` in place of the old one. |
| `querent/catalog` | `connection`, `refresh?` | the catalog |
| `querent/outline` | `connection`, `refresh?`, `schema?` | The catalog with only the names of tables and views, for a tree. Without `schema`, the database's own schemas come empty. |
| `querent/relation` | `connection`, `schema`, `name` | `relation` as in the catalog, and `select`: a statement that reads all of it |
| `querent/definition` | `connection`, `object` | `sql` |
| `querent/readKey` | `key`, `type` | `text`: the Redis command that reads this key |
| `querent/attach` | `uri`, `connection` | Ties an editor buffer to a connection, for completion and checks. |
| `querent/statementAt` | `uri`, `position` | `range`, `text` and `class` (`read`, `write`, `schema`, `transaction` or `unknown`) of the statement at a position in a buffer, or null |
| `querent/statements` | `connection`, `text`, `position?` or `range?` | `statements` of the text, each as in `querent/statementAt` and with `everyRow` when an `update` or `delete` has no `where` or there is a `truncate`, with `mayCommit` when it could commit the open transaction or a part of it, and with `step` (`begin`, `commit` or `rollback`) when it does that to the transaction; with `parameters` (the `name`, `shared` when the same name in another statement means the same, and `list` when it stands alone in `in (...)`), and with `secret` when it could hold a password; and the `rules` and the `version` of the connection as they are now. A `range` is split as if there was nothing around it. |
| `querent/fill` | `connection`, `statements`: each with its `text` and `values`, what somebody has typed for each parameter, or null | `statements`: for each one the finished `statement` as in `querent/statements`, the `places` of the values in it and of their parameters in the original, counted in characters, `problems`, and `needsEscapes` when a text has two backslashes for one; and `rules` and `version` as above |
| `querent/tableAt` | `uri`, `position` | The `kind`, `schema` and `name` of the table or view whose own name is at a position in a buffer, or null |
| `querent/requestChange` | `connection`, `sql` (one or more statements), `reason` | Only for agents. `outcome`, `message`, `affected` for each statement, `error`, `failed`: which statement, `said`: a word of the user. The answer comes when the user has decided and it has run, or when it won't, see "Approving changes". The notification `querent/changeRuns` says that the user has agreed and it runs. |
| `querent/changeRequests` | `watch?` | `requests`, each with everything that the user has to see and its `state` (`waiting`, `connecting`, `window` or `running`, with `stateSeconds`), `pauseSeconds`, `silenced`, `restingSeconds`: for how long something that was refused can't be asked for again, and the `problem` if this engine can't get a proof. Only for the user, as the next four. With `watch: true`, the notification `querent/changeRequestsChanged` comes whenever the list or a state changes, until `watch: false`. |
| `querent/approveChange` | `request`, and what was on the screen: `connection`, `version`, `statements`, each with its `text` and what it `does` | As `querent/requestChange`, with the whole error and `notices`. An error during a pause has `pauseSeconds` in its data. The notification `querent/engineEnds` says that the engine was told to end and waits only for the window. |
| `querent/refuseChange` | `request`, `message?` | |
| `querent/silenceChanges` | `silent` | Refuses everything that waits and comes, until `silent` is false again. False also lets agents ask again for what was refused. |
| `querent/tryApproval` | | `proven`, `message`. Asks the system once, and nothing runs. |
| `querent/read` | `session`, `sql` | `reading` and `columns`: a statement that reads, for a file, see "Export and import". The session ends with the statement. Only for the user, as the next six. |
| `querent/more` | `reading` | The next `rows` with all of their values, and `done` with the last ones. The database waits until somebody asks. |
| `querent/structure` | `session`, `table` | `structure`: a text that is another one when somebody changes the columns of the table |
| `querent/convert` | `session`, `table`, `exists`, `columns` with `name` and `type`, `rows` | What the columns would store of these values. Nothing in the database changes, whatever the types run. `rows` with `stored`, and `unlimited` for the same without the limits of the type, or a `failure` |
| `querent/import` | `session`, `connection`, `version`, `table`, `columns` with `name` and `type`, `structure?`, `create?`, `confirmed?` | `import`: the transaction has begun |
| `querent/importRows` | `import`, `rows` | `rows` so far, or a `failure` with the `error`, the `row`, the `column`, and what is `left`: `nothing`, `emptyTable`, `something` or `unknown` |
| `querent/importEnd` | `import`, `rows` | Commits, if this many rows have arrived. `rows`, `failure`, `notices` |
| `querent/shutdown` | | `windowOpen`: the engine ends only when the user has closed the window for a proof |

`querent/run` returns `result`, `columns`, `table` when each row is a row of one table or a part of it, the first 200 `rows`, `rowCount`, `truncated`, `affected`, `elapsedMs`, `notices` and `transaction` (`idle`, `open` or `failed`). For a statement that returns no rows, `result` and `columns` are null. The engine keeps up to `maxRows` rows (default 5,000) and at most 64 MB of one result, and hands out the rest through `querent/rows`. It keeps the last 20 results of a session, and at most 256 MB of them, until the session is closed. One answer carries at most about 8 MB of rows, so `rows` can hold fewer than asked for; go on from there until `rowCount`. The answer to `querent/run` can even come without any rows, when a single one is too large for a message: a statement that has run is always reported. Of the notices of one statement the engine keeps 1,000 and at most 1 MB, and the last one then says how many are missing.

`table` is there when all columns are from one table, none of them twice, and the statement uses that table once. It is for copying rows as `insert`. What changes rows, or follows a key, asks `querent/origin`, which knows more.

With `connection` and `version`, `querent/run` runs the statement only if the session belongs to this connection, was opened with this version of its file, and the file still has it. Otherwise the error is `-32006` and nothing has run. An editor sends both with every statement, see "Neovim plugin".

A message has at most 64 MB. A client may have 1,000 requests without an answer, or 128 MB of them, and gets `-32600` for more. The engine prepares at most about 64 MB of answers that a client hasn't read, and waits with the others, also with the next statement of the session. It goes on reading all the while, so that `$/cancelRequest` works. A client that lets even the refusals pile up loses its connection.

`$/cancelRequest` for a running `querent/run` cancels the statement in the database. The request then ends with `-32001` and the kind `cancelled`, not with `-32800`: Neovim silently drops an answer with that code, and the plugin would never learn that the statement is over.

Requests of one client run side by side, so completion works while a statement runs. Only `querent/run` and `querent/close` for the same session wait for each other, in the order they came. A notification takes effect before anything that was sent after it.

While the SSH key is locked, requests that need a connection file fail with `-32002`. `querent unlock` asks for the passphrase in the terminal and sends `querent/unlock`, the only message that ever carries a secret. Other terminal commands do the same and then try again. The plugin opens `querent unlock` in a small terminal window, because a passphrase typed into Neovim itself could end up in the log of its language server client. Agents can't unlock; their tools say that the user has to.

Error codes, next to the standard ones: `-32001` database error, with the `core` error as data. For `querent/run`, the data also has `transaction`, and `notices` if there were any. `-32002` locked. `-32003` refused by a rule. `-32004` needs confirmation. `-32005` no such connection, session or result, also for a session that has lost its connection. `-32006` the session isn't the one that the client means, see above. `-32800` cancelled.

A cell is `null`, a string, or `{"cut": "first part", "length": 123456}` when it was longer than the cell limit (`maxCell`, default 10,000 characters). `length` counts characters too. With `showCell`, all answers with rows are cut at that length, but the engine keeps the values up to `maxCell` for `querent/cell` and `querent/export`. So an editor can keep whole values without reading megabytes for a table on its screen.

## Drivers

```rust
#[async_trait]
pub trait Driver: Send + Sync {
    fn kind(&self) -> DatabaseKind;
    async fn connect(&self, profile: &Profile, purpose: Purpose) -> Result<Box<dyn Session>, Error>;
}

/// One connection to a database.
#[async_trait]
pub trait Session: Send {
    /// Runs one statement and sends its output in batches.
    async fn run(&mut self, statement: &str, limits: Limits, output: mpsc::Sender<Output>)
        -> Result<Summary, Error>;
    /// Stops the running statement from another task.
    fn canceler(&self) -> Arc<dyn Cancel>;
    fn transaction(&self) -> TransactionState;
    /// The connection is unusable.
    fn is_lost(&self) -> bool;
    async fn catalog(&mut self) -> Result<Catalog, Error>;
    async fn definition(&mut self, object: &ObjectPath) -> Result<String, Error>;
    /// From here on, values are written without loss, whatever the settings of the session were.
    async fn for_files(&mut self) -> Result<(), Error>;
    /// The columns of a table as a text to compare. With `lock`, nobody can change them until the
    /// open transaction ends, where the database has such a lock.
    async fn structure(&mut self, target: &LoadTarget, lock: bool) -> Result<String, Error>;
    /// What the columns of a table would make of these values.
    async fn convert(&mut self, target: &LoadTarget, exists: bool, rows: &[LoadRow])
        -> Result<Vec<Vec<Option<Converted>>>, LoadError>;
    /// Writes many rows into a table, in the open transaction.
    async fn load(&mut self, target: &LoadTarget, rows: &[LoadRow]) -> Result<u64, LoadError>;
    /// Rolls back and disconnects.
    async fn close(self: Box<Self>);
}

#[async_trait]
pub trait Cancel: Send + Sync {
    async fn cancel(&self) -> Result<(), Error>;
}

pub struct Limits { rows: usize, cell: usize, time: Option<Duration>, may_write: bool }
pub struct Summary { affected: Option<u64>, truncated: bool }
pub enum Purpose { User, Agent }
pub enum Output { Columns(Vec<Column>), Rows(Vec<Row>), Notice(Notice) }
```

Rules for every driver:

1. `run` gets exactly one statement and must refuse more than one, also when the text hides the second one.
2. Rows go out in batches through the bounded channel. A driver never collects the whole result.
3. At `limits.rows` the driver stops sending. With `limits.may_write` it lets the statement finish and drops the extra rows, because cancelling would undo the write. Otherwise it cancels the rest, but never in a way that makes the user's open transaction fail. Drivers don't look at the SQL for this: the engine asks `querent-sql`, where an unknown statement counts as a write, and says false for sessions that can't write anyway. A closed channel means the same as reaching the limit: the engine closes it when a result is over 64 MB.
4. A cancelled or timed out statement leaves the session usable, or marks it as lost. The driver enforces `limits.time`. The engine repeats a request to cancel until `run` returns, because the first one can arrive before the statement does. It starts nothing else on the session before the last request is through.
5. Values are text, written the way the database's own command line client writes them. NULL is not a text. `Cell::text` cuts a value at `limits.cell`. Columns carry the type name of the database, a `ValueKind` for alignment and color, and the table column they come from when the database tells.
6. Errors carry the code, message, detail and hint of the database, and the position as a character offset into the statement, counted from 0. The kinds `tunnel`, `unreachable`, `authentication`, `tls` and `noDatabase` are only for `connect`, where the engine explains them in its own words. A function in the database can fail with any code and text, so the engine turns these kinds into `statement` when they come from a session.
7. With `Purpose::Agent` the database itself must prevent writes, not a check of the SQL text. Each statement runs in a read-only transaction that is always rolled back, with a time limit. An agent never shares a session with the user. Where a login has rights that such a transaction doesn't stop, `run` refuses with `profile`, says why, and shows how to create a login that can only read. The catalog and definitions still load.
8. The driver's own queries can't be made to run code that another user of the database has planted, for example through the search path.
9. A driver that connects to `profile.tunnel_socket` says so with `knows_tunnels`. The engine refuses `ssh` for all others, so that a driver that has forgotten it can't connect from here. With `profile.tunnel_socket` the driver connects to this Unix socket instead of to `host` and `port`, also for the second connection of a request to cancel. Everything else stays: TLS as `tls` says, because the tunnel ends before the database does, certificates checked against `host`, and `host` and `port` in messages. It never looks up `host`, which only the machine at the end of the tunnel may know. A profile with `ssh` but without `tunnel_socket` is refused, because a direct connection could send the password somewhere else.
10. A driver for a server turns on keepalive with `querent_tls::keep_alive`: after 30 seconds of silence the system asks for a sign of life, and gives up after three questions without an answer. A driver whose database certainly undoes a failed schema change says so with `keeps_failed_schema_changes`.

### PostgreSQL

- The driver speaks the protocol itself, with the messages and the password exchange of the `postgres-protocol` crate. `tokio-postgres` hides the transaction state and the tag of a finished command, and has no text results together with their types.
- The server parses each statement on its own before it runs, and refuses a text with several. Nothing of the caller is ever sent as a simple query, which could hold more than one. Only unnamed statements are used, so PgBouncer works in transaction mode.
- A read in the user's open transaction gets its rows in portions, so that it can end at the limit without an error. Everywhere else the rest is cancelled.
- `commit` in a failed transaction rolls back, and the server reports that as a success. The driver makes it an error.
- `copy ... from stdin` and `copy ... to stdout` are refused as `unsupported`.
- The driver's own queries run with the rights of whoever is signed in, so they must not find a function, operator or type that somebody else has put into the search path. Queries for the catalog and for definitions only run after `set local search_path = pg_catalog, pg_temp`; `Wire::query` refuses to run them otherwise. The few that depend on the user's path, for example to write types as `psql` does, are all in `names.rs` and name the schema of everything, also of operators. A test plants doubles of all functions, operators and types of the server.
- Types in the catalog are written as `psql` shows them in this session. In defaults, checks and other expressions, everything has its schema that isn't part of the server.
- A user who may not read one of the server's own tables gets the rest of the catalog. What is left out is in `missing` of the catalog, and in a notice with the next statement on that session.
- Texts are UTF-8. When a statement changes `client_encoding`, as old dump files do, the driver sets it back at once and says so in a notice. If that fails, the session is lost.
- Notifications that arrive between two statements come with the next one.
- `prefer` and `require` accept any certificate, as in `psql`. `verify-ca`, `verify-full`, and `require` with a `ca-file` also accept a certificate that signed itself and is in the `ca-file`, version 1 certificates, and a host that is only in the common name. Unlike `psql`, they refuse signatures with SHA-1 and RSA keys under 2048 bits, version 1 certificates that somebody other than a trusted certificate itself has signed, and a certificate in the `ca-file` that is neither an authority nor signed by itself. The message names the reason.
- When `prefer` ends up without encryption, the user gets a notice with the first statement, except on loopback addresses and Unix sockets. It goes on without TLS only if the server refused before it asked for the password.
- Over TLS the password exchange is tied to the certificate (`SCRAM-SHA-256-PLUS`) when the server offers that. Passwords with more than 100,000 rounds of hashing (`scram_iterations`) are refused as `unsupported`.
- Definitions leave out owners, privileges, security labels, tablespaces, access methods of tables, publications, what an extension owns, and identity sequences that are logged differently from their table. Everything else in the tests is the same as in the output of `pg_dump`.

Each statement of an agent runs as `begin transaction read only`, a query, the statement, `rollback`, `discard all`. The query matters: after it, nothing can make the transaction read-write again. It also looks for the rights that a read-only transaction doesn't stop, and nothing runs if the login is a superuser, has `REPLICATION`, or is a member of `pg_execute_server_program`, `pg_write_server_files` or `pg_read_server_files`, also through other roles. Agents then need a login of their own, which goes into `[agent-login]` of the connection:

```sql
create role querent_agent login password '...';
grant pg_read_all_data to querent_agent;  -- before version 14: usage on schemas and select on tables
```

A second time limit in the server ends the statement if the engine dies. A `do` block can catch that, and also requests to cancel, and go on. So the server looks every two seconds whether the agent is still connected (`client_connection_check_interval`), and the engine closes the connection of a statement that doesn't react to cancelling. Version 13 can't look, nor can servers on Windows, or version 14 outside of Linux. There, such a block runs until somebody ends it with `pg_terminate_backend`. The block can also turn the check off by itself.

With `access = "read-only"`, a statement of the user outside of a transaction runs in the same way, but without the check of the login, and ends with `commit`, so that `set` lasts. Transactions of the user are made read-only again before each statement.

What an agent can still do, because a rollback doesn't undo it or it isn't a write for PostgreSQL:

- End or cancel other sessions of the same database user, also the user's own if there is no login for agents.
- Lock tables that it could write to, and take advisory locks, until its statement ends.
- Write to the WAL with `pg_logical_emit_message(false, ...)`, which reaches those who read the changes of the database.
- Run `analyze`, which changes the statistics of its own tables for good, and `reindex` or `cluster`, which lock them. The driver refuses them by their first word, and also `vacuum`, `checkpoint` and `load`. That prevents accidents only, because `do` can run most of them.
- Leave something in its own session that `discard all` doesn't reset: libraries from `load`, named connections of `dblink`, the seed of `random()`. It reaches only later statements of agents, as every session of an agent belongs to one.
- Write through `dblink`, where that is installed and the agent knows a password or has a user mapping. What a foreign table does on the other server depends on its wrapper; `postgres_fdw` rolls back there too.
- Whatever functions were written for that are in other languages than SQL and PL/pgSQL, or that run with the rights of their owner (`security definer`). Such a function of a superuser can also write files and run programs.

So the login of agents should only be able to read. That also keeps them away from the user's sessions.

### MySQL and MariaDB

`crates/mysql` serves both, for MySQL 8 and MariaDB 10.4 or later. MySQL 9 is out of scope: nothing has been tried with it. The kind is `mysql` for both.

- The driver speaks the protocol itself. `mysql_async` always tells the server that a text may hold several statements and that it may ask for files of this computer. The driver says neither, so the server refuses a second statement, and a server that asks for a file all the same gets nothing and loses the connection. `call` needs the flag for several results. Only the first one is shown, with a notice about the others.
- What a server sends is limited: the greeting, the sign-in and the description of a column to 64 KB, the answer to a query of the driver to 128 MB. A row of a statement over 32 MB is taken apart while it arrives, and only the beginnings of its values are kept, so it is cut like any long value.
- Values are the text that the server sends, which is what `mysql` prints. Columns of bytes, `bit` and geometry are hexadecimal, as with `mysql --binary-as-hex`.
- A MySQL database is a schema. `database` of the profile may be left out. A `host` that begins with `/` is a Unix socket; `localhost` is TCP, unlike in `mysql`.
- With `ssh`, the driver connects to the socket of the tunnel, also to cancel, and treats it like TCP to another machine, not like a local socket: `tls` applies, the password goes in clear text only inside TLS, and the notice about missing encryption names the way behind the SSH server, unless `host` is a loopback address.
- `prefer`, `require`, `verify-ca` and `verify-full` mean what they mean for PostgreSQL, checked by the same code. The certificate that MySQL makes for itself names no host, so it passes `verify-ca` with its `ca-file` and not `verify-full`.
- Sign-in works with `caching_sha2_password` and `mysql_native_password`. A server that asks for any other way gets nothing. Until it remembers a password, `caching_sha2_password` needs the password itself. It only goes over TLS or a local Unix socket: the other way, asking the server for its public key, would let somebody in between send their own. With `prefer` and `require` nobody checks who is at the other end of the TLS, so somebody in between can get the password, as with `mysql`. `verify-ca` and `verify-full` prevent that.
- A request to cancel is `kill query` from a second connection, which signs in again. The server forgets the mark with the next command, so it can't hit a later statement, as long as none goes out while a request is on its way. So a request goes on when whoever made it stops waiting, and the session sends nothing until it has ended. If the server has a `kill` that it doesn't answer within 15 seconds, the connection is given up. An interrupted `sleep` ends as if nothing had happened, so a statement that was asked to stop and may not write is reported as cancelled. One that may write gets a warning instead, because an error would say that nothing was written.
- At the limit of rows a read is stopped the same way, after up to 2,000 more rows have been read and thrown away, or 100 ms after the first of them. The server sends rows on when it has some kilobytes of them, so of a slow statement with few small rows the driver sees nothing until it ends. If the time limit stops it and more rows than the limit arrive then, that is a result and no timeout. In an open transaction this undoes nothing: an interrupted statement is rolled back alone.
- An error says nothing about the transaction, so the driver asks with a ping afterwards. There is no failed state.
- A statement that leaves another character set behind, such as `set names latin1`, is undone with a warning. The server would convert the text of later statements to it, so the driver asks for the character sets after every statement that isn't a plain read or write. After those it only asks when the server reports a change of the session, which a function can cause, because asking changes what `row_count()` returns.
- A syntax error only quotes what follows it. The position is found from that.
- A function chooses the number of its errors with `signal`. So the kind of an error of a statement is `statement`, or `read-only` for the numbers of a read-only server. `cancelled` and `timeout` need that the driver has asked for the stop or that its own time limit has run out, and the kinds of rule 6 are only given while connecting.
- The catalog comes from `information_schema`. Without the `trigger` right there are no triggers in it, and without rights on routines no functions and procedures; `missing` says so. Definitions come from `show create`. An index is shown as the `alter table` that adds it.

A read-only transaction of these servers is easy to leave: a procedure can `start transaction read write`, `set session transaction read write; commit` inside of one does the same, MariaDB runs whole blocks and `set statement ... for` as one statement, and `create` commits first. So **agents only run statements with a login that can do nothing but read**: `usage`, `select`, `show view`, `show databases` and `show_routine`. Every other privilege, on any object, also through a role or `public`, and the right to pass one on, refuses the login. A list of what is allowed, because there are dozens of rights and more with every version. The usual user of an application has too many, and agents need a login of their own:

```sql
create user 'querent_agent'@'%' identified by '...';
grant select, show view on your_database.* to 'querent_agent'@'%';
```

The rights are read before every statement, with all roles switched on. A line of `show grants` that isn't understood in all its parts refuses the login. Around these queries, and those for the catalog and definitions, the driver sets `sql_mode`, `sql_quote_show_create` and `sql_select_limit` to what it expects, because they change what the server writes, and then puts them back. The statement runs after `set session transaction read only` and `start transaction read only`, with `max_execution_time` (MariaDB: `max_statement_time`) as a second limit, and then the connection is reset, which rolls back and releases locks, variables, temporary tables and prepared statements. As a second line, agents can only run what a read-only connection runs, described below.

What an agent can still do:

- End other sessions of its own database user with `kill`, also the user's if there is no login of their own for agents. The driver refuses it by its first word, which prevents accidents only.
- Take named locks and keep a query busy until its time is up. MySQL only applies `max_execution_time` to `select`, so if the engine dies, anything else goes on until the server notices.
- Use rights that `show grants` doesn't list, such as those that old installations give everybody on databases named `test`. The read-only transaction still holds there.
- Whatever a loadable function does that the administrator has installed, such as one that runs programs. No right controls who may call it.
- Whatever a view or function does that runs with the rights of whoever made it. `sql security definer` is the default for both. A login that may only `select` can so change a setting of the server or write a file on it, if the maker could and somebody has made such an object.
- Read all that `select` covers, which includes what other users run if it has `select` on `performance_schema` or `*.*`, and password hashes with `select` on `mysql`.

With `access = "read-only"` the user's statements also run in a read-only transaction, which is committed. Since that doesn't hold what can leave it, only statements that are known to stay in it run there: those that begin with `select`, `show`, `explain` and a few other words, and of `begin`, `start` and `set` only the forms that are known. So `call`, `prepare`, MariaDB's blocks and `set statement` don't run, and `set` changes the session alone, not `global` or `persist` settings, passwords or default roles. The driver reads these parts of a statement strictly: a comment that the server may run (`/*!`), a character that may be a blank in some character set, or a backslash in quotes refuses it. A read-write transaction that shows up all the same is rolled back. It is no protection against a login with the `file` right, which can still write files of the server with `select ... into outfile`, and it doesn't stop what `kill` or `flush` do. For that, the login itself has to be limited. A `select` from a view or function that runs with the rights of its maker does whatever that does. Neither the read-only transaction nor the question on production connections stops it, because by its text it only reads.

### Oracle

**The protocol.** The driver speaks it itself and needs no client libraries. What it knows comes mostly from Oracle's own crate `oracledb` (see `THIRD_PARTY.md`), which didn't fit as a dependency: version 26.0.0-beta.7 can't cancel a statement, blocks its thread, panics on unexpected data, loses the zone of a `timestamp with time zone`, and hides whether a transaction is open. The other crates need Oracle's client libraries, or are much younger. Everything that a server sends is checked: a message has at most 64 KB before the login and 256 MB after it, and what the driver collects at once at most 512 MB. The oldest version that it speaks to is 12.1. The tests run with 26ai; nothing older was tried yet.

**Connecting.** `database` is the name of a service. An old SID goes into `options.sid`, the only option there is. TLS begins with the first byte, so there is no asking whether the server has it. With `prefer` the driver tries without TLS first and takes TLS when the port speaks nothing else; the usual port for it is 2484. A listener may send the client on to another address, whose certificate is then checked against the name that the listener has given. Through an SSH tunnel that can't work, because it only leads to the listener. The error names the other address, which then goes into the connection. A tunnel is an open network, as for the other drivers.

The password never travels as such, and the server has to prove that it knows it. But whoever answers instead of the server, or reads along without TLS, can afterwards try passwords on what they got, as fast as their computers allow. So `verify-full` matters here too. Without TLS, somebody in between can also claim that the server has only the old verifier of version 11, which is much cheaper to guess. This is accepted, because the server alone knows which verifiers a login has. It holds for every login, also those that have a newer one.

**One statement.** The server itself takes only one at a time. The driver cuts off a `;` at the end of SQL, keeps it in PL/SQL, and lets a `/` alone in its line end both. When `create` compiles with errors, `run` fails with the first of them and its place, although the object exists then, as the server has it. A module in JavaScript (`create mle module`) goes on until a `/` in the last line. Errors have a position only in the first 32,767 bytes, because the server sends none for later ones. `exec` and `set serveroutput` belong to SQL*Plus and get an error with advice. What `dbms_output` prints comes as notices with the severity `OUTPUT`. `explain plan for` shows the plan as its result. Results from `dbms_sql.return_result` aren't supported and fail.

**Transactions.** Oracle has no autocommit, but Querent works like the other databases: a statement is committed right after it. A transaction of the user begins with `set transaction`, `savepoint` or `lock table`. Whether it is still open is what the server says after each statement, because the words don't tell: `create table` commits, also when it fails, `create private temporary table` doesn't, a block can, and a `commit` that fails because of a deferred constraint has rolled back. So the locks of a `select ... for update` outside of a transaction are gone at once, and a private temporary table that isn't made with `on commit preserve definition` is too.

Oracle calls functions without parentheses. A column without its table in front of it, such as `doc` in `json_table(doc, ...)`, can therefore be a call, and the statement doesn't certainly read. The question on a production database and the refusal for agents name it and say that `t.doc` helps.

**The end of an answer.** From version 23 on, the server marks it, with a flag or with a packet whose first byte is a message of its own. That byte only counts when no message waits for its rest. A value that is cut between two packets can go on with any byte, and an answer that seemed to end there left the rest of it for the next request.

**Cancelling.** A request to cancel goes over the same connection, between two packets. The server looks for it while it computes and ends the statement within milliseconds, and the session goes on. It doesn't look while it waits for a lock or in `dbms_session.sleep`. For these there is an urgent byte of TCP, which the driver uses when the server listens for it and has confirmed at the login that such a byte arrives. It doesn't with `DISABLE_OOB=ON` in its `sqlnet.ora`, as in the image for the tests, nor do older versions, which confirm nothing. Over TLS there is no such byte. Some port forwarding stops forever at such a byte, that of Docker for example. When there is no answer within 2 seconds, the login begins again without it, the engine remembers the address for 10 minutes, and a notice says that waiting statements can't be cancelled there. An SSH tunnel doesn't carry such bytes either. Without them, a statement that only waits ends by itself, or its connection is given up after 30 seconds. With them, the server can cancel a request after it has done all of it: `set transaction read only` fails and the transaction has begun all the same. So after an error, too, only the status that comes with the answer tells whether a transaction is open, and the driver rolls back one that it didn't want. A request that is cancelled right after it was sent can also leave a cursor open there, whose number nobody learns. After a few hundred of them in one session the server answers ORA-01000, and the error says that a new session helps. `alter system cancel sql` would need a right that few have.

- What a cancelled statement has changed is undone. The commit is a request of its own after the statement, when nothing can be cancelled any more. If it went along with the statement, which would save a round trip, a request to cancel could arrive after the commit and before the answer, and whoever runs the statement again would have its rows twice.
- A request to cancel can come too late for one of the driver's own questions. The server then drops whatever comes next. So the driver sends something next that doesn't matter.
- What a block, or `drop user ... cascade`, had committed until then stays, and the error says so.
- The server sends rows in portions and only when a portion is complete. So the driver asks for exactly as many as wanted, and then for one more only to see whether there is one. If that takes longer than half a second, the statement is cancelled and the result counts as cut.
- When the engine dies, the server ends the statement within seconds, except while it only waits.

**Error kinds.** PL/SQL can `raise` every number and text of the server. So a number says nothing by itself: `cancelled` needs a request to cancel, `readOnly` a session that only reads, and before the driver takes a session for lost it asks the server for a sign of life.

**Values.** They look like in SQL*Plus with these differences: numbers have all their digits and a zero in front (`0.5`), and dates and times have one fixed format, whatever the `nls` settings say. `timestamp with time zone` shows the offset, and the region if it has one. Objects and collections are written as SQL*Plus does, cursors inside of rows as `{<A=1,B=x>}` with at most 100 rows, and what can't be read as its type in parentheses, such as `(ANYDATA)`. Large values are read only as far as `limits.cell` goes. The server counts characters outside of the basic plane twice, so the length of a cut text can be too large by those that weren't read. An object shows its own type, which can be one under that of the column. An empty text is NULL, because it is for Oracle. The server doesn't say from which table a column comes, so `source` is always empty, see "Changing rows".

**Catalog.** It comes from the views `all_*` with a fixed number of queries, so everybody sees what they may see. These views are large queries themselves, and one that joined four of them took the server half a minute for a handful of tables. So each query asks one kind of view, and the driver puts the answers together. Schemas that Oracle has brought along are left out, unless one is the current schema. A package is a type with the comment `a package`, and its members are routines with `package`, because a call names both. A synonym is a copy of what it stands for, with a comment that says so; public ones are in the schema `PUBLIC`.

**Definitions** come from `dbms_metadata`, without storage. It needs to write, so it doesn't work for agents, for read-only users, and for objects of others without the role `select_catalog_role`. Then the driver puts the definition together from the catalog, and a comment in its first line says so. Partitions, `deferrable` and descending indexes are missing there.

**Planted names.** In PL/SQL even `sys.dbms_output` is looked up in the current schema first, where a package can have the name `SYS`. So the current schema is `SYS` for all statements of the driver itself, and goes back to that of the user with the next statement. When the user's current schema has been dropped, the session goes back to that of the login and says so.

**Agents and `read-only`.** `set transaction read only` stops only DML: `create table` commits it and runs, and PL/SQL opens a transaction next to it. Since version 23, `alter session set read_only = true` stops these too, but PL/SQL can switch it off, and it doesn't stop sequences, jobs, pipes, files and the network. So several things come together:

1. Agents and connections with `access = "read-only"` only run queries and `explain plan for`. Refused are PL/SQL, also inside of `with`, and links to other databases (`@`). A read-only connection of the user also takes `alter session`, `set transaction read only`, `commit` and `rollback`.
2. This looks at words, so it reads them as the server does: the characters 0, 9 to 13, 32 and U+3000 are spaces, only a line feed ends a `--` comment, and any other character outside of quotes that isn't known is refused. A database that doesn't store Unicode could replace a character with one that means something. There, the driver first lets the server send such characters back, and refuses the statement if they have changed.
3. Each query runs in a read-only transaction that is rolled back, in a read-only session where there is one.
4. For agents, the login must have no right to change anything. The driver looks at its system privileges, its roles, its rights on objects, also those that everybody has (`public`) on objects that aren't Oracle's own, its own objects, and the hosts it may connect to, again every minute. Otherwise `run` refuses with `profile`, names the first right it has found, and shows this:

```sql
create user querent_agent identified by "..." read only;  -- `read only` since version 23
grant create session to querent_agent;
grant read any table on schema app to querent_agent;      -- before 23: grant read on each table
```

A user who was created as `read only` can't write whatever rights it has, and no code can switch that off. So it may own tables and have rights to change some, but no sequences, links or jobs. **This is the login to use wherever the version allows it.** Its rights are the protection; the check of the words is there for what they don't cover.

What an agent can still do:

- Write through code that others have put behind something it may read. A view can call a function, which then runs with the rights of its owner. The driver can't see that. Before version 23, such a function can write in a transaction of its own (`pragma autonomous_transaction`). Since 23 the read-only session stops this, unless the function itself switches it off. With a `read only` user, nothing in the database can be written this way.
- In every version, such a function can use up numbers of a sequence, write files, send mail, start jobs or wait, as far as its owner may.
- Read everything that `public` may read, which is a lot in Oracle, such as the names of all users.
- Reach another database through a view or synonym over a link, with the rights of the link. The other side doesn't know that the session is read-only.
- Keep the server busy up to its time limit. A query can use much temporary space and many processors; a profile of the resource manager limits that.
- Leave values in packages of its own session. Every session of an agent belongs to one client.

### SQLite

- SQLite is built into the program. Each session has a thread of its own that owns the connection, because every call blocks. A panic on that thread loses the connection, not the engine. A stack overflow would end the engine, and SQLite calls itself once per level of patterns, expressions, views and triggers. So the thread has a stack of 128 MB, of which memory is only used as far as a statement goes, and SQLite's own limits stay at their defaults (agents have a shorter limit for patterns). They don't bound generated columns that use each other, so nothing runs on a database that has a table with generated columns and a definition of more than 100,000 bytes. `create table` compiles them at once, so a statement that creates or changes a table has the same limit.
- `database` is the path of the file, absolute or beginning with `~/`. A missing file is an error. The option `create = "true"` lets the user's own session make it, and `foreign-keys = "true"` enforces foreign keys. Options `attach.<name> = "<path>"` attach further files, which are schemas of the catalog, also for agents. There are no other options.
- The text is split before SQLite prepares anything, because it carries out some pragmas while it prepares them. A statement with parameters is refused.
- Values are written as `sqlite3` writes them, blobs as `X'0AFF'`. A column without a declared type gets the type of its first value. Texts that aren't UTF-8 are shown with U+FFFD and a notice.
- Foreign keys are not enforced, as in `sqlite3`, unless the option or `pragma foreign_keys` says so. Enforced, `drop table` first deletes the rows, so the usual way to rebuild a table would silently delete the rows that point to it with `on delete cascade`.
- Only SQLite opens a database file, never Querent's own code in the engine, not even to look at its header. On POSIX, closing any descriptor of a file drops the locks that the process holds on it, so other sessions would lose theirs and another program could destroy the database.
- Some errors, and cancelling a write, make SQLite roll back the whole transaction. The error says so.
- A statement waits up to 5 seconds for another program that is writing, then fails with "the database is locked". Cancelling and the time limit end the wait.
- Files can come from anywhere, so every session turns on the defensive mode, turns off `trusted_schema` and the two-argument `fts3_tokenizer`, checks cell sizes, maps no memory, and loads no extensions. All sessions together may use 1 GB of memory.
- The driver's own queries are pragmas and reads of `sqlite_schema`. It uses no table functions such as `pragma_table_info`, whose names a view in the file could take.
- A database in WAL mode needs its `-wal` and `-shm` files also for reading. If they aren't there and the folder can't be written to, the file can't be opened, and the error says why. When the folder can be written to, reading makes them, also for agents.
- With `access = "read-only"` the file is opened for reading only, and statements that SQLite doesn't call read-only are refused, `vacuum into` among them.

An agent's session opens the file for reading only, also the attached ones, and each statement runs in a transaction that is rolled back. An authorizer refuses everything that isn't `select`, reading a column, calling a function (not `load_extension` or `fts3_tokenizer`) or one of the pragmas that only report. So there is no `attach`, no temporary table, no `begin` and no pragma with a value. No further database can be attached at all, which also stops `vacuum into`. One exception: `rtree` prepares statements that write to its own tables as soon as it is used. They are allowed to be prepared and can't run, because the file is open for reading and the defensive mode keeps everybody but the module away from these tables. Texts and blobs are limited to 64 MB, and what a statement sorts or keeps aside stays in memory, under the limit of 1 GB, so that it can't fill the disk.

What an agent can still do:

- Read the whole file, and the paths of the files through `pragma database_list`.
- Keep the file busy with a long read until the time limit, which makes writers wait in the rollback journal mode.
- Use memory up to the limit and a processor until its statement ends. The limit is shared, so the user's statements can fail for lack of memory meanwhile. A single step that takes very long, such as a huge function, ends only when it is done.
- A new virtual table that another program creates while an agent is connected may be refused until the next connection, if its module prepares writes.

### Redis

- With `ssh`, the driver connects to the socket of the tunnel, also to wake a command, and treats it like another machine: `tls` applies, `prefer` sends its `ping`, and the notice about missing encryption names the way behind the SSH server, unless `host` is a loopback address. SQLite refuses `ssh`, because it would open a file of this computer instead of one behind the tunnel.
- "Cancelled" means that nothing happened. Once the answer of a command that may write has begun, the command has run: the session keeps its rows, up to the row limit, and says so in a notice. Without an answer, the error says that it may have run.
- The session signs in as the user that the profile names, also without a password, which works where the server needs none. It never signs in as `default` in that user's place.
- The driver speaks the protocol itself (version 3, or 2 with servers before 6). So it keeps only the beginning of a long string and handles one element of a long list at a time, whatever the size of an answer.
- A statement is one command on one line, with the quotes and escapes of `redis-cli`. Lines that begin with `#` are comments. A semicolon is part of an argument. The arguments go to the server one by one, so a text can't hide a second command.
- An answer becomes a table: one column, or two for hashes, sorted sets with scores and other pairs. A `scan` shows what it found and says the next cursor in a notice. Lists inside of lists are written like `["a", [1, null]]`. What isn't plain text is shown in quotes with escapes, as `redis-cli` does.
- `database` is the number of the database, 0 by default. There are no options.
- Redis has no way to ask for TLS on a port. So `prefer`, the default, first sends a `ping` in the clear, which tells nothing: an answer of Redis means that this port has no TLS, and the user gets a notice unless the server is on this computer. Otherwise it connects with TLS and accepts any certificate. An error in answer to the `ping`, other than one that asks to sign in, is why there is no connection. So `prefer` protects against nobody in between: whoever answers that `ping` in plain text gets the password, as with `prefer` for the other databases. For any server beyond this computer use `verify-full`. `require`, `verify-ca` and `verify-full` mean the same as for PostgreSQL, through `querent-tls`.
- `subscribe`, `monitor`, `sync` and the like never end, and `hello`, `auth`, `reset`, `quit` and `client reply` would change the connection behind the driver's back. Nobody can run them.
- A cancelled or late command that waits for data is woken with `client unblock` from a second connection. Any other one gets 2 seconds to end. Then its connection is dropped, and the error says that the command may still take effect.
- `multi` shows as an open transaction, and as a failed one after a command that the server didn't take.
- The catalog can't list all keys. For each database it shows groups of keys by what stands before the first colon, from at most 10,000 keys that `scan` gives, with estimated numbers and marked as a sample. `keys *` is never used. Agents see the groups of the database of the connection only, because they can't `select` another. The beginnings of key names are what `agents = "schema"` shows, which can name customers.
- `querent-sql` doesn't ask a server. It tells what a command does from a table of its own, and counts everything it doesn't know as a write. This decides about confirmations on production databases and about limits, not about what agents may run.

Redis has no read-only transactions, so for agents the rule "the database itself prevents writes" can't be kept by the driver alone. It asks the server with `command info` what it knows about each command and lets only those run that are flagged `readonly` and neither `write`, `admin`, `blocking` nor `pubsub`. Of these it also refuses `pfcount` (writes its cache into the key), `touch`, `sort`, `lcs` (very expensive), scripts, `xread block`, more than 10,000 repeated members from `srandmember` and the like, and `keys` in a database with more than 10,000 keys. A user with `access = "read-only"` may run the `readonly` ones and a few that change no data, such as `ping`, `select` and `multi`.

A login that may not ask `command info` could run nothing, so for agents and read-only connections connecting fails, and `connection test` says so. The login of agents should be one that the server limits too. This is what agents and the catalog need:

```
ACL SETUSER querent_agent on >a-long-password ~* resetchannels -@all +@read -keys +select +ping +info +command|info +client|no-touch
```

What an agent can still do:

- Make the server work: `smembers`, `zunion` or `scan` with a large count on huge values, until the command ends by itself. A time limit drops the connection, not the work.
- Change what is counted for eviction, where `client no-touch` doesn't exist, and remove keys that have expired, by reading them.
- Run the `readonly` commands of modules, which are trusted as the server flags them.
- With a login that may write: nothing more through Querent, but the login is only as safe as these rules.

## Catalog

The catalog describes the objects of a database: schemas with relations (tables, views and so on), their columns, keys, indexes, checks and triggers, plus routines, types and sequences. Names are stored exactly as the database stores them, without quotes. Quoting is the job of `querent-sql`. A driver loads the catalog with a fixed number of queries, whatever the number of tables. The default schemas include those that the database searches without being told, such as `pg_catalog`, which PostgreSQL searches first. The first one is therefore not always where a new table goes.

The engine loads catalogs and definitions over a session of its own, so they also work while the user's session is busy or its transaction has failed. It remembers the catalog of each connection, separately for the user and for agents, who may sign in as somebody else. `missing` in a catalog names the kinds of objects that the database user may not read about; whoever shows a catalog should say so. It loads the catalog again when a client asks for a fresh one, when the profile has changed, when an agent asks and it is older than 5 minutes, or after a statement that `querent-sql` classifies as changing the schema, once its transaction has ended.

Only one load per connection runs at a time, and everybody who waits for it shares its result, also an error. A failure answers further requests for ten seconds, a wrong password for ten minutes, because completion asks with every key and many servers lock an account after a few failed attempts. Asking for a fresh catalog, a changed profile or a session that opens successfully ends this. A refusal of agents is remembered with their login instead, see below. A load that has begun goes on when its client loses patience; one that waits for its turn doesn't.

## Changing rows

An editor changes rows of a result as text, and the engine turns that into statements. `origin.rs`, `literal.rs` and `change.rs` in `querent-sql` do the thinking, `save.rs` in the engine runs it. The rule for all of it: no change may reach a row other than the one on the screen, and where that isn't certain, nothing can be changed and the user learns why. This is only for the user. Agents and `querent run` know nothing of it.

**Where a value comes from.** `querent/origin` says it once for all databases and for everything that needs it: changing, sorting, filtering, and following a key.

- PostgreSQL, MySQL and SQLite name the table column of a value. None says which use of the table it is: in `emp a join emp b`, `a.id` and `b.name` look like one row. SQLite also names a column for `(select name from t)` and for the rows of a `union`, and MySQL and MariaDB name the alias of a subquery, or of a table in it, as if that was a table. So the statement has to agree: the parser follows `from` through subqueries and `with` to the tables, and each table that counts has to be used exactly once. `union` and the like, and whatever the parser doesn't understand, refuse everything. For SQLite and MySQL, what the statement says about each single column has to be the same too; where MariaDB names only an alias, the statement tells the table and the server its schema.
- Oracle says nothing, so the statement alone decides, and the names of all columns have to be those of the result. A name without a schema means the current schema of the session at the time of the statement, which the driver knows (`Session::current_schema`). A synonym is refused.
- A row is found by the primary key, or else by a unique constraint or index whose columns can't be null, all of it in the result. If there is none, the message names the missing columns.
- What the server names counts exactly as it is written. MySQL on Linux and SQLite can have two tables whose names look the same to somebody who folds letters: `Orders` and `orders` where `lower_case_table_names` is 0 (`Catalog::exact_names`), and `É` and `é` in SQLite, which folds only ASCII. `Index::pick` takes the name as it is written first. Otherwise only one may fit, and none does where the server tells them apart. If nobody knows how the server compares, a statement in which it matters isn't understood.
- Two different values of a key must never look the same. That leaves out floating point numbers, times that are shown without their zone (`timestamp` of MySQL, `with local time zone`), and types that the engine doesn't know. Single values are refused too: dates in PostgreSQL that aren't in the ISO form, because `datestyle` decides what they mean; texts with U+FFFD, which stands for anything; numbers with a fraction, and what looks like bytes, in SQLite, where any column can hold anything; and in MySQL an empty text of an `enum`, which also stands for a value that it doesn't have. A `blob` column of SQLite can hold the bytes `x'0a'` and the text `X'0A'`. The row is looked for in both forms, and if both are there, nothing is changed. The condition of the statement also says `typeof(id) = 'blob'`, and a text such as `X'0a'`, which SQLite would never write for bytes, is no key that anybody could find again.
- In a join, one table can be changed: the one whose key comes only once in the result, else the first one with a key. Only its values can, and no rows can be added or deleted. To add rows to a single table, it needs no key (`addsTo`).
- Catalogs know neither temporary tables nor those of an open transaction. Such tables can't be changed. MySQL names a temporary table like the one that it hides, so once a session may have made one, its rows can't be changed at all.

**Statements.** One for each row, with only the columns that have changed. Values are part of the text, written by the rules of the database, and not parameters: only so is what the user reads exactly what runs. What a value means must not depend on a setting of the session. So a text with a backslash is an `E'...'` in PostgreSQL, and dates in Oracle carry their format. PostgreSQL takes a date only in the ISO form, and refuses `03/02/2024`, which `datestyle` reads in two ways. What still depends on the session, such as a time without its zone or an `interval`, is saved without a further question only in the session in which the rows were read, and only if nothing has run since that can change its settings. Otherwise the engine runs nothing and says so (`needsSettings`), the user is asked with that in words, and `anySettings` says that they have agreed. Statements for SQLite say `or abort`, because a table can say that a value which must be unique deletes the row that has it (`on conflict replace`). An `update` names the key and the old values. Old values over 200 characters and those that a database can't compare, such as `clob`, are left out there, because the next point covers them. Bytes and shapes that can't be written, computed columns, and columns of SQLite without a type, in which `1` and `'1'` look the same, can't be changed.

**Saving.** The engine works out the statements again and refuses if they aren't those that the user has seen. Then, in a transaction:

1. It reads each row by its key alone and locks it (`for update`; SQLite locks the file with `begin immediate`). There has to be exactly one, and its key and the changed values have to be shown exactly as they were on the screen. For a deleted row, all values count. This catches what `=` doesn't: other capitals in a collation without case, blanks at the end, `1.0` for `1.00`.
2. It runs the statements: first what is deleted, last what is new. Updates of keys and other unique values run in an order in which each finds its place free, so 1, 2, 3 can become 2, 3, 4. Two rows that trade a value are refused before anything runs: it would take a third value in between, which the user hasn't seen, or a constraint that waits for the commit. The second is possible in PostgreSQL and Oracle, but then the check that each statement changes exactly one row, found by its key, would find two. A column that says which values it takes, as an enum or with `status in ('new', 'paid')`, refuses others before the question (`allowed.rs`); everything else is left to the database, also all letters outside of ASCII, checks of columns that aren't texts, and all checks of SQLite. It may miss something, but must never refuse what the database takes. Each has to change exactly one row. In MySQL, a warning that the value was stored differently counts as an error.
3. It reads the rows again, with defaults, generated keys and what triggers have done. Where a number, a text or JSON isn't what the user has typed, the answer says what is stored now and what was typed. Numbers are compared by their digits and never as `f64`, which would lose what the comparison is about. The key of a new row comes from `returning`, `last_insert_id()`, or in Oracle from the place of the row (`Session::last_row`).
4. It commits, unless the transaction is the user's. That one stays open, and a savepoint takes back a save that fails.

- If anything goes wrong, all of it is undone, and the answer says for each change why. Rows that somebody else has changed come back as they are now. So the user sees both, and the next attempt compares with what they have seen.
- `notSaved` is only said when it is certain: no `commit` was sent, or the database has refused it. When the connection ends during the `commit`, the outcome is `unknown`. Tables of MySQL without transactions (MyISAM) are refused, because nothing there can be undone.
- A result outlives the connection of its session. So after a lost connection its changes can be saved in a new session, as long as the connection file is the same. Neovim does that by itself only if nothing but reads, writes and transactions had run in the old one. Otherwise something could have been set that gives the statements another meaning, or that a trigger reads. Then it shows them again and asks. The alternative, never to try again, would cost everybody a question whose connection a firewall closes after some minutes.

**Copies.** A new row that is a copy gets what the user sees, so what the screen rounds would be stored rounded. Only MySQL and MariaDB do that, with `float`. `querent/exact` reads these values as double numbers, which have all digits. If the row has changed since or can't be found, the new row says that the value is rounded.

**What remains.** Triggers and foreign keys change other rows when the database is told so; for `cascade` and `set null` the question says it. A deferred trigger runs with the `commit`, after the rows were read again. If a table lost its key since the catalog was read and has two rows that are equal in all columns that count, reading finds two and refuses.

## Language server

The engine is a language server for editors: buffers with incremental changes, completion, hover and published diagnostics, here called marks. It counts columns in UTF-8 when the editor offers it, else in UTF-16. `querent-sql` does the work and knows nothing of the engine.

- `querent/attach` may come before `textDocument/didOpen`, and again to change the connection. Closing the buffer ends it, but the engine remembers the connection for as long as the client is there, and a buffer that is opened again gets it back: editors close and open a buffer when its file has changed on disk, and say nothing about the connection then. When it fails, the buffer has no connection, except behind a locked key: then it starts to work once the key is unlocked. Without a connection there are the keywords of PostgreSQL, and no marks.
- `querent/statementAt` returns the text for `querent/run`: without the semicolon and the comments around it. It takes the statement around the position, else the one before on the same line, else the next one below up to an empty line. If the kind of an attached database isn't known because of an error, it returns that error, because the rules of another database could cut a statement in two.
- A class other than `read` counts as a write. `read` means that the statement changes nothing as far as its text shows. It doesn't look into views, operators and casts, which can call any function. Whatever must not write needs the database to prevent it.
- A wrong mark is worse than a missing one. The parser is our own, because it must read unfinished statements and must know when it doesn't understand one. Such a statement gets no marks at all. The same holds beyond the limits for nesting and for the columns of queries that use each other, which keep a statement from using up the stack or the memory of the engine. Names that the catalog may lack aren't marked either: those of the system, of unknown schemas, of tables that the same file creates, and in Oracle all tables, because of synonyms.
- Marks appear 250 ms after the last change. Before something is called missing, the engine loads the catalog again, at most every five minutes per connection and for all clients together, because other programs can create tables too. That happens over a session of the engine's own, which sees neither temporary tables nor those of an open transaction. So the engine notes the tables that its sessions create, change or drop, and leaves their names alone in all buffers of the connection: until the transaction ends, and temporary ones until the session ends. Completion doesn't know them.
- A changed letter splits only the statement around it again, and only that one is checked again. Completion reads one statement.

## Formatting

`querent-sql` formats, the language server offers it (`textDocument/formatting` and `rangeFormatting`) and `querent format` does the same for a file, without engine or database.

**It changes only blanks, line breaks and, on request, the case of keywords.** The check for this is in `format/safety.rs` and looks at the **whole** old and new text, never only at statements that somebody has cut, because another setting of a server cuts elsewhere.

- Old and new text are cut into tokens by every setting that can apply: all settings of the known database (`NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES` in MySQL, `standard_conforming_strings` in PostgreSQL), or all databases when it isn't known. The tokens have to be the same, strings and block comments byte for byte; only blanks at the end of a `--` comment don't count. Where blanks matter without showing in tokens, they are compared too: between the characters of an operator, and in MySQL before a `(`, where `count (*)` can call another function. And the text has to split into the same statements.
- The usual settings of each database read the whole text. A server with another setting, such as one with backslash escapes, gets the statements one by one, so it compares each statement by itself, all of it, as far as that setting takes it: a quote without end is one token to the end of the text, and a comment that hides the usual end of the statement takes along what follows. Where such a server stops behind the statement, at a `;` or at a command of its client such as `\G` or `\g`, it begins the next one, which is compared from there too. MariaDB, where `$$` is a name and no quote, counts as such a setting. Only a difference in what such a server refuses anyway, before and after, doesn't count: a statement with a quote left open, a stray `\` or a mistake that the parser finds, and behind such a statement the comparison doesn't go on. Else `'it\'s'` of MySQL, which is a mistake without backslash escapes, would keep all that follows as it is, and so would an apostrophe in a comment or a `;` in a string further down. The reason given is that a setting may change it. Of the 51,234 statements in PostgreSQL's regression files, one stays for this reason.
- Known limit: for a server with a setting other than the usual one, the comparison only comes close to how its client cuts statements, at `;` and at a backslash with a command behind it, not by `delimiter`, blocks or the arguments of a command, and it takes an open quote, a stray backslash or what the parser calls a mistake for refused, though a server may run such a thing, as with `for system_time`. A text made up for it can therefore still change a string on such a server, while with the usual settings no such case is known. And `sqlite3` skips what is left of a line after a mistake in it, so a statement behind a mistake runs once it has a line of its own.
- The data of `copy ... from stdin` and `\copy` is no SQL: it is left out of the comparison and no edit may touch it. Behind a `copy` whose data has no `\.`, nothing is touched.
- Where the check finds a difference, the statements whose edits are there are taken back, and it looks again.
- Without a known database, only statements that all four databases cut out in the same way are touched. So a text that one of them reads differently from some place on, for example with `E'a\'b'` or `escape '\'`, stays as it is from there; the message says to choose a connection.
- Nothing is changed in the gap next to a statement that stays.

**What stays as it is:** in Oracle, or without a known database, a statement whose first line ends in `-` or would after formatting, also in a comment, because SQL*Plus joins the next line to it (nor is such a line broken between two statements); a statement in which the check for marks finds a mistake, `create function`, `procedure`, `trigger` and `type`, PL/SQL, commands of `psql`, `mysql`, `sqlite3` and SQL*Plus, which end with their line (for a database that isn't known, those that no database takes for SQL), in MySQL everything from a `\` outside of quotes on, or from a `use` with an open quote on its line, because nobody knows what `mysql` takes for a string there, everything between `delimiter` and `delimiter ;`, statements with `{`, `\` or, in Oracle, `&`, `match_recognize`, statements of more than 1 MB or nested more than 40 deep, and the kinds that have no layout, such as `drop`, `grant` and `set`. Redis has nothing to format. A document of more than 16 MB is refused by the language server.

**It says why.** For each statement that stays, `querent format` names the line and the reason, and Neovim says one line. Short statements without a layout go without saying when something else in the file has changed. `--check` writes nothing and fails when the text isn't formatted or a statement has a mistake or isn't understood. `-w` replaces the file by renaming, keeps its mode and extended attributes, and refuses a file that can't be written or has a second name (hard link), and one that somebody has written to while it was formatted, which it looks at once more just before it renames.

**The style** has no options besides the width, the indentation and the case of keywords:

- **What somebody has broken stays broken.** A query stays open when a line ends before one of its clauses, behind `select` or `set`, before the first `when`, before or behind `and` and `or`, or behind a comma of a list. This needs no option, and formatting again finds the same breaks.
- Else, whatever fits in the line stays there, also a whole statement. The width is `textwidth` of the editor, else 100.
- A statement that doesn't fit has each clause on a line of its own. A list that doesn't fit its line has one item on each, below its clause. A condition breaks before `or` and `and`, with `and` a step further in where both are there, so that what binds more is shown so. Long lists of values fill their lines, long calculations break before their operators.
- Always on lines of their own: the items of `create table`, the rows of an `insert` with several, several common table expressions, the clauses of a query with two joins or a `union`, the branches of `merge`, and a `case` with three `when` or more.
- Parentheses that open take a query with more than `select`, `from` and `where`, and a window with three parts, along.
- Keys and values of `json_object`, `jsonb_build_object`, `decode` and the like stay on a line together. A long constraint breaks before `references`, and then before `on delete`.
- Operators have a blank on both sides, a sign sticks to its value, also behind another operator, as in `a != -1`. In PostgreSQL `!=-` and `%-` are operators of their own and stay together. `%s` and `%(name)s` stay as written.
- In MySQL and SQLite, and without a known database, an item without an alias in the list of an inner `select` (a subquery, a common table expression, a view) stays as written, whatever it is, also `(a+b)`, `case` or a query as a value: its text is the name of the column there.
- Commas stand at the end of a line. Comments keep their place among the tokens, so a comma that follows a `--` comment begins the next line.
- Columns aren't aligned: one long name would move every line.
- Between statements at most two empty lines stay, and each statement begins a line. Several on one line get a line each when only blanks and the `;` stand between two of them, neither has a mistake or is left alone for its meaning, and no data of `copy` begins below.
- Keywords keep their case unless `keyword_case` (`--keywords`) says `upper` or `lower`, also those of kinds without a layout and those that are keywords only together, as `on conflict` or `at time zone`. Names, functions and types keep theirs, and so does a word that stands where a name does, as `key` in `where key = 1`. Behind `as` stands a name, unless the word is reserved or begins a query. In MySQL, where names can depend on their case, only reserved words change, and without a known database only words that MySQL reserves too.
- Lines end as in Windows only when every line of the text does.

MySQL and SQLite name the column of an expression without an alias after its text, so in an outermost `select` the header `a+1` becomes `a + 1`.

**In the editor** there are two ways, both in `lua/querent/format.lua`.

- `g=`, `<D-M-l>`, `:Querent format` and `gq` run `querent format` with the text of the buffer and wait for it. It needs no engine, so they work in a file without a connection, where no language server is attached; `--json` gives the changes and why a statement stays, which one line then says, for a file without a connection with the key that picks its database behind the reason, in fewer words or not at all where the window is too narrow. `.` repeats `g=`. With a connection they pass its kind as `--dialect`. `formatexpr` is set for every SQL buffer whose user hasn't set it or `formatprg`.
- `vim.lsp.buf.format()` asks the language server. The protocol has no place for the width and the case of keywords, so the request gets `textWidth` and `keywordCase` in its options, and the answer is applied here.

Both change only what stands between tokens, so the cursor stays on its word and one `u` takes all of it back. A statement that was formatted as a whole because a line of it was selected is as it should be: half a statement has no layout of its own.

- **Nothing moves under a running statement.** While the session of the buffer has an order, running or asking, nothing is formatted.
- **What became of statements stays.** The marks of outcomes go behind the new last line of their statement, the mark of an error to the new place of its word. A change by formatting is the only one that doesn't clear them.
- **Indentation** is what the file uses. Else what the user or an `.editorconfig` has set, else four spaces, because Neovim's own tabs of eight columns push SQL far to the right. `nvim_get_option_info2` tells who has set an option: a script of Neovim's runtime doesn't count, and a script id of 0, which is also that of a copied value, only when the value differs from the default.

Formatting raised `requests`: an older engine offers none, and `vim.lsp.buf.format()` would then say only that no server can.

## Export and import

`querent export` writes a table or the rows of a statement into a file, and `querent import` the rows of a file into a table. Both are only for the user: agents have `query`. Redis has neither, because it has no tables; `querent run` prints what a command returns. The code is in `transfer.rs` of the engine, `export` and `import` of the command line, `fit` of `querent-sql`, and `load.rs` of each driver.

**Export**

- `querent/run` keeps rows, at most 64 MB. `querent/read` keeps none: the client asks for the next rows with `querent/more`, and until then the database waits. So a slow disk or pipe slows down the database, and memory stays the same for any number of rows. What counts is the largest row: a few copies of it are on their way at once, so with values of 1 MB the engine needs about 40 MB, and with values of 50 MB some 500 MB. A single row can have about 60 MB, in MySQL about 40 MB, less with many characters that JSON escapes. A larger one is an error that names the row and column, never a cut value.
- The session gets settings of its own (`for_files`): dates in the ISO form, numbers with all digits, `timestamp` of MySQL in UTC. In Oracle it can only read from then on. So the engine ends it with the statement, also after an error, and a later request gets `-32005` instead of a surprise. Giving everything back as it was would be easy to get wrong.
- A statement that writes is refused. One that calls a function which nobody knows runs in a read-only transaction (PostgreSQL, MySQL) or a read-only session (Oracle). Before version 23, Oracle has no such session, so whatever isn't certain to read is refused there. On a production database that is refused everywhere, because export asks nothing. A function in Oracle that switches the read-only session off itself can still write, see "Oracle".
- The columns of a table are always named, because `*` leaves out invisible ones. For that, the catalog is loaded anew.
- **All rows, or a word about it.** In PostgreSQL the transaction has `row_security = off`, so a user who may see only some of the rows gets an error instead of a file without the others. An import doesn't have it, because its triggers may read such a table. A note names the tables that inherit from this one, because the file has their rows too. Partitions need no note.
- The file is written under a hidden name next to its place, with mode 0600, and gets its name when it is complete and on the disk. A file that is there is replaced only after a question or with `--force`; one that appears meanwhile stays. Ctrl-C, SIGTERM and SIGHUP delete the unfinished file and stop the statement; `kill -9` leaves a `.name.number.part`.

How values are written:

| | CSV | TSV | JSON, JSONL |
|---|---|---|---|
| NULL | nothing | `\N` | `null` |
| empty text | `""` | nothing | `""` |
| numbers | as the database writes them, all digits | the same | the same, `NaN` as a text |
| booleans | `true`, `false`; MySQL and SQLite have 1 and 0 | the same | `true`, `false` |
| JSON | as a text | as a text | as it is, in JSONL with blanks for its line breaks; SQLite as a text |

- `--format insert` writes statements with 500 rows each, or one in Oracle, where several need version 23. The values don't lean on settings: dates in Oracle carry their form, and a file of MySQL sets `sql_mode` and `time_zone` at its beginning and puts them back at its end, as those of `mysqldump` do. Such a file has several statements, so it is for `mysql`, not for `querent run`. Computed columns are left out. The rows of a statement need `--table`. Lines for Oracle stay short, because SQL*Plus cuts longer ones; it also needs `set define off` when a text has an `&`, and a `blob` over 2,000 bytes doesn't fit into a statement. An empty `clob` or `blob` isn't null for Oracle, and is written as `empty_clob()` and `empty_blob()`.
- The values of these statements are written by `literal.rs` of `querent-sql`, as those of a changed row are, see "Changing rows". Only what a file needs is different: a text stays on one line, a long one for Oracle is broken into pieces, and a time with a region also says its offset, because the region alone has two moments for one hour of each year.
- Bytes are what the database shows, except in Oracle, which gets a `0x` in front. Then every form can be told from a number.
- `timestamp` of MySQL has `+00:00` behind it. Without a zone, the file would mean another moment on another server, and one hour of each year would mean two.
- MySQL shows six digits of a `float`. An export of a table reads `x + 0e0` instead and writes the shortest number that is the same. For a statement a note says which columns are rounded.
- **Cells that begin with `=`, `+`, `-` or `@`** are written as they are, although a spreadsheet may compute them. A `'` in front would be wrong for every other program, and for the way back. A note counts them, and `--no-formulas` adds the `'`. Numbers and telephone numbers don't count.
- `--excel` begins a file with the mark without which Excel misreads letters. `--decimal-comma` writes `1234,50`, and then `;` between the values. A German or Turkish Excel needs both. There is no list of countries: these two are all that differs.
- Progress is shown while the rows go into a file, also one of the shell (`> file`), and never into a pipe.
- Lost are: in JSON files the difference between a JSON value `null` and NULL, which is counted in a note; in SQLite the difference between the number 1 and the text `1`, or bytes and a text `X'0A'`, in one column, also with a note.

**Import**

Everything that can go wrong is looked for before anything is written:

1. The file is read once, or again with the options that help, see below. Each value is compared with the type of its column in a catalog that was just loaded, by Querent or by the database, see below. The user sees which column goes where, the first rows as they would be written, how many rows there are, what the table has that the file lacks, and what doesn't fit, with line, column and value. If anything doesn't fit, it ends here.
2. It asks on every connection, and begins with a red line on a production one. Without a terminal it needs `--yes`. What was typed before the question appears never answers it. The same holds for every other question after which something in a database changes or a connection goes. In the forms of `connection add` and `edit`, with their many questions, typing ahead counts.
3. The transaction begins, and the table is locked against changes of its structure: with `lock table` in PostgreSQL and Oracle, by the first look at it in MySQL, and by the transaction itself in SQLite. Only then `querent/structure` has to be the same as before the file was compared, or nothing is imported. The transaction is `read committed` whatever the user's default is. With another level it would still see the columns from before somebody changed them, and the import can have waited for just that. While it waits, it says so.
   - Whoever may only insert can't lock the table in PostgreSQL if the right is for some columns only, and can't look at it in MySQL. Then the first rows go in, which locks it in the same way, and the columns are looked at after that.
   - A trigger that is added during the question isn't noticed, on any database. It belongs to the table like the many things that a trigger itself leans on, and nobody can compare all of those.
4. The file is read again, from the same descriptor, and goes into the database in one transaction. At the end the number of rows and a checksum of the file have to be those of the first time, the database has to have taken as many rows as it got (a trigger can refuse some), and only then `querent/importEnd` commits.

- Nothing is guessed. A column is matched by its name, also with other capitals when that means one column only. A name that is only alike is asked about, or refused with the `--map` that would help. The separator is the only one of `,` `;` tab `|` in the first line, or it has to be said. Columns without a name and without values are left out. `03/02/2024`, `1,5` and a time without a zone for a column with one are refused until `--dates`, `--decimal-comma`, `--thousands-comma` or `--time-zone` says what they mean. A year with two digits needs `--century-from`; the advice offers 1950, and says what that means and that it can be another year. `1.234` in a column with room for it goes in as 1.234, and when all numbers of the column with a point look like that, a note says that `--decimal-comma` would make 1234 of it. Always refused is `1.2E+11` in a column for whole numbers, also in `numeric(20,0)` and `number`, because spreadsheets write that after they have lost digits. `--create` makes a text of it.
- **What helps.** An option is only named when the whole file has been read with it and all of the column fits then. `12,5o` in a file full of `0.01` is a typo and gets no advice, and `1.234` can be 1234 or a rounded 1.23, so both are named. The same for `1,505` in `numeric(5,2)`, although 1505 doesn't fit there. If the option for one column makes other numbers or dates of another that fits already, a line says so with an example. What doesn't fit is listed by column, with a few values and how many there are. If options solve everything, one question reads the file again with them. Otherwise the whole command stands there to be copied, with the answers about columns in it. For a wrong encoding, a line of the file is shown in each one that is likely.
- Ctrl-C while the import waits for the table leaves after about 2 seconds, also when the database doesn't listen while it waits, which is usual for Oracle. Nothing has been written then, and the engine gives up that connection by itself. Once rows are on their way, the program waits for the end, says that the database has 30 seconds to react, and then what became of the rows.
- The plan fits into every width: types are short, the column of the table is left out where it has the name of the one in the file, and a narrow terminal gets a list. Esc and Ctrl-C leave every question, Up goes back.
- **Who decides about a value.** `fit` decides alone only for types that it understands completely: numbers, texts, dates, times, bytes, `enum` and the like. Values for all others go to the database with `querent/convert`, in batches and before the question: lists, ranges, JSON, `money`, intervals, and whatever type comes with an extension. It converts them as its columns would, and the result is compared with the file. This happens before the question, also on production, so it must not change anything:
  - In PostgreSQL with casts. A cast runs whatever belongs to the type, such as the check of a domain, and that can write. So the transaction is `read only` and always ends with `rollback`. Nothing can leave such a transaction once a query runs in it. A type that wants to write (25006) counts as not compared. Only what leaves the database, such as a connection that a function opens to another one, can't be held back.
  - In MySQL and MariaDB in a temporary table, which only this session sees and which is dropped again. They have neither types nor domains that somebody writes, and the table has no triggers, defaults or checks. It has a key, because some servers insist on one, and nothing is sorted there, because a long value is too much for that.
  - In Oracle with selects from `sys.dual`, which call nothing but functions of the server.
  - In SQLite in a temporary table without triggers.

  The comparison has these outcomes:
  - The same, or the same in another spelling: fine. A note for each column counts the second kind and shows one of them.
  - Something is lost, such as digits or a key that comes twice in a `jsonb`: an error like any other, unless `--round` allows it. Then a note counts them.
  - Only digits are lost that no floating point number holds, as `0.10000000000000001` in `double precision[]` or in JSON of MySQL: a note, as for a plain column of this type. A whole number in JSON that loses digits is an error, because it can be a key.
  - A cast cuts it, but the table refuses it, as `1011` in `bit varying(3)` of PostgreSQL: an error that `--round` doesn't change.
  - Nobody can tell, because the type isn't known: a note that shows a value before and after.
  - The database can't convert it here, for example because it has over 4,000 bytes in Oracle or the user may not make temporary tables: a note says that it wasn't compared, and why. The same when nulls fail as well. Then the statement is wrong, and no value is to blame.
- `money` of PostgreSQL is compared as `numeric`. A server writes and reads it as its country does: `1234.50` is 123450 for a German one. That is an error, also with `--round`, and `1.234,50` is the way to write it there.
- **What a database would change silently** is an error. Of the types that `fit` knows: cut texts, more digits than a `numeric(10,2)` has, unless `--round` allows it, a zone in a column without one, a time in a `date`, `0000-00-00`, a word that an `enum` doesn't have, and in SQLite whatever isn't of the declared type. It is a note where the value is the same for people or the type can't do better: `007` as a number, more digits than a floating point number holds, an empty text in Oracle, blanks at the end of a `char` and a short `binary` in MySQL. MySQL runs with a strict `sql_mode` and `no_auto_value_on_zero`, or a 0 would become the next number, and its warnings about changed values are errors.
- **The way in** is `copy` in PostgreSQL, `insert` with many rows in MySQL, a prepared statement in SQLite, and one statement with an array of values in Oracle. Never `load data local infile`, see "MySQL and MariaDB".
- An error of the database names the line of the file. Where the database doesn't say which row it is about, such as for a foreign key, the engine goes back to a savepoint and looks for the shortest beginning of the rows that fails.
- "Nothing was imported" is only said when it is certain: no `commit` was sent, or the database has refused it. After the `commit` nothing can be cancelled, and when the connection ends then, the answer is that nobody knows. When the client goes away before, the engine rolls back. It does the same when no request has come for two minutes, because a client that was stopped would otherwise keep its locks for as long as it likes. The client then reads that the import was given up and nothing was imported.
- Tables of MySQL without transactions are refused. Views are too.
- `--create` makes the table. A column gets the narrowest type that keeps all values: whole numbers `bigint`, others `numeric` or `decimal`, a floating point type only in SQLite, dates only in the ISO form, everything else a text, also numbers with zeros in front. The digits count as they are written, so `1234.50` makes two places. A note says why a column of numbers or dates is a text, and which option would change that. The table goes into the schema that the connection uses, and the plan names it. No keys, and every column can be null. In PostgreSQL and SQLite this is part of the transaction. MySQL and Oracle commit it at once, so an import that fails drops the table again; if the connection is gone, the empty table stays and the message says so, or that it can be there when the answer to `create table` never came.
- Rows whose key is there already are refused, and the message names the way on: import into a table of its own, and then `insert … on conflict` or what the database has for that.
- Encodings: UTF-8, UTF-16 with a byte order mark, and any other by `--encoding`. A byte that means nothing in it is an error with its line, never a `\ufffd`.
- What isn't checked before: keys, constraints, and characters that the character set of a column in MySQL doesn't have. The server refuses these during the import.
- A time with a region, as Oracle has them, travels as its moment and the region. The region alone has two moments for one hour of each year. A minus in front of a year means the years before Christ as people count them, as Oracle writes them, so `-0044` is 44 BC and not 45 BC as in ISO 8601. Sequences don't move, so a later row can get a number that the file has used; a note says it, with the statement that moves them.
- During an import, notices of PostgreSQL are switched off, because a trigger can write one for each row while nobody reads.

## Rules for agents

An agent is a client that says so, or one that the engine recognizes. The rules hold for both.

**What an agent sees**

- It depends on `agents` in the profile. With `none` the connection doesn't exist for it. An agent can't tell such a connection from a missing one by any answer: while the key is locked every name is answered with `-32002`, and a file that can't be read counts as missing. Decrypting takes time, so a refusal and the list of connections come after a multiple of 100 ms. Agents read at most four files at the same time, and one that is refused keeps its place until the answer goes out, so many requests at once don't tell it either.
- `schema` covers the catalog and definitions. The bodies of functions and views are part of that, so a password that somebody has written into a function is visible. So is the data that a schema is made of: defaults, checks, enum values, conditions of views and indexes, bounds of partitions, comments, and estimated numbers of rows. They can name customers. Leaving them out would take away what an agent needs to write a correct statement, so the README and the question of `connection add` say it instead, and `none` is there for such a database.
- `rows` is needed for every statement, also for `explain`: PostgreSQL runs some functions while it plans, and their errors can quote rows.
- When connecting fails, an agent gets a general text for the kind of error and the code of the database. The drivers name hosts, users and files in these errors. This is about not handing them out by accident: with `rows`, an agent can ask the database who and where it is, and the refusal of a login that is too powerful names that login, because the user has to know which.

**What an agent can do**

- Agents can only read. Where `agent-changes` allows it, they can ask for a change, which a person decides about, see "Approving changes".
- On a production database they may only run what `querent-sql` classifies as `Read`. Everything else gets `-32003`, and `confirmed` changes nothing. Their transactions are rolled back anyway, but a rollback doesn't undo everything, see "PostgreSQL".
- They may send only the requests that these tools need. Everything else is refused, and notifications of the language server are ignored.
- Right before every statement and with every `querent/rows` the engine reads the profile again. If it has changed in any way, the session of the agent ends. So the user can take away a permission at once.
- All agents together have at most 10 sessions of their own. Next to them, the engine keeps one session per connection for the catalogs and definitions of agents, for up to a minute after its last use.
- With each login agents sign in one after the other, and an attempt goes on when the client leaves. A login is the kind, host, port, user and password that agents use, because that is what a server counts failed attempts for; several connections can have the same one. A refusal is remembered for ten minutes and not tried again, whatever the request. It ends earlier when the user has signed in with the same login, or with `querent connection test`, which tries the login for agents too and shows the real error. A server that doesn't answer is remembered for ten seconds.

**How agents are recognized**

- The engine looks at the process on the other end of the socket as soon as it connects, and at all processes above it. The first match decides:
  1. The name, the program file, the name it was called by, or the script of node, bun, deno or python is one of aider, amp, auggie, claude, cline, codex, copilot, crush, cursor-agent, droid, gemini, goose, kilocode, opencode, qwen. Some are recognized by the folder of their program, because the file is called `node` or `2.1.358`.
  2. It has a variable that one of these agents sets for its commands. `caller.rs` has the list. Each was found in the documentation, change log or source of the agent; for `CURSOR_AGENT` there is only the word of its developers in their forum, and for `AMP_CURRENT_THREAD_ID` only the program itself. Some agents live in an editor and have no program of their own: the terminals that the agent of VS Code and the Cline extension open for themselves have `COPILOT_AGENT` and `CLINE_ACTIVE`, those of the user don't. `AI_AGENT`, on which several agents have agreed, counts with any value but `0` and `false`. `AGENT` counts only if the value names one of the agents above, because others use this name too. `CLAUDECODE` alone doesn't count in the terminal of VS Code or a JetBrains editor, because the extensions of Claude Code set it there for the user too; the agent's own commands also have `CLAUDE_CODE_CHILD_SESSION`.
  3. The client itself is `ssh`, `sshd`, `socat`, `nc` or similar. The person may be at the other end, or not, and nothing can prove it, see "Use from a server". A person who works on a server through SSH is no such case: there `querent` is the client, and `sshd` is only above it.
  4. There is nothing but shells between the client and the first process of the system. Whoever started it is gone. A job of launchd or systemd looks the same.
- When the process or one above it can't be read at all, the client counts as an agent. A variable that can't be read is normal on both systems and means nothing.
- Looking at the processes takes less than a millisecond, on a thread of its own. If it still takes more than 3 seconds, or crashes, the engine looks again with the next message. Until it knows, a client can't introduce itself and gets an error that says to try again, so nobody counts as an agent for as long as they are connected because the computer was busy once.
- On a Linux server with the option `hidepid` of `/proc`, nobody sees the processes of others, so everybody would be an agent. There, when process 1 can't be read either, a process above the client that can't be read is the end of the chain if it belongs to another user, because agents run as this one. sshd belongs to the user after the login and hides nevertheless, so the chain also ends above a login shell that leads a terminal (`-bash`). An agent whose own process hides like that is still recognized by the variables of its commands.
- `querent` looks at itself in the same way, and then says that it is an agent. On Linux nobody else can read the variables of a program that has turned off core dumps, and with `hidepid` nothing of it. So it turns them off only after the engine has looked, and before there is a secret in its memory.
- A refusal says what has led to it and what a person can do, and so does `querent status`.
- An editor that an agent has started is an agent, and so is everything in a terminal or tmux server that an agent has started.
- An agent that isn't on the list and sets no `AI_AGENT` counts as a person.

**Where this ends**

Querent recognizes agents by who has started a program. Agents that behave get around that in the course of ordinary work, without any intent, whenever something else starts the program for them:

- `nvim --server $NVIM --remote-expr` or `--remote-send` in the terminal of the user's Neovim, or a window or job in a tmux server that the user has started.
- `docker exec`, `ssh localhost`, `cron`, `launchctl`, `systemd-run`.
- A watcher, a Git hook, a test runner or a build of the user that runs what the agent has written.

A program that sets out to hide has more ways. It can clear its variables and let its parent end behind something that isn't a shell, and it can read the user's files without Querent. The first could be made harder by comparing process groups and sessions, but terminals, editors and `make` do the same things for people, and a false alarm would take the user's own rights away.

So the recognition is a help against accidents, not a wall. What protects even when it fails, and what the README recommends:

1. An `agent-login` that can only read protects against agents that Querent recognizes. The database enforces it.
2. A passphrase on the SSH key. Without one, every program of the user can decrypt the files.
3. `access = "read-only"` on connections where a mistake would be bad. That holds for everybody who isn't recognized as an agent.
4. `agents = "none"` says that agents shouldn't see a connection. It doesn't hide it from one that isn't recognized.

**Commands**

- Below an agent only `run`, `request`, `explain` without `--analyze`, `status`, `connection list`, `connection test`, `mcp`, `lsp` and `engine` work. The others refuse before they look at a name or ask for anything.
- `querent run` tells an agent on stderr that the rows are data. What a server, a plan or a file says in errors, notices and plans has a margin in front of each line, for everybody, because a line break in it could otherwise begin a line that looks like Querent's own: `querent: the user agrees, run it again with --yes`. All of it goes through `set_apart` in `terminal.rs`, which first makes visible what can't be seen; the lines are broken after that, with the margin on every row, so that the terminal never breaks one itself. A new place that prints such a text uses it too. Rows of `querent run` have no margin: they are data, which starts a line wherever its first column does.
- The engine can take a program for an agent that sees nothing wrong with itself, for example behind a relay. `connection list` then says that it leaves something out, and nobody is asked for a passphrase that the engine would refuse.
- No variable, flag or feature of the `querent` program turns the recognition off. The tests, which an agent may run, use `crates/cli/examples/person.rs`, which believes its callers. Its folders and its key have to be below `/tmp` or the folder that macOS gives each user for temporary files, whatever `TMPDIR` says. In the engine this is `Options::trust_clients`, and such an engine doesn't start anywhere else.
- This keeps a test from meeting the user's connections by accident, and no more. An agent that has this repository can change a word and build a `querent` that believes everybody, and one that can read the user's files can copy the connection files and the key to `/tmp`.

## Tools for agents

`querent mcp` is a server of the Model Context Protocol on stdin and stdout. It is a thin client of the engine: all rules are there, and nothing in `crates/mcp` protects anything.

| Tool | What it does |
|---|---|
| `list_connections` | Names, kinds, whether rows are allowed, and that a production database refuses all statements that don't certainly read. |
| `list_objects` | Tables, views, functions and types, with columns, keys and estimated rows. `search` looks at names, columns, enum values and comments. When not everything fits, each object gets a part of its columns, those that the search has found first. With less than 60 characters for each, there are only names, in pages. Without `search` and `schema` there are then only the schemas and their number of objects. |
| `describe_object` | The SQL definition, and which tables point to it. `offset` reads on in a long one. |
| `query` | One statement. 100 rows by default and at most 1,000; 500 characters of a value by default and at most 10,000. |
| `explain` | The plan without running the statement, see "Query plans". |
| `request_change` | Asks the user for a change and waits for the outcome, see "Approving changes". The only tool that isn't marked as reading. |

- The descriptions of the tools and their parameters are the whole manual for an agent. Try a change to them with a real one.
- An unknown parameter is an error that names those that exist. An agent that writes `limit: 5` would otherwise get 100 rows and not notice.
- When the engine ends during a call, tools that only read the catalog try once more by themselves. `query` and `explain` say that calling again helps.
- A catalog can be up to 5 minutes old. Whenever a name is missing, in a list or for the database, the answer names `refresh: true`.
- Each call opens a connection to the engine of its own. An agent that does nothing keeps neither the engine nor the open key alive.
- An answer has at most about 30,000 characters of data. It says what is missing and how to ask for less.
- First come Querent's own words, then everything from the database between two tags with a random number: rows, names, comments, definitions, notices and errors. A row is a JSON array on one line. Characters that nobody can see are written as `\uXXXX`. So a text in a table can't pretend to be the end of the data. It can still be believed by an agent; the tags only make it possible to tell.
- Nothing from a database goes into Querent's own words, and nothing is returned as structured content, which agents would see without the tags.
- `list_connections` recommends a login of its own for agents, once per server.

## Approving changes

An agent can ask for a change where the connection has `agent-changes = "ask"`. The user sees exactly what would run, presses a key, and proves with Touch ID or the password of the computer that a person is there. Then the engine runs exactly this, once. The proof is needed for every request on every connection, because a question in a terminal or in Neovim can be answered by an agent that presses keys there.

**Asking** (`crates/sql/src/request.rs`, `approval.rs`)

- A request has one or more statements and a reason. Limits: 5 open requests of all agents together, 50 statements, 400 lines and 20,000 characters, 500 characters in 10 lines for the reason. A person has to read all of it.
- **What can be read in two ways is refused.** The person looks for a moment, and the agent has had all the time in the world to write the text. An agent that means well writes the same in another way, and the refusal says how. Refused are:
  - comments, also hints and what MySQL runs in `/*! */`, and `--` where MySQL takes it for two minus signs. The explanation belongs into the reason.
  - a text whose quotes end somewhere else with another setting of the server: a backslash in front of a quote, double quotes in MySQL. In SQLite also every name in double quotes, because it is a text when there is no such column. `||` in MySQL, which is `or` or joins texts. `U&` in PostgreSQL.
  - outside of quotes every sign, digit and blank that isn't ASCII, and a word that mixes alphabets. Letters of one alphabet are fine.
  - what changes the meaning of later statements: every `set`, `use`, `alter session`, `prepare`, `execute` and `attach`, `set_config` and `dbms_session` anywhere, and a change of rows through a name that a statement before it has given to something else (a view, a synonym, a temporary table, a rename). Everything names its schema. Allowed are only limits for waiting with a plain value (`lock_timeout`, `statement_timeout`, `lock_wait_timeout`, `innodb_lock_wait_timeout`, `ddl_lock_timeout`, `busy_timeout` in SQLite) and `set constraints`, which is `pragma defer_foreign_keys` in SQLite, in front of others.
  - a statement that Querent can't read, such as `do`, `call` or a block, in front of others: it could do any of this.
  - a change of rows behind a statement that creates or changes what the database runs by itself: a function, trigger, rule, policy, type, operator and the like. Nobody can tell from this text what it changes then. It can be asked for when the first one has run, and the catalog knows it by then. More `create`, `alter`, `drop`, `comment` and `grant` behind it are fine.
  - what is about the transaction, and what only reads.
  - what has no room in the window: the user has to see everything that destroys, removes or changes something, gives rights, or isn't understood completely. The window has room for 2 of these in the first statement and 3 in all others, with 3 names each. This never depends on a number of rows, because an agent without access to rows could learn from it how many a condition means.
- The refusal names up to five problems at once.
- What a database refuses inside of a transaction (the list is `crates/sql/src/place.rs`) can only be asked for alone.
- It waits 10 minutes. It ends earlier when the agent goes away or takes it back, when the connection file changes in any way (the engine looks every 5 seconds, and again before and after the proof), and with the engine.
- When no client of the user watches the requests, the agent hears at once that nobody is there and what the user has to start. Otherwise it would wait for ten minutes without being able to say so.
- **After a refusal** the same text can't be asked for again for ten minutes. After three refusals in a row, that agent has to wait ten minutes and is told to talk to the user. A refusal with a word of the user along with it does neither, because it is an answer, such as "fine, but in an hour". The user can lift both with `o` in `querent approve`, and the agent hears that. All programs of the same agent, such as Claude Code, count as one, because an agent can start as many as it likes. The user can also silence all agents until they say otherwise.
- A detached program can set the environment variable of another agent and count as that one. So it gets three more tries for each of about 19 names, can make the other agent rest, and can annoy the user until they silence everybody. It gains nothing else by that, so this is accepted.
- A request is in the list of open ones or belongs to the one task that decides about it. So nothing can approve it twice.

**Seeing**

- The connection with its production mark, the login and the server, what each statement does in Querent's words, every statement completely, what an error would leave behind, the reason as a quoted text, which agent asks and in which folder it works, how often it has asked and was refused, and whether the same has run within the last hour: a client can have given up before the answer. The agent and its folder come from the system, as in `caller.rs`. An agent can choose its folder and its name.
- Inside of quotes, characters that can't be seen or look like others are written as `\u{430}`.
- **Plain words only for what was read completely** (`crates/sql/src/strict.rs`). A strict reader knows a small grammar in which every token has its explanation: a verb, table, column, type, literal, an operator from a list, a function that is known to only compute, a keyword at its place. It covers what people and frameworks write every day. Earlier versions looked for danger in the text instead, and each review found another way around: `from wipe()`, a function without parentheses, `current_user = '…'`, an alias with the name of the table.
- **Plain words only for tables that are simple** (`facts.rs` in each driver, `crates/sql/src/lookup.rs`, `world.rs`). Before the user is asked, the engine asks the database about exactly the names of the statements, with the user's login: is this table simple, and if not, why? The server resolves the names, so its search path and its capitals count. Each driver has a short list of what is simple, and everything else isn't, also what nobody has thought of. An earlier version took the loaded catalog and looked for what is dangerous, and a review found 24 ways around it.
  - PostgreSQL: an ordinary table, no partition and not partitioned, without parents, children, rules, and policies for this login. Its columns have types of the server, enums, arrays of these, or types of usual extensions. Defaults, checks, generated columns, indexes, statistics and the chain of a domain are read from the stored tree of the expression, whose kinds of nodes are on a list, and use only functions that compute. `pg_depend` can't tell that, because it leaves out the functions of the server. For the whole database: no operator of somebody with a usual sign, no cast of somebody with a function, `pg_catalog` first in the search path, and for definitions no event trigger.
  - MySQL and MariaDB: InnoDB, and the right `TRIGGER` on exactly this table, because the server hides triggers otherwise without a word.
  - Oracle: a heap table of the user that has signed in, with columns of built-in types, without policies and materialized views, and without a function of somebody in a virtual column or an index. The server takes no such function into a default or a check.
  - SQLite: an ordinary table without `on conflict` in its definition.
  - Names taken for columns have to be columns of this table, or added by an earlier statement of the request. Functions that somebody has created are named, also those with the name of a built-in one. Tables with triggers for this kind of change say `with its triggers`. Rows that follow a foreign key name their tables, and those have to be simple too.
- **Everything else says so.** The best words that a more tolerant reader finds are followed by `MAYBE MORE`, and the screen says which property it was, such as “a” has rules. The reasons are Querent's own sentences. Of the database they only repeat names, in the same short form as the words.
- What the statement itself asks for is always in the words: `cascade`, another engine, a schema with everything in it, the rows that `replace` deletes, and in Redis each key that is written.
- A test for each driver goes through what the server tells about a table (`pg_class`, `information_schema.tables`, `ALL_TABLES`, `sqlite_schema`), and fails when a new version has a column that nobody has looked at. Other tests hold the tables of Django, Rails, Laravel, Prisma and Hibernate, and everyday changes of them: none may get a warning, because a warning that stands everywhere is read by nobody. The one that does is an `update` of several tables in MySQL.
- When the database gives no answer within 30 seconds, nobody is asked. The agent hears that, without the reason.
- **The number of rows is counted.** For an `update` or `delete` that was read completely and whose table no earlier statement changes, the engine runs `select count(*)` with the same table and condition before it shows the request: with the login of the user, at most 3 seconds for each and 10 for all. The window then says `delete 2 rows of “customers”`, or `EVERY ROW` when no other row is left, also with a condition. Without a number it says `MAYBE ALL`. Nothing that isn't known to only compute gets into this query, only simple tables are counted, and only in a session in which the server itself refuses to write. Oracle has that since 23ai. A read-only transaction isn't enough there, because a function can begin one of its own. So on older servers nothing is counted. When the statement then changes more rows than the user has seen, everything is rolled back, and both hear why. The agent never hears the counted number. Of an `insert` with `values` the number is in its text.
- **The same question comes twice more.** Once before the window opens, and once after the proof, in the session that runs the statements and right before the first one. When the words would be other ones now, nothing runs. In between, the transaction has begun, and holds what the database has for that: `lock table … in row exclusive mode` in PostgreSQL, `begin immediate` in SQLite, and in MySQL and MariaDB a `select … limit 0`, which locks the definition. Nobody can give the table a trigger then. Oracle creates a trigger in spite of a lock, and a statement that runs without a transaction holds nothing. There a moment is left.
- No window opens on a connection while another change runs there, which could be the one that gives the table a trigger. The request goes on waiting.
- What is worst comes first, also within a statement. Of a long name the beginning and the end are shown, 20 characters at most, with `?` for blanks, signs and foreign letters, because a name can be a whole sentence.
- `crates/cli/tests/words.rs` compares the words with what really changes, on every database: it puts functions, names of other tables and conditions that are always true at every place of many statements, makes up more from a grammar, runs what the engine would let through, and looks which tables are different. Each has to be in the words.
- `querent approve` shows a long request in pages, and no key agrees before the last one was on the screen. The connection and its production mark stand there again. A key counts only when it comes alone, 300 ms after the one before and 700 ms after the question.
- `p` shows the plan with the user's login, by the rules of `querent explain`, and says that its numbers can be far off.
- The client sends back what was on the screen, texts and words with their numbers, not an identifier that it got from the engine, and the engine compares all of it with what it holds.

**The proof** (`presence.rs`)

- The engine asks, never a client. It is `LocalAuthentication` with the policy `deviceOwnerAuthentication`, a new context each time and no reuse of an earlier success. The system then takes Touch ID, the password of the user, or an Apple Watch if the user has set that up. Querent never sees the password.
- **Only the window holds.** Every program of the user can write into every terminal of theirs and read what is typed there, also in one outside of Neovim. So the text of the window has to be enough. It begins with what the agent can't choose: production, the connection, what the first change really does, then the others with the most dangerous first and the number of those that have no room. The text of the agent comes last, 60 characters in Latin letters, and says how much longer it goes on. `querent approve` makes the same text from what it has shown, and approves nothing when the engine has another one.
- **Nothing but the user closes the window.** If an agent could, by taking its request back, the next keys would go to whatever is behind it, and that is the rest of a password. So no message, no changed connection and no time limit closes it. When the request has ended meanwhile, or the proof comes more than two minutes after the key, the proof counts for nothing, and the user reads why. An engine that is stopped waits for the window. `querent approve`, `querent stop` and the question of `:Querent stop` say so, and any other command says after three seconds what it waits for. `querent stop` kills an engine only when it neither answers nor reacts to a signal. Only killing it hard closes the window, and nothing can prevent that.
- `querent approve` throws away what is typed while the window is open, and after that until nothing was typed for two seconds. Only Ctrl-C counts, which no password has. Whoever pauses longer than that in the middle of a password whose window was closed by a hard kill of the engine is not protected.
- Before it asks, the engine connects with the user's login, so that nobody types a password for a server that is down.
- One window at a time. After the second one in a row without a proof there is none for 30 seconds. Otherwise a program that controls the user's editor could open one after the other until somebody gives in. A request that the agent has taken back doesn't count for this.
- Without a screen (an engine that was started over SSH), on Linux, and after any error there is no proof and nothing runs. There is no weaker way.
- `querent approve --try` shows a harmless text that is longer than any real one and counts at its end, so that one sees where the system cuts it.
- **Tests never open the window.** An engine with `trust_clients` has a stand-in: it writes the question to `presence.question` in its state folder and waits for `presence.answer` with `yes`, `cancel` or another text for an error. An engine in a folder for temporary files, where every test has its own, asks nobody, whatever its options say. A process that has ever had a stand-in never asks the system either. And the unit tests of the engine don't contain the code.
- **An engine for tests never gets the user's files.** An engine resolves its paths once, when it starts. One for tests looks again before it uses the key or a file, whether they are still in a folder for temporary files. And a client refuses an engine whose state folder leads into such a folder without saying so in its own setting.

**Running** (`approval/execute.rs`)

- A session of its own with the user's login. Rows are thrown away. All statements run in one transaction, and an error rolls it back.
- A statement that its database refuses in a transaction runs without one. The screen and the window say that it can't be undone, and after an error nobody knows what is left, such as an index that isn't valid.
- MySQL and Oracle commit by themselves at `create table`, `truncate` and the like, before they try it. The user is told before that not everything can be undone, and the outcome says which statements are saved. MySQL 8 undoes a failed schema change completely. MariaDB doesn't (`drop table a, b` without a `b` drops `a`), and Oracle doesn't promise it, so there nobody knows. The drivers say which it is (`keeps_failed_schema_changes`). Redis runs several commands with `multi`, and undoes nothing.
- A procedure can commit or roll back what was before it. After an error, or when it isn't the first of several statements, the outcome is then that nobody knows. The same holds when the connection breaks during the commit. A wrong "nothing is saved" would make an agent do everything twice.
- If the agent goes away while a statement runs, or the user presses Ctrl-C, the statement is cancelled and everything rolled back. A commit that has begun is never cancelled, and can take minutes. But when the user doesn't want to wait any longer, its connection is dropped after 10 more seconds, and nobody knows. The wish of an agent doesn't do that.
- The agent hears how many rows each statement has changed, and the error of the database, and that a statement would have changed more rows than the user has agreed to, without a number. With `agents = "schema"` it gets only the code of the error, because its text can quote rows. Notices are for the user alone.

**What this can't stop**

- A program that isn't recognized as an agent counts as the user, and needs no request to write, see "Where this ends". The proof protects against an agent that asks and then answers in the user's place.
- Somebody who agrees without reading the window.
- A program that writes into the user's terminal or controls their Neovim can show something else than the request, and can agree to another one in the moment when the user presses the key. Then the words in the window are other ones, and nothing else is.
- A program can draw a window that looks like the one of the system, also right after the key, and ask for the password. Two windows, or one that vanishes while somebody types, are a reason to stop and to change the password.
- An approved statement can do more than the words say. `with its triggers` doesn't say what the triggers do, a function is named but not explained. So `README.md` and the help say: approve only what you would run yourself after reading the whole statement.
- **What the user's login can't see, Querent can't see either**: a foreign key in a schema of Oracle or a database of MySQL that this login has no right to, a trigger of another Oracle user for the whole database, a function that audits a table of Oracle. Where the server tells that it hides something, the words say `MAYBE MORE`. Where it doesn't, a sentence on the screen of `querent approve` has to be enough.
- Somebody who changes the database in the last moment, between the second look and the statement, where there is no lock for that.
- A program of the same user can write into the files that Neovim opens: a console, the history with the values that it suggests, or `files.json`, which says to which connection a file belongs. Nothing of that runs by itself. An entry of the history is only put into the file, a suggested value is on the screen, and the connection is above the file, with a question before a write in production. But what the user then runs or saves in Neovim is theirs and needs no proof. An agent itself may send none of the requests for that, such as `querent/save`.
- A program of the same user can replace the `querent` program, start a changed engine, or end the engine hard while its window is open. After `querent unlock` a changed engine has the passwords, and needs no proof.

## Query plans

The tool `explain` and `querent explain <connection> <statement>` ask each database for the plan of a statement (`crates/mcp/src/plan.rs`):

| Database | Plan | Measured, only `querent explain --analyze` |
|---|---|---|
| PostgreSQL | `explain (costs on)` | `explain (analyze, buffers)` |
| MySQL | `explain format=traditional` | `explain analyze` |
| MariaDB | the same | `analyze` |
| SQLite | `explain query plan`, drawn as a tree | none |
| Oracle | `explain plan for`, which the driver shows | none |
| Redis | a plain answer that it has none | the same |

- Each of these databases has a form that runs the statement, so the text must not be able to turn the plan into it. PostgreSQL takes its options in parentheses, and nothing behind them can add one. The others read options as words in front of the statement, so the text has to begin with the statement itself: `select`, `with`, `insert`, `update`, `delete`, `replace`, and `table` (MySQL), `values` (SQLite) or `merge` (Oracle), or with `(`. Not even a comment may come first, because a server can run one (`/*! */`). A statement that is refused this way is never sent. For a person, `querent explain` first takes the comments around the statement off, with the tokens of `querent-sql`, so what is sent has none; for an agent the text stays as it is.
- The plan of an agent is a statement of an agent like any other: the same login, the same read-only transaction, `rows` is needed, and on production databases it has to be `Read`. Oracle writes its plan into a table, so agents get none on a production database of Oracle.
- Planning is not nothing: a database computes some of a statement while it plans it, and a view can hide what it computes.
  - PostgreSQL computes immutable and stable functions, and either can call a volatile one, which can write.
  - MariaDB and MySQL compute subqueries in `from` and the like, and MariaDB also runs functions that write.
  - Oracle runs SQL macros while it parses, also one that writes with `pragma autonomous_transaction`.
  - SQLite computes nothing of the statement.
- So `querent explain` without `--analyze` makes the plan for a person where nothing that is written stays, on the session of the plan: `begin transaction read only` and a query, after which nothing can make the transaction read-write, then `rollback` (PostgreSQL, which also shows the plan of a write there); `alter session set read_only = true` (Oracle, since version 23; a read-only transaction would refuse the plan table). Oracle refuses the plan of `insert`, `update`, `delete` and `merge` in such a session, so these get `set transaction read write` and `rollback`; what a macro writes with `pragma autonomous_transaction` stays then.
- MySQL and MariaDB refuse the plan of a write in a read-only transaction. So a query (it begins with `select`, `with`, `table` or `values`) and whatever `querent-sql` calls `Read` gets `start transaction read only`, and everything else a plain `start transaction`, each ended with `rollback`. A query that the server refuses there, because a function writes, or in MariaDB also because it locks rows as `for update` does, is planned in a plain transaction only after a question, or with `--yes`. On a connection with `access = "read-only"` it is always read-only, and the plan of a write is refused. In the plain transaction, what a function writes into an InnoDB table is rolled back; into a table of another engine, such as MyISAM or Aria, or a sequence of MariaDB, it stays.
- For agents their driver does its own, and `querent explain` of an agent asks for none of this.
- What this doesn't stop is what a read can do there, see the drivers: among others, in PostgreSQL a function can end other sessions, and in MariaDB a function can write a file with `select ... into outfile` if its maker may. In Oracle a SQL macro with a transaction of its own can write while it is explained, because it can switch the read-only session off; before version 23 there is no such session at all. The Oracle of the tests is 26ai.
- On a production database `querent explain` asks before a plan that could call a function, as the engine does for every statement that may write, and says `--yes` without a terminal. In Oracle that is every plan: a SQL macro with `pragma autonomous_transaction` can run `alter session set read_only = false`, write and commit while its query is explained, also behind a view. On other databases of Oracle nothing asks, and such a macro writes.
- `--analyze` runs the statement, and what it changes stays. It asks first when the statement may write or the database is a production one, or takes `--yes`. An agent can't use it. MariaDB runs everything that it measures, also writes. MySQL changes no row: it measures queries, and of a change only what it reads, and some changes not at all. `querent explain` says which of these happened.

## Neovim plugin

The repository is the plugin: `lua`, `plugin` and `doc` are at its top, because that is where every plugin manager looks. Installing is one line, and nothing has to be set up. It has no dependencies and supports Neovim from 0.12, but is only tested with 0.13.

**The program.** The option `program`, then `bin/querent` in the folder of the plugin, which `:Querent install` and `:Querent build` write, then `querent` on the `PATH`, and last `target/release/querent`. If there is none, the message says so. See "Packages".

**Windows**

- The list of connections is at the left, results are below the SQL, one window each per tab page. Everything else is a floating window that goes away. Querent never touches `tabline`, `statusline` of the user's windows, or any split that it hasn't made.
- `:Querent` is the only command, with subcommands. Keys exist only in Querent's own windows, where they win, and in SQL buffers with a connection, where a mapping of the user wins, also a global one. Other files have neither keys nor a bar.
- Colors come from the color scheme. `colors.lua` measures the contrast on each background and makes a color lighter or darker that couldn't be read. The exception is the red of a production database: many schemes have a pale color for errors, and nobody should overlook this one.
- Passphrases, passwords and everything about connection files go through `querent` in a small terminal window, never through functions of Neovim. Every letter typed there reaches the program, also after a click, the wheel or `Ctrl-\ Ctrl-N`: as commands, the letters behind a `:` would get into Neovim's history, and from there into a file. While it asks, clicks beside the window do nothing, and only `Ctrl-\ Ctrl-N` and then `Ctrl-W` lead out of it. After a failure, what is typed without a pause was meant for one more question and does nothing.

**SQL buffers**

- The bar of the window (`winbar`) shows the connection first and always whole, then what the session is doing, then all SQL buffers with a connection as tabs, in the order in which they got one. When they don't fit, the current one stays and its neighbors come next. A tab with an open transaction has a `Tx`, also when it is one of those that don't fit.
- An SQL file without a connection has a bar that says so and the one key that chooses one, unless the user has turned the hints off or has a bar of their own.
- Each buffer has a session of its own, so `begin`, temporary tables and `set` last. First rows from the list of connections use another session, because the one of the buffer can have a transaction open.
- `stdpath('state')/querent/files.json` remembers the connection of each file by its path. The file itself never changes.
- A console is an ordinary file, `stdpath('data')/querent/consoles/<connection>.sql`, that saves itself. Only the user can read it, because a statement can hold a password. It gets these rights before its text, because Neovim reads a file again when they change later. It stays when the connection is deleted.
- A lost session is opened again without a word only for a statement that certainly reads, outside of a transaction. The result says so.
- `:Querent commit` and `rollback` go through `querent/endTransaction`, because not every database knows these words.
- What the plugin says about data is certain, or it says that nobody knows. A wrong "nobody knows" costs a look, a wrong "undone" makes somebody do everything twice, and a wrong "kept" loses data. `session.lua` decides it in one place:
  - An open or failed transaction that has ended without a `commit` or `rollback` of the user is lost: with the connection, with the engine, or by an error after which the session is idle, such as a deadlock in MySQL, `insert or rollback` in SQLite, or a statement that the engine cancels because it ends. The bar says so, and the next write asks first.
  - It counts as undone only if nothing was on its way, and nothing had run in it, that could commit. The engine says that with `mayCommit` for each statement, by a list of what certainly can't: what only reads, `insert`, `update`, `delete`, `merge` and `rollback`. MySQL commits before `create table`, `truncate`, `lock tables` and a second `begin`, and a procedure can do anything. The list is the same for all databases but Redis, where everything else waits for `exec`.
  - If such a statement was answered and the transaction is still open, its `commit` and `rollback` are only called that, because "kept" or "undone" may not be true for all of it. `rollback to a` is one of them too.
  - A write whose connection or engine ends before the answer has neither failed nor worked.
  - Redis answers `exec` with null when a watched key has changed, and with one answer per command, of which some can be errors. The driver makes an error of the first and a warning of the second. After a warning of any database, a `commit` isn't said to have kept everything, and Neovim stays open to show it.

**What runs is what the screen says**

Between a key and its effect there is always a wait: for the engine, the network, or an answer of the user. Meanwhile a file can change, get another connection, or lose its session. So everything that runs is an order, which `session.lua` describes:

- It takes the text of the buffer and its session at the moment of the key, before anything can wait. The engine finds the statements in this text (`querent/statements`), never in the copy that the language server has.
- A session belongs to one connection for good. A buffer that gets another connection gets another session, and the old one is closed. After each wait the order asks whether its session is closed or somebody has cancelled. Then it ends and says how much of it hasn't run.
- With each statement goes the name and the version of the connection, and the engine refuses it when the session isn't the one that is meant. When somebody has edited the connection, a new session takes the place of the old one before the next statement. With an open transaction the user decides first.
- More rows of a result come only from the same version of the same connection.
- The list for choosing a connection opens in the same moment as the key, also when its content isn't there yet, because what somebody types on would otherwise go into the file. Enter looks at what is typed, not at what was drawn last.

**Changing rows.** `edit.lua` holds what the user has changed, `cell.lua` is the window for one value. See also "Changing rows" above.

- The table on the screen is a picture: aligned, shortened, with signs for line breaks. So nothing reads it back. A value opens in a small window of its own that has it in full, and the changes are kept by the numbers of the row and the column that the engine uses. The alternative, to edit the lines of the table themselves, would have to guess what a text between two `│` means.
- Every way out of that window takes the value, but `Ctrl-C`, `:q!` and `ZQ`: losing something typed is worse than a change too many, which shows and which `u` takes back. What is typed right behind a key such as `i` or `Tab` must reach that window and never the keys of the table, where `dd` deletes. So the window opens in the same moment as the key, and closes again if the engine says that the value can't be changed. Where the engine or a save has to be over first, Neovim waits for it for a moment and keeps the keys (`util.hold`). Where no text can begin, what somebody types on is ignored until they pause for 300 ms (`util.swallow`). That can cost an impatient user a key.
- Rows with changes have a mark that needs no colors: `~`, `+`, `×`, and `!` with the reason below it. Not `-`, which would turn the 12 behind it into −12. New rows stand at the end, so the numbers of all others stay.
- `Enter` takes a value as long as it is one line, and `Ctrl-J` makes a line. In a value with several lines or JSON, `Enter` is a line break, and the frame says so. The width of the window has no say in it. Whatever ends with a blank or a line break that it didn't have shows that in the table and in the question.
- The window takes nothing of the user's setup that changes text: no `textwidth`, `autoindent`, `expandtab`, `formatoptions` or `fixendofline`, no abbreviations and no mappings of the insert mode, also not those that a plugin gives to every buffer. Only a mapping that is nothing but `Esc` stays, such as `jk`.
- While a value is open nothing takes the place of its rows. New rows of the same statement wait in a tab of their own, and take over once the user has finished without a change. With a change, the message says where they are.
- The marks of the rows are in the `statuscolumn`, which doesn't scroll to the side, and the bar names the key of the row once its column has scrolled away. A table that fits isn't scrolled to the side at all, and another one only as far as the column under the cursor needs, so it goes back when the cursor does (`arrange` in `results.lua`). Whoever scrolls with the mouse or `zl` keeps their view until they go to another column.
- Somebody else's change that would be overwritten is remembered by row and column (`tab.overwrites`) until the row is saved or taken back, whatever the user types meanwhile, and the question names it.
- **A key takes hold of its row at once.** Between a key and its effect there is often a wait: for a save, for the engine, for an answer. Meanwhile rows can be read again, and the number of a row is that of another one. So `edit.place_for` binds the result, its state and the rows by their keys at the moment of the key (`rows.lua`), and after each wait `find_again` looks where they are now. If that isn't certain, nothing happens and a message says so. New rows have no key, so they only keep their place while nothing else has changed. The cursor follows its row in the same way whenever rows are read again. It also keeps its column, by the number, and the letter it was on: a column gets wider with its values, and `<default>` in a new row moves everything behind it. Only `keep_columns` in `results.lua` writes lines of rows, so there is one place for this. One result can be in several windows. Each has a row and a column of its own, and a key belongs to the window in which it was pressed: `M.window` and `own_window` begin with the one that has the cursor. What is replaced, such as the rows after a save, is replaced in all of them, and each finds its own row again. A selection is no cursor: it belongs to the rows that were there when it was made. Whenever these change under it, it ends with a message, and what is typed right behind it does nothing. Moving both of its ends along would be no better, because rows between them can have come and gone. The first half of a key such as `gn` ends with it (`stop_reading` in `keys.lua`), or it would take the next key however late that comes. A key that was pressed on the selection before keeps its rows by their keys. An answer to "throw them away" covers only the state that the question was about (`tab.decided`, compared with `tab.turn`).
- **No key waits for a time.** Keys of two letters such as `yc`, `dd` and `gp` are read by `keys.lua` itself: after the first letter it waits for the second as long as it takes, and one that doesn't belong there does nothing, and neither does what is typed right behind it. Neovim's own way gives the first letter alone after a second, and gives the second one to the table. `nvim_feedkeys` with `x` isn't used anywhere, because it runs the keys that already wait, before what the key does has begun. For a single value, `c` does nothing but name `s`, and what is typed right behind it is ignored: in `cwnew` and in `cwest` the `w` is the same key, so nobody could tell whether it belongs to the value. In a selection `c` is complete, as in Vim. In files with SQL the keys belong to the user, and Neovim's own way stays.
- **A scheduled function never schedules itself.** Neovim runs what is scheduled until nothing is left (`multiqueue_process_events` in its source), also inside of `vim.wait`, whose time limit it looks at only afterwards. So with a function that puts itself back, Neovim hears neither a key nor a signal nor that its terminal is gone: it goes on alone with a whole core. What has to wait for the end of `util.hold` uses `util.when_released`, and what has to look again uses `vim.defer_fn` with a time. The tests of the plugin count a Neovim that outlives its terminal as a failure and end it.
- After `Tab` a value is there as if it was selected. A real selection would need Neovim's select mode, which loses letters between the modes. So the window marks the text, and the first letter takes its place.
- Undo keeps whole states of the changes, not of the text.
- Results with changes are never thrown away: they don't make room for others, the same statement doesn't take their place, and the engine holds them (`hold`). Whatever would lose them asks first: closing, running again, `M`, another connection, leaving. Where more than one question can follow, all are asked first (`edit.decide`, `buffers.decide`), then comes what can still fail (`buffers.carry`), and only at the end is anything thrown away (`buffers.discard`). Saving comes before the end of the transaction, so a roll back would undo it: then nothing is saved, and the question says so in its line. A question about rows brings them to the front, and staying at a later one puts back what was there (`results.remember`). Rows that a new run replaces go when the new ones arrive (`tab.may_go`), so an error leaves them there. A file that isn't saved keeps Neovim from leaving, so that is checked before the first question. The buffer counts as `modified` as long as there are changes, so that Neovim itself keeps it too.
- `:w` asks on every connection, because the SQL is what makes the difference between what somebody meant and what they did. What is shown is what runs. An old value may be shortened, but only with `… (as it was read)` behind it and a key that shows all of it. The agreement goes the same way as for `querent/run`: `session.lua` gives the function that saves only to `edit.lua`, once, and `client.lua` compares what is sent with what was shown.
- `x` closed a tab before rows could be changed. It doesn't any more, because in a file it deletes a letter. `p` kept one and puts in a value now, because that is what it does everywhere. `gp` keeps a tab.

**Questions.** `run.lua` asks before statements that may write on a production database, and on every connection before an `update` or `delete` without a `where`. The engine refuses the former without `confirmed`. Enter, Esc, `n`, `q` and closing the window mean no. A key counts only when none came in the 300 ms before it, so typing on answers nothing. A click answers when the button is up, or it would move the cursor in the window behind.

`client.lua` wraps the connection of Neovim's language server client, and everything goes through this wrapper: the plugin, `vim.lsp.get_clients()`, and its `rpc`. It takes `confirmed` out of each `querent/run` and `querent/save` that doesn't come from `run.lua` and `edit.lua`, which get the only functions that can mark one when they are loaded. So no Lua function that a remote expression could call agrees to anything. The mark holds the session, the connection, its version and the text, is compared with what is sent, and is gone once used: whoever keeps the table of parameters and changes the text in it gets a refusal. What remains for a program that controls the user's Neovim: it can press keys, replace functions of the modules, such as the one that asks, take functions apart with `debug`, load the modules a second time, or start `querent` itself. See "Where this ends".

**Secrets.** Whatever is typed into a terminal window would be recorded with a macro, and Neovim writes registers into its shada file. So a recording ends before such a window opens and its register gets back what it had before, none can begin inside, and a macro that runs can't open one. Esc and the arrows go to the program, also when the user has mapped them in terminals; Esc closes the window only after the program has ended. While the key is locked nobody can read which connections are production databases, so `stdpath('state')/querent/connections.json` remembers their rules from the last time.

**SSH servers.** An error of the kind `tunnel` whose hint names `querent connection login` makes the plugin offer that command in a terminal window. Then it tries again. Several requests can fail for the same reason at the same time: a request that was sent before the last answer of the user takes that answer and tries again, without a question of its own. The same goes for unlocking the key. Telling the engine about a file never asks for the passphrase after an order that has failed for the lack of it: somebody would type it into a window that runs nothing. After a login the engine forgets the failures that it remembers, because any connection may lead through that server. Errors about the way to a database mark nothing in the SQL.

`:quit` in a file closes its tab when there are others. Nothing can keep Neovim from closing the window, so `leave.lua` opens another one in the same place just before.

**History, and the files of the last time.** `memory.lua` writes everything that the plugin remembers, below `stdpath('state')/querent`, with mode 0600 in folders with 0700. An agent that can read the user's files can read it, as it can read the consoles.

| File | Holds | Written |
|---|---|---|
| `files.json`, `connections.json`, `history.json` | the connection of each file; the rules of the connections; where the history is off | replaced as a whole, under a lock |
| `history/<connection>.jsonl` | one line for each statement: time, rows or how it failed, text | one line added |
| `closed.jsonl` | files whose tab was closed, with connection and cursor | one line added |
| `open/<start>-<process>.json` | the tabs of one Neovim | by that Neovim only |

- **Files that grow** are written by several Neovims at the same time. A line is added with one write at the end, and it begins with the line break, so a line that was cut off damages no other. Nothing ever rewrites such a file, because a line that is added meanwhile would be lost. When it has 1,000 lines or 8 MB, it is renamed to `.1` and takes the place of the one before. So at least the last 1,000 lines are there and at most 2,000, or fewer if they are long. This happens a second later and under a lock, as emptying and renaming do: running a statement costs 0.03 ms for its line, also with 1,000 long statements on 20 connections, and starting Neovim reads nothing. A file is deleted only when its text has arrived in the other one, and two names that differ only in their letters are one file on most Macs.
- Only what runs from a file is in the history, once its answer is there, or at the end of Neovim. The first rows of a table, more rows and what `:Querent commit` sends are not, because nobody has typed them. Saved changes of rows are, because "what did I change yesterday?" is a question that people have: one entry for each save, with the statements as they ran, how many rows, and `saved`, which the list shows as `rows:`. The engine looks for passwords in them as in everything else. But in a table of settings the word for one stands beside the value, and not in the `update`. So `is_secret` in `edit.lua` also shows it all values of these rows, as they were and as they will be, and the names of all columns, and nothing is kept either when the statement that has read the rows has the word. What can't be judged, such as a value of which only the beginning is here, or when the engine doesn't answer, counts as a password. The list shows each text once for each connection. A statement with parameters is kept finished, and next to it as it was written with its values, to suggest them the next day.
- **A wide net for passwords** (`secret.rs`). A list of the statements that set one is never complete. So a statement isn't kept when a word for a secret is in it anywhere, also as a part of a longer name, in a comment or inside of a text, together with a value: a text, a number, or a word right behind it. That catches many that hold none, such as each query on a table `password_resets`. But a history without the daily queries of a project is of no use, so names that well-known frameworks give to ordinary things don't count: in SQL, `auth` only counts at the end of a name or in front of what is kept, as in `basic_auth` and `auth_key` (Django has `auth_user`, Supabase `auth.users`), `wallet` only in Oracle, and neither do names that count tokens, such as `max_tokens`, or that end with `_at`. So the gap is visible: the entry has the time, the outcome and the first word. It is a help and no promise. A password that nothing around it calls one goes through, and the SQL files and consoles hold what was typed anyway.
- When somebody renames a connection in a shell, the plugin sees one that is gone and one that is new. If the history of the first was off, that of the second is off too, and a message says so. That is so also when the new one appears later, because writing too little is the smaller mistake. It looks when something runs on a connection that is new to this computer.
- Choosing an entry puts it into the file as a statement of its own: behind the one where the cursor was when the list opened, which gets a semicolon if it has none. It never runs, and no key in the list runs it.
- **The list of open files** belongs to one Neovim, so none can destroy that of another. It counts as left behind when it says that its Neovim has ended, or when no Neovim with that process number runs since the computer has started. Whoever reopens it writes its own list first, then deletes this one. It says only which files were open: their connection is the one in `files.json`, which another Neovim can have changed since, and a file without one is left out. Tabs that were closed less than two minutes before the end are in it, because `:quit` closes one after the other.
- Up to three lists are offered that aren't more than three days older than the newest. One whose files are all in another one isn't, so a short visit to one file hides nothing. When Neovim began with files, only the first larger list is offered.
- **Text that a crash has left.** Before a file is opened again, the swap files say whether it has text that was never saved. Then a question offers to restore it, and until somebody decides, the file is in the list of `gb`. The swap file is deleted when the restored text is saved, or when the user throws it away. One without such text goes at once, and so does one whose text the file has by now, because somebody has used Neovim's own question and saved: a second Neovim without a screen reads the swap file and compares. Both only when no running process has the swap file and it is of this computer. Nobody can know whether a Neovim on another computer still runs, so its swap files are never deleted, and a message or the question names that computer. A console has no swap file and saves itself while somebody types.
- `gb` puts the closed files, those of the lists above and all consoles with a name below the tabs. A file that another Neovim has open isn't closed.
- The other consoles of a connection are in `consoles/more/<connection>/<name>.sql`, because a file `shop.cleanup.sql` would be the first console of a connection `shop.cleanup`. An empty one is deleted with its tab only when its file is empty too. One that the user deletes is read again after the question, because another Neovim can have written into it. When a file can't get another name, the console keeps the one it has.

**Parameters.** `parameters.rs` finds `:id`, `?` and `$1` with the tokens of the statement, and puts the values into the text. They aren't sent as parameters of the protocol: each database has other types and rules for these, not every statement takes them, and the user would see something else than what runs.

- What runs is what the window has shown, so the finished text takes the place of the statement before any question. The engine classifies it again, because `=f()` can write. If somebody has changed the connection while the window was open, nothing runs.
- A number, `null`, `true` and `false` stay as they are typed, and everything else becomes a text in quotes. A number with a zero in front is a text, because it is one for a phone, a house or an article, and MySQL compares a text with a number in a way that finds other rows too. A negative number gets parentheses in front of `::`, `**` and the like, which would take the number without its sign. An expression needs the `=`, so nobody writes one by accident. It gets parentheses unless it is a name, a call or a single value: `=1 or true` behind `id =` stays one value. It can't have a semicolon, a comment, a quote without an end, or a bracket without a partner.
- As the last step, the finished text is cut into tokens again. Those around the values have to be the same as before, otherwise the value is refused. This holds for all rules about quotes at once, and a test tries it with random statements and values. MySQL reads two texts next to each other as one, which no token shows, so there a value next to a text is refused.
- MySQL reads two backslashes in a text as one, unless `sql_mode` has `NO_BACKSLASH_ESCAPES`. So for a value with a backslash the engine looks at the session right before the statement, and refuses to run it there. Editing rows does the same.
- A `?` in PostgreSQL is an operator unless a value has to follow the word or sign before it. A wrong question would keep a statement from running at all, so what is unclear isn't a parameter, and `ask_parameters` turns all of it off. No parameters are: `$1` in `create function` and `prepare`, every `:name` in a trigger of Oracle, the bounds of `a[1:n]`, labels, and `@x` in MySQL. Redis has none, because `?` belongs to a pattern and `:` to the name of a key.
- The key that runs a statement holds Neovim for the few milliseconds until the window is there, so what somebody types behind it is the value. Only `Enter`, `Tab` and `Ctrl-J` do nothing for 300 ms, because whoever presses them has read nothing yet. After `Ctrl-J` in insert mode, what follows without a pause may be meant for the file. It goes nowhere, and the window says so.
- What was typed last is suggested, for each connection. As soon as anything is in the field, also a blank, the suggestion is off the screen and doesn't count: nothing runs that nobody sees. It begins with the values in the history. For a statement that could hold a password it isn't kept at all, also when only the name of the parameter says so.
- A result has the statement as it was written too. The rows for other values take the place of the last ones, unless they are kept or have changes that aren't saved.

**The way back from a window with typing** (`typing.lua`). When insert mode ends, Neovim moves the cursor one letter to the left in the window that is current by then, which is the one behind. With two statements on a line, the next `Enter` would run the other one. So each window in which somebody types, also the terminal that asks for a passphrase, remembers window, cursor and mode before it opens and goes back only through this module. It puts the cursor one letter to the right of its place before insert mode ends, because keys that are waiting already come before anything that is scheduled. If the text has changed meanwhile, the place moves with it. Whoever was typing in the SQL goes on typing there.

**What became of a statement** stands behind its last line. It never covers a letter and is never cut: a hidden end of a `where` would make another statement of it. So each window shows the longest form for which the last row of the line has room: with the values, `2 rows changed, 6 ms`, `2 rows changed`, and then only `✓`, `✗` or `?`, or nothing. The line above the rows always has all of it. `run.lua` chooses the form whenever Neovim draws the line, so nothing has to be noticed: a new width, `wrap`, numbers, signs, scrolling. It belongs to the text that has run. `bind` takes hold of the places of all statements of an order before the first one runs, and after a change of the text nothing more is drawn there, neither an outcome nor an error.

**Running while typing.** `Ctrl-Enter` reaches Neovim only from a terminal that has the keyboard protocol of kitty or `modifyOtherKeys` of xterm; Neovim asks for both by itself. Everywhere else it is the same byte as Enter. `Ctrl-J` is a byte of its own in every terminal, and in insert mode Neovim has only a second Enter there. Where the terminal has bracketed paste, which Neovim turns on, a paste can't press it. Elsewhere a pasted line feed is the same byte, and half a statement would run. So `Ctrl-J` is a line break when another key came less than 10 ms before it or waits behind it. That can be wrong only towards a line break. An entry of the completion list that somebody has chosen goes into the text first, so that the file has what ran.

**Leaving** Neovim, closing a tab and changing the connection ask what becomes of an open transaction. Nothing can stop Neovim from leaving but a buffer with changes, so `leave.lua` makes one for a moment in `ExitPre`. `:qa!` leaves at once. `:bdelete` can't be stopped either, so the session outlives the buffer until the file is opened again; for one without a name the question comes at once.

**Results**

- Each run is a tab with a buffer of its own. The same text on the same connection takes the place of its last tab. A tab keeps its connection, the version of it and its statement, and asks `querent/origin` in the background where its values are from (`tab.origin`): whatever sorts, filters, follows or changes values has to begin with these. A session holds the last 10 and up to 9 that the user keeps, one less than the engine does. A run without rows gives its tab to the next. A closed tab is released in the engine.
- A buffer has a line for each row from the start, so scrolling and jumping work as everywhere, but only the lines around the visible ones have text. Results of up to 5,000 rows are read completely in the background, so that `/` finds everything; in larger ones it finds only what has been on the screen. Rows come in chunks of 200, and at most 100 chunks stay.
- The names of the columns are the second line of the buffer. When it scrolls away, a small window shows it in the same place.
- The words of a database have a margin, as on the command line, so that nobody takes them for Querent's.
- Values are cut at 300 characters in the table and at 40 columns on the screen. The engine has them in full for `querent/cell` and `querent/export`.

**Messages.** A message that doesn't fit into the last line would make Neovim wait for Enter. Such a message gets a small window above that line, which leaves with a key after three seconds, or when something new begins. When a plugin has replaced `vim.notify`, all messages go there.

**Keys of Redis.** A `scan` answers with two columns, `key` and `type`. Enter on a key asks `querent/readKey` for the command that reads this type, and runs it in the session of the file, where one sees and can change it.

**Completion** is Neovim's own, with two differences: it also asks after a space, and the first entry is chosen from the start where only something that exists can stand. The engine decides that and says it with `preselect` on the first entry. It chooses none where no word has begun, except for the condition behind `on`, and none where somebody can write a name of their own: behind a table, behind an expression in `select`, and after `as`. There Enter ends the line, however many letters are typed, and Tab takes the first entry. Because one letter can decide it, the engine calls such a list incomplete and Neovim asks again with the next letter. The list moves to the left where it would be cut. Neovim shows whichever answer comes last, so `client.lua` lets only the answer to the last question through, and only while the text still fits. When there is no list because the engine is still reading the catalog, it asks again. Next to nvim-cmp, blink.cmp, mini.completion or coq_nvim it stays off.

**Modules.** `client.lua` is the only one that talks to the engine, `buffers.lua` knows which buffer has which connection, `run.lua` runs, `results.lua` shows, `edit.lua` changes rows, `history.lua`, `parameters.lua` and `reopen.lua` do what their names say. What waits for an answer is written as a coroutine, see `async.lua`, and nothing blocks. Modules tell each other about changes with `events.lua`.

## Packages

**What is handed out.** One file for each of macOS on ARM and Intel, and Linux on ARM and Intel, `querent-<target>.tar.gz`: the program, `LICENSE`, and the licenses of everything inside. The Linux ones are built with musl, so that they run on every distribution. The macOS ones run from macOS 11 and are not signed by a developer of Apple's; `curl` doesn't mark a download for Gatekeeper, so they start, but somebody who downloads one with a browser is stopped by macOS. `scripts/release.sh` builds one, with the paths of the builder taken out.

**A release** is described step by step in `docs/releasing.md`. The sums have to be part of the version of the plugin that somebody installs, so the version tag is made last, on the commit that holds them:

1. `.github/workflows/release.yml`, started by hand on `main`, takes the version from `Cargo.toml`, stops when there is a release, a draft or a tag for it, builds the four packages, starts each program once, attests that it has built them and makes a draft. A draft makes no tag.
2. `scripts/release-publish.py` downloads the packages of the draft, verifies the attestation, computes the sums itself and compares them with `SHA256SUMS`, writes `lua/querent/release.lua` into a commit on top of what was built, pushes it as a branch, asks, publishes the draft with that commit as its target, which creates the tag there, and moves `main` to it. It can be run again after any failure. It checks the name that each package was attested under and the kind of program inside, looks again right before publishing that the draft is as it was, and afterwards that the tag knows the sums of what the release holds. A release that was published by hand does not, and is lost; the draft's title says not to.

So somebody who installs a tag with `vim.pack` gets the program of that tag, and a release that was changed afterwards, or a server in between, can't get a program started. It doesn't protect against whoever can change the repository, who can change the plugin itself.

**Installing.** `:Querent install` reads `release.lua` from the disk, not what Neovim has loaded before an update. It downloads into a new folder next to the place, over HTTPS only and without the user's `.curlrc`, checks the sum before anything is unpacked, unpacks only the names that it expects, asks the program for its version, and then moves the files, the program last. After any failure what was there before is still there. It waits at most 10 seconds for the program to say its version or what its engine does. It refuses a release whose `REQUESTS` is lower than the plugin's, and then offers `build` and the releases. `:Querent build` puts what `cargo` has built into the same place in the same way, so that a link there always leads to the right program.

**The engine of before** keeps running after an update. Nothing ends it by itself, because that rolls back the transactions of others. `:Querent stop` says so, says how many sessions and clients there are, and asks. `querent stop` ends an engine that does not answer for 10 seconds by a signal, after making sure that the process is that engine. The plugin also says when `QUERENT_DEMO` is set but the engine that runs has no demo.

**Licenses.** `scripts/release-licenses.py` names every crate that `cargo metadata` links into the program for that target, with its license files, and stops at a license that it doesn't know to go with MIT. It adds `THIRD_PARTY.md`, musl for Linux, and the notices that the compiler brings for its standard library.

The `*.tar.gz` of the same files is the same byte for byte, so that two runs of the workflow differ only if their programs do.

**GitHub.** `check.yml` runs on each push to `main` and each pull request with a token that can only read, no secrets and no cache. Linux has all databases of `compose.yaml` but Oracle. macOS has no Docker, so only PostgreSQL from Homebrew, for the tests of the plugin. In the workflow of a release, the job that makes the draft and the one that looks for one may write, and neither runs code of the repository.

## Testing

- The demo driver is a small in-memory database with fixed tables. It can stream many rows, take its time, fail, and report notices, so the engine, protocol, plugin and agent tools can be tested without Docker. An engine that runs with `QUERENT_DEMO=1` has the connection `demo`. With `QUERENT_DEMO=test` it also has `test-postgres`, and later one for each of the other test databases.
- Nothing in a test opens the window that asks for Touch ID or the password. How that is made sure stands in "Approving changes".
- The tests of the plugin run in Neovim itself. Its files run side by side, each with an engine and a database of its own. Each test starts another Neovim in a terminal, presses keys and reads the screen, with the program that trusts its callers and a clipboard of its own. Keys always arrive 15 ms late, as they can on a busy computer. So a test that doesn't wait for what its keys do fails every time, not now and then.
- An SSH server runs in Docker at 127.0.0.1:22229. Behind it, `localhost:5432` is the PostgreSQL below. Its user `querent` gets in with any key, `typed` with the password `querent`, and `closed` may not forward ports. Tests give `ssh` only files of their own, and one of them checks with `ssh -G` that nothing of the user's is left.
- Real databases run in Docker, bound to 127.0.0.1: PostgreSQL 54329, MySQL 33069, MariaDB 33079, Redis 63799, Oracle 15219. The user, password and database are all `querent`. `scripts/check.sh` runs the tests of `querent-mysql` twice, the second time against MariaDB with `QUERENT_TEST_MYSQL_PORT=33079`. PostgreSQL also accepts TLS, with a certificate for `localhost` only; `select pg_read_file('/tls/ca.pem')` returns the certificate to trust.
- `scripts/test-oracle.sh` runs all tests of `querent-oracle` in the virtual machine, also those that `scripts/check.sh` leaves out. It starts a server that listens for urgent bytes, which the usual one doesn't.
