# Querent

Safe access to databases for Neovim, AI agents and the shell.

> [!WARNING]
> This is early work. So far it works with PostgreSQL only: in Neovim, from the shell, and for AI agents that read. Editing rows in Neovim is still missing.

Querent is a Neovim plugin and a background program, the engine. The engine holds the connections and the passwords. Neovim, Claude Code and your shell all go through it, so you unlock your passwords once, and the rules for AI agents are kept in a place that the agent doesn't control. The name means "one who asks".

## What it will do

- **In Neovim:** a list of all connections with their tables and other objects, running the statement under the cursor, results in tabs, and editing rows as text. Completion and error marks come from a built-in language server.
- **For AI agents:** tools over MCP that can only read. Agents see how the tables are built, and they see rows only if you allow it for that connection.
- **Passwords:** one encrypted file for each connection, which your SSH key opens. To use a connection on a server, add the key of that server to it.
- **Databases:** PostgreSQL first, then Oracle, MySQL, SQLite and Redis.

The rules for agents stop accidents. They aren't a wall: [some ordinary work of an agent gets around them](#what-the-rules-for-agents-dont-stop), and a program on your computer that sets out to hide what it is could read your files anyway.

[The design](docs/design.md) explains how all of this works, and why.

## Status

1. Foundation: the engine, the protocol and the `querent` command. Done.
2. Connection files. Done.
3. PostgreSQL. Done.
4. SQL language server. Done.
5. Read-only tools for agents. Done.
6. Neovim plugin. Connections, running and results are done, editing rows and approving the writes of agents are not.
7. Oracle
8. MySQL, SQLite and Redis
9. SSH tunnels, and use from servers
10. Query plans, comparing schemas, import and export
11. Packages to install

The code refers to these numbers, for example as "task 4".

## Try the demo

You need [Rust](https://rustup.rs). It is built and tested on macOS and on Linux, both on ARM processors.

```sh
git clone https://github.com/SalahiAltinci/querent
cd querent
export QUERENT_DEMO=1
cargo run -- run demo "select * from customers"
cargo run -- stop
```

The first `cargo run` also starts the engine, which stays in the background. `stop` ends it. Otherwise it ends by itself after 30 minutes without clients.

## Connect to PostgreSQL

You need an SSH key of the type Ed25519 or RSA. Querent uses `~/.ssh/id_ed25519`, or the file that `QUERENT_SSH_KEY` names.

```sh
unset QUERENT_DEMO
cargo run -- connection add shop
cargo run -- connection test shop
cargo run -- run shop "select version()"
```

`add` asks for the host, the user, the password and what AI agents may see. If your SSH key has a passphrase, the engine asks for it once and then keeps the key open until it ends.

## Use it in Neovim

You need Neovim 0.12 or later and Rust. In your `init.lua`:

```lua
vim.pack.add({ 'https://github.com/SalahiAltinci/querent' })
```

Then run `:Querent build` once, which takes some minutes. With a copy of the repository instead, `vim.opt.runtimepath:prepend('/path/to/querent')` does the same.

`:Querent` shows your connections. `a` adds one, `Enter` opens it, and `c` opens a file in which to write SQL for it. There, `Enter` runs the statement under the cursor and the rows appear below. `g?` shows the keys of each window, and `:help querent` explains everything. A connection that is marked as production has a red bar, and asks before each statement that may change something.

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

### What the rules for agents don't stop

Querent sees an agent only when the agent, or something that it has started, runs `querent`. In these cases it takes the agent for you, and everything works that you may do yourself:

- The agent isn't on the list above and doesn't set `AI_AGENT`.
- Something that you have started runs `querent` for the agent. That happens in ordinary work: the agent sends a command to your Neovim from its terminal (`nvim --server $NVIM --remote-expr`), opens a window in your `tmux`, uses `docker exec`, or changes a script that your file watcher or a Git hook runs.
- The agent hides on purpose.

This protects you even then:

- **A passphrase on your SSH key.** Without one, every program that you run can decrypt the connection files, with or without Querent. `ssh-keygen -p -f ~/.ssh/id_ed25519` adds one. The engine keeps the key open after `querent unlock`, until it ends.
- **`access = "read-only"`** for connections where a mistake would be bad. The database then refuses writes from everybody, also from you. To change it back, one needs your SSH key, and its passphrase if it has one.
- **A login of its own for agents that can only read.** It doesn't help against an agent that Querent doesn't recognize, but for all others the database itself is the limit.

## Development

`scripts/test-db.sh up` starts PostgreSQL, MySQL and Oracle in Docker for the tests, which downloads about 1.6 GB the first time, and `scripts/check.sh` runs everything that has to pass, which also needs Neovim. Tests that could harm a computer run in a virtual machine, with `scripts/vm.sh`. The rules for the code are in [CLAUDE.md](CLAUDE.md).

## License

[MIT](LICENSE)
