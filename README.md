# Querent

Safe access to databases for Neovim, AI agents and the shell.

> [!WARNING]
> This is early work. So far it keeps connections in encrypted files and runs statements on PostgreSQL from the shell. The Neovim plugin and the tools for AI agents are still missing.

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
4. SQL language server. Done.
5. Read-only tools for agents. In progress.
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

## Development

`scripts/test-db.sh up` starts PostgreSQL, MySQL and Oracle in Docker for the tests, which downloads about 1.6 GB the first time, and `scripts/check.sh` runs everything that has to pass. Tests that could harm a computer run in a virtual machine, with `scripts/vm.sh`. The rules for the code are in [CLAUDE.md](CLAUDE.md).

## License

[MIT](LICENSE)
