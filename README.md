# Querent

Safe access to databases for Neovim, AI agents and the shell.

> [!WARNING]
> This is early work. So far it works with PostgreSQL, Oracle, MySQL, MariaDB, SQLite and Redis: in Neovim, from the shell, and for AI agents that read and that ask you for changes.

Querent is a Neovim plugin and a background program, the engine. The engine holds the connections and the passwords. Neovim, Claude Code and your shell all go through it, so you unlock your passwords once, and the rules for AI agents are kept in a place that the agent doesn't control. The name means "one who asks".

## What it will do

- **In Neovim:** a list of all connections with their tables and other objects, running the statement under the cursor, results in tabs, editing rows as text, values for parameters such as `:id`, and a history. Completion and error marks come from a built-in language server.
- **For AI agents:** tools over MCP that can only read. Agents see how the tables are built, and they see rows only if you allow it for that connection. Where you allow it, they can ask you for a change, which runs only after you have seen it and used Touch ID or your password.
- **Passwords:** one encrypted file for each connection, which your SSH key opens. To use a connection on a server, add the key of that server to it.
- **Databases:** PostgreSQL, Oracle, MySQL, MariaDB, SQLite and Redis. None of them needs a client library. Oracle was only tested with version 26ai.

The rules for agents stop accidents. They aren't a wall: [some ordinary work of an agent gets around them](#what-the-rules-for-agents-dont-stop), and a program on your computer that sets out to hide what it is could read your files anyway.

[The design](docs/design.md) explains how all of this works, and why.

## Install

You need Neovim 0.12 or later, `git`, with which Neovim's plugin manager fetches plugins, macOS or Linux, and an SSH key of the type Ed25519 or RSA, which protects your passwords. If you have none, `ssh-keygen -t ed25519` makes one.

Put this into your `init.lua`, which is usually `~/.config/nvim/init.lua`:

<!-- install-line -->
```lua
vim.pack.add({ 'https://github.com/SalahiAltinci/querent' })
```
<!-- /install-line -->

Start Neovim again, agree to the installation of the plugin if it asks, and run:

```vim
:Querent install
```

This downloads the finished program for your computer, for macOS and Linux on ARM and Intel processors, checks it against the SHA-256 sum that came with the plugin, and keeps it as `bin/querent` in the folder of the plugin. It needs `curl`, `tar`, and `sha256sum` or `shasum`, and downloads about 8 MB.

