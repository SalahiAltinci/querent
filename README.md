# Querent

Safe access to databases for Neovim, AI agents and the shell.

> [!WARNING]
> This is early work and not ready to use. So far it only talks to a small demo database.

Querent is a Neovim plugin and a background program, the engine. The engine holds the connections and the passwords. Neovim, Claude Code and your shell all go through it, so you unlock your passwords once, and the rules for AI agents are kept in a place that the agent doesn't control. The name means "one who asks".

## What it will do

- **In Neovim:** a tree of tables and other objects, running the statement under the cursor, results in a split, and editing rows as text. Completion and error marks come from a built-in language server.
- **For AI agents:** tools over MCP that can only read. Agents see how the tables are built, and they see rows only if you allow it for that connection.
- **Passwords:** one encrypted file for each connection, which your SSH key opens. To use a connection on a server, add the key of that server to it.
- **Databases:** PostgreSQL first, then Oracle, MySQL, SQLite and Redis.

The rules for agents stop accidents, and agents that behave. They don't stop a program on your computer that sets out to hide what it is, because it could read your files anyway.

[The design](docs/design.md) explains how all of this works, and why.

## Status

1. Foundation: the engine, the protocol and the `querent` command. Built, and waiting for its review on the branch [`foundation`](https://github.com/SalahiAltinci/querent/tree/foundation).
2. Connection files
3. PostgreSQL
4. SQL language server
5. Read-only tools for agents
6. Neovim plugin
7. Oracle
8. MySQL, SQLite and Redis
9. SSH tunnels, and use from servers
10. Query plans, comparing schemas, import and export
11. Packages to install

The code refers to these numbers, for example as "task 4".

## Try the demo

You need [Rust](https://rustup.rs). It has only been built and tested on macOS so far.

```sh
git clone --branch foundation https://github.com/SalahiAltinci/querent
cd querent
export QUERENT_DEMO=1
cargo run -- run demo "select * from customers"
cargo run -- stop
```

The first `cargo run` also starts the engine, which stays in the background. `stop` ends it. Otherwise it ends by itself after 30 minutes without clients.

## Development

`scripts/test-db.sh up` starts PostgreSQL in Docker for the tests, and `scripts/check.sh` runs everything that has to pass. The rules for the code are in [CLAUDE.md](CLAUDE.md).

## License

[MIT](LICENSE)
