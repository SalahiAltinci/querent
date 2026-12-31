# Querent

Safe access to databases for Neovim, AI agents and the shell.

> [!WARNING]
> This is early work. So far it keeps connections in encrypted files, runs statements on PostgreSQL from the shell, and lets AI agents read there. The Neovim plugin is still missing.

Querent is a Neovim plugin and a background program, the engine. The engine holds the connections and the passwords. Neovim, Claude Code and your shell all go through it, so you unlock your passwords once, and the rules for AI agents are kept in a place that the agent doesn't control. The name means "one who asks".

## What it will do

- **In Neovim:** a tree of tables and other objects, running the statement under the cursor, results in a split, and editing rows as text. Completion and error marks come from a built-in language server.
- **For AI agents:** tools over MCP that can only read. Agents see how the tables are built, and they see rows only if you allow it for that connection.
- **Passwords:** one encrypted file for each connection, which your SSH key opens. To use a connection on a server, add the key of that server to it.
- **Databases:** PostgreSQL first, then Oracle, MySQL, SQLite and Redis.

The rules for agents stop accidents, and agents that behave. They don't stop a program on your computer that sets out to hide what it is, because it could read your files anyway.

[The design](docs/design.md) explains how all of this works, and why.

## Status

1. Foundation: the engine, the protocol and the `querent` command. Done.
2. Connection files. Done.
3. PostgreSQL. Done.
4. SQL language server. In progress.
5. Read-only tools for agents. Done.
6. Neovim plugin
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

## Let an AI agent look into a database

`querent mcp` is an MCP server. For Claude Code:

```sh
cargo build --release
claude mcp add querent -- "$PWD/target/release/querent" mcp
```

The agent can list connections and tables, run statements that read, and look at query plans. For each connection you decide with `querent connection edit <name>` what agents may see:

- `none`: the connection doesn't exist for them.
- `schema`: tables, columns and the code of views and functions, but no rows. This is the default.
- `rows`: rows too.

Agents never get a password. Errors from connecting don't tell them the host or the user either, but with `rows` they can ask the database itself for that. A change takes effect at once. If your SSH key has a passphrase, you have to run `querent unlock` in a terminal first; an agent can't do it.

Give agents a database login of their own that can only read; `connection edit` asks for one. Each statement of an agent runs in a read-only transaction that is rolled back, but with your own login an agent can still end your other sessions or lock tables for up to 30 seconds. Querent refuses statements of agents with a login that is a superuser. On a connection marked as production, agents can only run what Querent recognizes as a plain read. Until the SQL language server is done, that is nothing.

An agent with a shell can also start `querent` itself. Querent looks at the programs above it, and recognizes Aider, Claude Code, Codex, Copilot CLI, Crush, Cursor's agent, Gemini CLI, goose, opencode and Qwen Code. Below one of them the same rules hold, and most commands under `querent connection` don't work. If Querent takes you for an agent by mistake, for example in a terminal that an agent has opened, the message says why. A new terminal helps.

This doesn't stop an agent that hides on purpose, for example behind a `tmux` that you have started, `cron` or `ssh`. If your SSH key has no passphrase, such a program can also decrypt the files without Querent.

What an agent reads can contain instructions that somebody else has written into a table. Querent marks everything from a database as data, but the agent has to respect that. Think twice before you combine access to rows from strangers with tools that can do damage.

## Development

`scripts/test-db.sh up` starts PostgreSQL in Docker for the tests, and `scripts/check.sh` runs everything that has to pass. Tests that could harm a computer run in a virtual machine, with `scripts/vm.sh`. The rules for the code are in [CLAUDE.md](CLAUDE.md).

## License

[MIT](LICENSE)