<!-- no-release-yet -->
> [!NOTE]
> There is no release yet. Until there is one, use `:Querent build`, which builds the program on your computer. It needs [Rust](https://rustup.rs) and takes some minutes.
<!-- /no-release-yet -->

## The first ten minutes

**Look around without a database.** Quit Neovim and start it with `QUERENT_DEMO=1 nvim`. It has a small database called `demo`, kept in memory. Do this first: the program in the background keeps running, and one that was started without the demo has none. `:Querent stop` ends it.

1. `:Querent` shows the list of connections at the left.
2. Go to `demo` and press `Enter` to see its tables, and `c` to open a file in which to write SQL for it.
3. Type `select * from customers` and, outside of insert mode, press `Enter`. The rows appear below.
4. `g?` shows the keys of the window that you are in, and `:help querent` explains everything.

**Connect to your own database.** In the list of connections press `a`. A small window asks for the kind of database, the host, the user and the password, and what AI agents may see. Instead of the host you can paste an address such as `postgres://me@db:5432/shop`. At the end it offers to test the connection. Then `Enter` and `c` as above. A connection that you mark as production has a red bar, and asks before each statement that may change something.

The demo stays in the list while the program in the background still runs with it. It ends by itself after 30 minutes without a Neovim, or with `:Querent stop`. If something doesn't work, `:checkhealth querent` says what is missing.

**Use it in the shell too.** The same program is a command line. Link it into a folder that is on your `PATH`:

```sh
mkdir -p ~/.local/bin
ln -s ~/.local/share/nvim/site/pack/core/opt/querent/bin/querent ~/.local/bin/querent
querent run shop "select 1"        # `shop` is the name that you gave your connection
```

`:Querent build` puts the program into the same place. For AI agents, see [below](#let-an-ai-agent-look-into-a-database): `claude mcp add --scope user querent -- ~/.local/bin/querent mcp`.

**Update.**

1. `:lua vim.pack.update({ 'querent' })`. A window shows what would change. Run `:write` there to agree, or `:quit` to leave everything as it is.
2. Start Neovim again.
3. `:Querent install`, or `:Querent build` if you build the program yourself.
4. A program from before keeps running in the background. `:Querent stop` ends it, after saying what ends with it: the open transactions of everybody who uses it are rolled back.

## Status

1. Foundation: the engine, the protocol and the `querent` command. Done.
2. Connection files. Done.
3. PostgreSQL. Done.
4. SQL language server. Done.
5. Read-only tools for agents. Done.
6. Neovim plugin. Connections, running, results, editing rows, values for parameters, the history, and sorting and filtering a result are done. Agents can ask for changes, which you approve in a terminal so far, not in Neovim.
7. Oracle. Done.
8. MySQL, SQLite and Redis. Done.
9. SSH tunnels, and use from servers. Done.
10. Query plans, formatting, export and import are done. Comparing schemas is not.
11. Packages to install, and tests on GitHub. Done, but nothing is released yet.

The code refers to these numbers, for example as "task 4".

## Try the demo

You need [Rust](https://rustup.rs). It is built and tested on macOS and on Linux, both on ARM processors, see [Linux](#linux) for others.

```sh
git clone https://github.com/SalahiAltinci/querent
cd querent
export QUERENT_DEMO=1
cargo run -- run demo "select * from customers"
cargo run -- stop
```

The first `cargo run` also starts the engine, which stays in the background. `stop` ends it. Otherwise it ends by itself after 30 minutes without clients.

## Connect to a database

You need an SSH key of the type Ed25519 or RSA. Querent uses `~/.ssh/id_ed25519`, or the file that `QUERENT_SSH_KEY` names.

```sh
unset QUERENT_DEMO
cargo run -- connection add shop
cargo run -- connection test shop
cargo run -- run shop "select version()"
```

`add` asks for the kind of the database, the host, the user, the password and what AI agents may see. Instead of the host you can paste a whole address, such as `postgres://me@db:5432/shop` or the `jdbc:` address that DataGrip shows, and it only asks for the rest. Up goes back a question, Esc leaves. At the end it offers to test the connection. For SQLite it only needs the path of the file, and Redis takes one command where the others take a statement, as in `run cache "get greeting"`. If your SSH key has a passphrase, the engine asks for it once and then keeps the key open until it ends.

```sh
cargo run -- explain shop "select * from orders where customer_id = 1"
```

shows how the database would run a statement, without running it. `--analyze` runs it and shows what it took.

## Come over from DataGrip

```sh
cargo run -- connection import datagrip path/to/project
```

takes over the data sources of a DataGrip or IntelliJ project, or of DataGrip's own settings folder. Without a path it says where these folders usually are. It shows what it found, lets you choose, and asks for each password: they are in your Keychain or a KeePass file, which Querent never opens. SSH servers are often only in DataGrip's settings folder, so name that one too.

## Reach a database through SSH

For a database that only another machine can reach, answer the question of `connection add` for an SSH server. It takes what you would type after `ssh`, such as `me@server`, `server:2222` or a name from your `~/.ssh/config`. The host of the database is meant as that machine sees it: for a database on the SSH server itself, it is `localhost`.

Querent uses the `ssh` of your system, with your configuration, your keys and your ssh-agent. It never asks in the background. When the server is new to you, or wants a password, a code or the passphrase of a key that isn't in your ssh-agent, sign in at a terminal:

```sh
cargo run -- connection login shop
```

The connection to the server then stays open while you use a database behind it, and 30 minutes longer. When your computer has slept, the next statement makes a new connection to the server. Only if the server wants a password or a code, you have to sign in again.

The encryption of SSH ends at the SSH server. If you don't trust the way from there to the database, or that server itself, set `tls` to `verify-full`.

## Use it on a server

There are two ways to use your connections while you work on another machine.

**An engine on the server.** Build or copy `querent` there. The server needs an SSH key of its own (`ssh-keygen -t ed25519`). On your computer, give that key access to a connection and copy the file:

```sh
querent connection share shop --key server.pub    # the public key of the server
ssh server mkdir -p .config/querent/connections
scp ~/.config/querent/connections/shop.age server:.config/querent/connections/
```

Everything works there as at home. If the connection goes through an SSH server itself, your server also needs to get in there: a key that it accepts, and an entry in `~/.ssh/known_hosts`, which `querent connection login shop` adds after a question. The password is then readable for everybody who gets that key, also the administrator of the server. `connection unshare` doesn't change copies, so change the password of the database afterwards.

**The engine on your computer.** No password leaves your computer, but everybody on the server counts as an AI agent, also you: only reading, and only connections whose `agents` allows it. For a change, `querent request` asks you on your own computer, see [below](#let-an-ai-agent-ask-for-a-change). Nothing can prove to your engine that it is you and not an agent on that server. Start the engine with any command, such as `querent unlock`, then:

```sh
ssh -R /home/me/querent.sock:$HOME/.local/state/querent/engine.sock server
export QUERENT_SOCKET=/home/me/querent.sock      # on the server
querent run shop "select 1"
```

Querent never asks for your passphrase there, so unlock on your own computer. The administrator of the server can use that socket too, for as long as you are connected. Delete `querent.sock` there before you connect again, because `ssh` doesn't. Choose a folder that only you can write to: whoever puts a socket there first sees your SQL and can answer with rows of their own. The engine still ends after 30 minutes without clients, and nobody can start it from the server.

## Tables into files and back

```sh
querent export shop orders -o orders.csv
querent export shop "select * from orders where total > 100" -o large.jsonl
querent import shop orders orders.csv
querent import shop new_table orders.csv --create
```

- The formats are `csv`, `tsv`, `json` and `jsonl`, and for an export also `insert` (`.sql`), which `psql`, `mysql`, `sqlplus` or `sqlite3` run. A table can have any size: the rows go straight through.
- An import shows first what goes where, which values don't fit, and how many rows there are. Then it asks. All rows go in, or none.
- Nothing is guessed. A file from Excel may need `--decimal-comma`, `--dates day-first` or `--encoding windows-1252`. The import has then tried which of them fits, says so, and asks whether to read the file again like that.
- For Excel, export with `--excel`, and for a German or Turkish one with `--excel --decimal-comma`. A text that begins with `=` is a formula to a spreadsheet; `--no-formulas` prevents that.
- `querent export --help` and `querent import --help` have the rest. AI agents can use neither.

## Linux

The finished programs that `:Querent install` downloads run on every distribution. Building needs Rust and a C compiler (`apt install gcc libc6-dev`), and SSH tunnels need `ssh` (`apt install openssh-client`). A normal build runs only on distributions that are as new as the one it was built on. This one has everything inside and runs on older ones too:

```sh
sudo apt install musl-tools
rustup target add x86_64-unknown-linux-musl       # or aarch64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

## Use it in Neovim

[Install](#install) it first. With a copy of the repository instead of `vim.pack`, use `vim.opt.runtimepath:prepend('/path/to/querent')`. Then `vim.pack` doesn't make the index of the help: `:Querent install` and `:Querent build` do, or run `:helptags /path/to/querent/doc`.

`:Querent` shows your connections, and `:que` is short for it: `:que build` is `:Querent build`. `a` adds one, `Enter` opens it, and `c` opens a file in which to write SQL for it. There, `Enter` runs the statement under the cursor and the rows appear below. In the rows, `S` sorts by a column, as a click on its name does, `f` opens a line for a condition, `i` changes a value, `s` writes a new one, `o` adds a row, `dd` deletes one, and `Ctrl-S` or `:w` shows the SQL for it and saves after a yes. `g?` shows the keys of each window, and `:help querent` explains everything, also what is different from DataGrip.

- `gh` lists what has run before and puts it back into the file.
- `:id`, `?` and `$1` in a statement ask for their values before it runs.
- `Ctrl-J` runs the statement while you type.
- `gd` on a table shows it in the list of connections.
- In the rows, `K` shows one row from top to bottom, and `gd` goes to the row that a foreign key points to. `Backspace` comes back.
- `:Querent explain` shows how the database would run the statement, and `:Querent explain analyze` runs it and shows where the time goes.
- The next day, `:Querent` and `Enter` bring your files back.

`g=` formats the statement under the cursor or the selection, `:Querent format` the whole file, `gq` works too, and `querent format file.sql` does the same in a shell, see `:help querent-format`. It changes nothing but blanks, line breaks and, if you want, the case of keywords.

A key for the list is a line in your `init.lua`: `vim.keymap.set('n', '<Space>q', '<Cmd>Querent<CR>')`.

A connection that is marked as production has a red bar, and asks before each statement that may change something.

## Let an AI agent look into a database

`querent mcp` is an MCP server. For Claude Code:

```sh
cargo build --release
claude mcp add --scope user querent -- "$PWD/target/release/querent" mcp
```

`--scope user` adds it for all your projects. Without it, only Claude Code in the current folder has it.

The agent can list connections and tables, run statements that read, and look at query plans. For each connection you decide with `querent connection edit <name>` what agents may see:

- `none`: the connection doesn't exist for them.
- `schema`: tables, columns and the code of views and functions, but no rows. This is the default. Some data can be part of that: default values, the values of enums, conditions in checks, views and indexes, the bounds of partitions, comments, and about how many rows a table has. If there is a partition for each customer, the agent sees the names of your customers.
- `rows`: rows too.

Agents never get a password. Errors from connecting don't tell them the host or the user either, but with `rows` they can ask the database itself for that. A change takes effect at once. If your SSH key has a passphrase, you have to run `querent unlock` in a terminal first; an agent can't do it.

Give agents a database login of their own that can only read; `connection edit` asks for one. Each statement of an agent runs in a read-only transaction that is rolled back, but with your own login an agent can still end your other sessions or lock tables for up to 30 seconds. Querent refuses statements of agents with a login that is a superuser. On a connection marked as production, agents can only run what Querent recognizes for certain as a read. It refuses the rest, also some statements that would be harmless.

An agent with a shell can also start `querent` itself. Querent looks at the programs above it, and recognizes Aider, Amp, Auggie, Claude Code, Cline, Codex, Copilot CLI and the agent of VS Code, Crush, Cursor's agent, Droid, Gemini CLI, goose, Kilo Code, opencode and Qwen Code, and every agent that sets the variable `AI_AGENT`. Below one of them the same rules hold, and most commands under `querent connection` don't work. If Querent takes you for an agent by mistake, for example in a terminal that an agent has opened, the message says why. A new terminal helps.

What an agent reads can contain instructions that somebody else has written into a table. Querent marks everything from a database as data, but the agent has to respect that. Think twice before you combine access to rows from strangers with tools that can do damage.

### Let an AI agent ask for a change

This needs an engine on a Mac. Answer `ask` at the question "Agents may ask you for changes" of `querent connection edit <name>`. Then keep this open in a terminal of its own while the agent works:

```sh
querent approve
```

When the agent wants to change something, this shows the database, what each statement does, the statements themselves and the agent's reason. `a` approves, `n` refuses, `w` refuses with a word to the agent, `p` shows the plan, `s` silences all agents. What you have refused with `n` can't be asked for again for ten minutes, unless you press `o` while nothing waits. After `a`, macOS asks for Touch ID or your password in a window of its own.

**Approve only what you would run yourself after reading the whole statement in the terminal: the window names what Querent recognizes, but triggers, rules and functions can do more, and your proof runs it with your full login.**

**Read that window, because only it counts.** Any program of yours, also an agent, can write into any terminal and change what stands there, but not in the window. It says what happens before it quotes the agent:

- `delete 2 rows of “customers”`: Querent has counted them. If the statement then changes more, everything is undone.
- `delete EVERY ROW of “customers”`: none is left, also when there is a condition.
- `MAYBE ALL`: Querent couldn't count the rows, so it can be every one.
- `MAYBE MORE`: this can change more than Querent can tell. The terminal says why, for example that the table has rules. Read the statement as if nobody had explained it.
- `and the rows of “nodes” below them`: the table refers to itself, and these rows go too. Querent doesn't know how many.
- `with its triggers`, or `call the function “x”`: something runs that Querent names but doesn't know.

If that isn't what you want, cancel. Then all statements run once, in one transaction where the database can do that, with your own login, and the agent hears how many rows they changed.

With MySQL and MariaDB, give your user the right `TRIGGER`, otherwise every question says `MAYBE MORE`: these databases don't show triggers to anybody else. `querent connection test <name>` tells you whether it is missing, and the `grant` for it.

`querent approve --try` shows you that window once, and nothing runs. Querent never sees your password. Be careful with it:

- A window that asks for the password when you haven't just pressed `a` isn't from Querent.
- Two windows, or one that vanishes while you type, mean that something is wrong. Stop typing, and change your password.
- Don't run `querent approve` in a `tmux` or in a terminal of Neovim that the agent can reach. It could press the keys there.

This doesn't protect you when you agree without reading. Querent also can't tell what your own login has no right to see, such as a key in somebody else's table that leads to yours, or what somebody else changes in the database in the very last moment. MySQL, MariaDB and Oracle save by themselves at statements such as `create table`, Redis can't undo anything, and `vacuum` or `create index concurrently` in PostgreSQL run without a transaction; `querent approve` tells you before.

### What the rules for agents don't stop

Querent sees an agent only when the agent, or something that it has started, runs `querent`. In these cases it takes the agent for you, and everything works that you may do yourself, without a request:

- The agent isn't on the list above and doesn't set `AI_AGENT`.
- Something that you have started runs `querent` for the agent. That happens in ordinary work: the agent sends a command to your Neovim from its terminal (`nvim --server $NVIM --remote-expr`), opens a window in your `tmux`, uses `docker exec`, or changes a script that your file watcher or a Git hook runs.
- The agent hides on purpose.

This protects you even then:

- **A passphrase on your SSH key.** Without one, every program that you run can decrypt the connection files, with or without Querent. `ssh-keygen -p -f ~/.ssh/id_ed25519` adds one. The engine keeps the key open after `querent unlock`, until it ends.
- **`access = "read-only"`** for connections where a mistake would be bad. The database then refuses writes from everybody, also from you. To change it back, one needs your SSH key, and its passphrase if it has one.
- **A login of its own for agents that can only read.** It doesn't help against an agent that Querent doesn't recognize, but for all others the database itself is the limit.

## Development

`scripts/test-db.sh up` starts PostgreSQL, MySQL, Oracle and an SSH server in Docker for the tests, which downloads about 1.6 GB the first time, and `scripts/check.sh` runs everything that has to pass, which also needs Neovim. Tests that could harm a computer run in a virtual machine, with `scripts/vm.sh`. The rules for the code are in [CLAUDE.md](CLAUDE.md).

## License

[MIT](LICENSE)
