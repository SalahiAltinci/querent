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
- `production`: when true, a statement that may write needs a confirmation from the user.

A profile with a tunnel is refused until task 9 builds tunnels. Connecting directly instead could send the password to another host.

Host, user and password always travel together. No code path combines a password from one place with a host from another, because an edited host would then receive the password.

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
- Files have mode 0600, folders 0700. Writing goes to a temporary file in the same folder, then renames. It fails when the file isn't the one any more that was read before. Every change of a file or a name locks the folder `connections`, then the folder of the target if the file is a link. Folders and files that other users can write to are refused, also for reading. This looks at the owner and the mode, not at access control lists.
- A file can be a link, as with many dotfile managers. A change goes to its target and `remove` deletes only the link. `add` refuses a name that is taken, also by a link to nowhere. Only regular files of at most 1 MB are read.
- `querent connection edit <name> --stdin` replaces a connection with a text, for example the changed output of `show`. It is the way to values that have no question. It keeps the readers, and it keeps passwords and options that the text doesn't mention, because `show` can't print them, and says so. An empty text removes one.
- The commands under `querent connection` work on the files themselves and ask for the passphrase each time, because the engine never hands out a password. Only `list` and `test` ask the engine, and only these two work for an agent. No command prints a password: `show` names the options without their values, and leaves out a host that is a URL and other values that look like they contain a password.
- The allocator of the `querent` program wipes every block of memory that is freed, because `age`, `toml` and `rpassword` leave copies of passwords and keys behind. Reading a million rows of the demo takes about 5 percent longer with it. The engine and all commands that touch a password turn off core dumps. Copies on the stack and in swap space stay possible.
- The private key defaults to `~/.ssh/id_ed25519`, `QUERENT_SSH_KEY` overrides it. ssh-agent can't decrypt, so the key file itself is needed. An engine keeps the open key. When a file isn't encrypted for it and another key is at the path by now, it forgets the old one and counts as locked. ECDSA and hardware keys don't work with age and get a clear error.
- The `age` crate marks SSH recipients as deprecated, because they are not safe against future quantum computers. This was decided on purpose: these are passwords that can be changed, and the SSH key is what the user already has everywhere. Allow the deprecation in one module only.

## Engine lifecycle

- State folder: `$QUERENT_STATE_DIR`, else `$XDG_STATE_HOME/querent`, else `~/.local/state/querent`, mode 0700. It holds `engine.sock` (0600), a lock file and the log.
- Config folder: `$QUERENT_CONFIG_DIR`, else `$XDG_CONFIG_HOME/querent`, else `~/.config/querent`.
- `QUERENT_SOCKET` points clients at another socket and turns off starting an engine. Forwarding over SSH uses this.
- These variables hold absolute paths, because the engine runs in another folder than its clients.
- Everybody shares one engine, whoever has started it, and an agent often has another environment than the user. So:
  - A client starts the engine with `HOME`, `QUERENT_DEMO` and its state folder, config folder and key, and nothing else. In particular, `SSL_CERT_FILE` has no effect on it. Whoever needs other certificates sets `ca-file`, and what a later task needs, such as `SSH_AUTH_SOCK`, has to be added on purpose.
  - A client says which config folder and key it would use. If the engine uses others, the answer to `initialize` is an error that names both and what to do. `querent lsp` asks this before it starts to copy, because the editor doesn't know the paths.
  - The engine keeps the sandbox of whoever has started it, and nothing can take that away. At its start it looks whether it can see the processes above itself. If not, it would take everybody for an agent, and says so in the log and in `querent status`. If an agent has started it, `querent status` says that too, and so does the hint of the user's error when a server can't be reached.
  - `querent stop` always works for a person: when the engine refuses because it takes them for an agent, the program ends it with a signal. Before that, it looks at itself, and makes sure that the process at the other end of the socket is called `querent engine` and that the lock of the state folder is taken. It never does this behind `QUERENT_SOCKET`.
- A client that finds no engine starts `querent engine` detached and waits for the socket. Two clients that start at the same time end up with one engine; the lock file decides. The lock file stays when the engine ends.
- macOS allows 104 bytes for the path of a socket. A longer path is an error that says so and names `QUERENT_STATE_DIR`.
- The log holds no SQL, no rows and no texts of database errors, because all of them can contain secrets. It takes only messages from Querent's own crates, because some database libraries log every statement. It does name connections, also those with `agents = "none"` once the user opens them, and an agent that can read the user's files can read that.
- The engine accepts only peers with its own user id, and clients refuse an engine of another user.
- Each session belongs to one client. When the client goes away, its running statement is cancelled, its transaction rolled back and its sessions closed.
- A statement that ignores cancelling for 30 seconds loses its connection.
- The engine exits after 30 minutes without clients.
- When the engine is stopped, its sessions get 10 seconds to roll back. The connection that has sent `querent/shutdown` ends last, when the next engine can start. `querent stop` waits for that, and a client that starts an engine waits up to 30 seconds for the one before to end.

## Protocol

JSON-RPC 2.0 with the framing of the Language Server Protocol (`Content-Length` headers), so that Neovim's language server client can speak it without extra code. `querent lsp` copies bytes between stdio and the socket and starts the engine if needed.

A connection begins with the usual `initialize`. `initializationOptions` carries `{"client": "editor" | "agent" | "cli", "protocol": 1}`. A missing `client` means `editor`. A missing `protocol` means that the client uses only the Language Server Protocol. `configDir` and `sshKey` are the files that the client would use, see "Engine lifecycle"; they are left out for an engine behind `QUERENT_SOCKET`. The result carries `experimental.querent = {"protocol": 1, "version": "...", "requests": 1}`. `requests` grows with every new request or field, so a client can tell an engine that is too old from its version alone; add to it with each change of this table. A protocol mismatch is an error that says to run `querent stop`. `querent/shutdown` therefore works without `initialize`, in every version. All other requests before `initialize` fail with `-32600`.

Requests, all with camelCase fields:

| Method | Parameters | Result |
|---|---|---|
| `querent/status` | | `version`, `pid` (0 for an agent), `uptimeSeconds`, `clients`, `sessions`, `locked`, `requests` as above, `agent` when the client counts as one: the reason, and `notes` about the engine for a person |
| `querent/unlock` | `passphrase` | |
| `querent/connections` | | `locked` and `connections`: the `name` of each, its `rules` (`kind`, `access`, `agents`, `production`) once unlocked, `agentLogin`, or the `problem` with its file |
| `querent/open` | `connection` | `session`, and the `version` of the connection file: a text that changes when somebody edits it |
| `querent/testAgentLogin` | `connection` | `exists`: whether agents have a login of their own. If so, it has worked. Only for the user. |
| `querent/close` | `session` | |
| `querent/run` | `session`, `sql` (one statement), `maxRows?`, `maxCell?`, `showCell?`, `confirmed?`, `connection?`, `version?` | see below |
| `querent/rows` | `result`, `offset`, `limit` | `rows` |
| `querent/cell` | `result`, `row`, `column` | `value`: one whole cell |
| `querent/export` | `result`, `format` (`csv`, `json` or `insert`), `offset?`, `limit?`, `withoutHeader?` | `text`, `rows`, and `cut`: how many values lack their end. `insert` needs a `table`, see below. At most 16 MB, more is an error. |
| `querent/release` | `result` | |
| `querent/catalog` | `connection`, `refresh?` | the catalog |
| `querent/outline` | `connection`, `refresh?`, `schema?` | The catalog with only the names of tables and views, for a tree. Without `schema`, the database's own schemas come empty. |
| `querent/relation` | `connection`, `schema`, `name` | `relation` as in the catalog, and `select`: a statement that reads all of it |
| `querent/definition` | `connection`, `object` | `sql` |
| `querent/attach` | `uri`, `connection` | Ties an editor buffer to a connection, for completion and checks. |
| `querent/statementAt` | `uri`, `position` | `range`, `text` and `class` (`read`, `write`, `schema`, `transaction` or `unknown`) of the statement at a position in a buffer, or null |
| `querent/statements` | `connection`, `text`, `position?` or `range?` | `statements` of the text, each as in `querent/statementAt` and with `everyRow` when an `update` or `delete` has no `where`; and the `rules` and the `version` of the connection as they are now. A `range` is split as if there was nothing around it. |
| `querent/shutdown` | | |

`querent/run` returns `result`, `columns`, `table` when each row is a row of one table or a part of it, the first 200 `rows`, `rowCount`, `truncated`, `affected`, `elapsedMs`, `notices` and `transaction` (`idle`, `open` or `failed`). For a statement that returns no rows, `result` and `columns` are null. The engine keeps up to `maxRows` rows (default 5,000) and at most 64 MB of one result, and hands out the rest through `querent/rows`. It keeps the last 20 results of a session, and at most 256 MB of them, until the session is closed. One answer carries at most about 8 MB of rows, so `rows` can hold fewer than asked for; go on from there until `rowCount`. The answer to `querent/run` can even come without any rows, when a single one is too large for a message: a statement that has run is always reported. Of the notices of one statement the engine keeps 1,000 and at most 1 MB, and the last one then says how many are missing.

PostgreSQL tells for a column which table it is from, but not which use of it: in `emp a join emp b`, `a.id` and `b.name` look like one row. So `table` is only there when all columns are from one table, none of them twice, and the statement names that table once. Whatever changes rows or follows a key has to look at it.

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
6. Errors carry the code, message, detail and hint of the database, and the position as a character offset into the statement, counted from 0. The kinds `unreachable`, `authentication`, `tls` and `noDatabase` are only for `connect`, where the engine explains them in its own words. A function in the database can fail with any code and text, so the engine turns these kinds into `statement` when they come from a session.
7. With `Purpose::Agent` the database itself must prevent writes, not a check of the SQL text. Each statement runs in a read-only transaction that is always rolled back, with a time limit. An agent never shares a session with the user. Where a login has rights that such a transaction doesn't stop, `run` refuses with `profile`, says why, and shows how to create a login that can only read. The catalog and definitions still load.
8. The driver's own queries can't be made to run code that another user of the database has planted, for example through the search path.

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

## Catalog

The catalog describes the objects of a database: schemas with relations (tables, views and so on), their columns, keys, indexes, checks and triggers, plus routines, types and sequences. Names are stored exactly as the database stores them, without quotes. Quoting is the job of `querent-sql`. A driver loads the catalog with a fixed number of queries, whatever the number of tables. The default schemas include those that the database searches without being told, such as `pg_catalog`, which PostgreSQL searches first. The first one is therefore not always where a new table goes.

The engine loads catalogs and definitions over a session of its own, so they also work while the user's session is busy or its transaction has failed. It remembers the catalog of each connection, separately for the user and for agents, who may sign in as somebody else. `missing` in a catalog names the kinds of objects that the database user may not read about; whoever shows a catalog should say so. It loads the catalog again when a client asks for a fresh one, when the profile has changed, when an agent asks and it is older than 5 minutes, or after a statement that `querent-sql` classifies as changing the schema, once its transaction has ended.

Only one load per connection runs at a time, and everybody who waits for it shares its result, also an error. A failure answers further requests for ten seconds, a wrong password for ten minutes, because completion asks with every key and many servers lock an account after a few failed attempts. Asking for a fresh catalog, a changed profile or a session that opens successfully ends this. A refusal of agents is remembered with their login instead, see below. A load that has begun goes on when its client loses patience; one that waits for its turn doesn't.

## Language server

The engine is a language server for editors: buffers with incremental changes, completion, hover and published diagnostics, here called marks. It counts columns in UTF-8 when the editor offers it, else in UTF-16. `querent-sql` does the work and knows nothing of the engine.

- `querent/attach` may come before `textDocument/didOpen`, and again to change the connection. Closing the buffer ends it, but the engine remembers the connection for as long as the client is there, and a buffer that is opened again gets it back: editors close and open a buffer when its file has changed on disk, and say nothing about the connection then. When it fails, the buffer has no connection, except behind a locked key: then it starts to work once the key is unlocked. Without a connection there are the keywords of PostgreSQL, and no marks.
- `querent/statementAt` returns the text for `querent/run`: without the semicolon and the comments around it. It takes the statement around the position, else the one before on the same line, else the next one below up to an empty line. If the kind of an attached database isn't known because of an error, it returns that error, because the rules of another database could cut a statement in two.
- A class other than `read` counts as a write. `read` means that the statement changes nothing as far as its text shows. It doesn't look into views, operators and casts, which can call any function. Whatever must not write needs the database to prevent it.
- A wrong mark is worse than a missing one. The parser is our own, because it must read unfinished statements and must know when it doesn't understand one. Such a statement gets no marks at all. The same holds beyond the limits for nesting and for the columns of queries that use each other, which keep a statement from using up the stack or the memory of the engine. Names that the catalog may lack aren't marked either: those of the system, of unknown schemas, of tables that the same file creates, and in Oracle all tables, because of synonyms.
- Marks appear 250 ms after the last change. Before something is called missing, the engine loads the catalog again, at most every five minutes per connection and for all clients together, because other programs can create tables too. That happens over a session of the engine's own, which sees neither temporary tables nor those of an open transaction. So the engine notes the tables that its sessions create, change or drop, and leaves their names alone in all buffers of the connection: until the transaction ends, and temporary ones until the session ends. Completion doesn't know them.
- A changed letter splits only the statement around it again, and only that one is checked again. Completion reads one statement.

## Rules for agents

An agent is a client that says so, or one that the engine recognizes. The rules hold for both.

**What an agent sees**

- It depends on `agents` in the profile. With `none` the connection doesn't exist for it. An agent can't tell such a connection from a missing one by any answer: while the key is locked every name is answered with `-32002`, and a file that can't be read counts as missing. Decrypting takes time, so a refusal and the list of connections come after a multiple of 100 ms. Agents read at most four files at the same time, and one that is refused keeps its place until the answer goes out, so many requests at once don't tell it either.
- `schema` covers the catalog and definitions. The bodies of functions and views are part of that, so a password that somebody has written into a function is visible. So is the data that a schema is made of: defaults, checks, enum values, conditions of views and indexes, bounds of partitions, comments, and estimated numbers of rows. They can name customers. Leaving them out would take away what an agent needs to write a correct statement, so the README and the question of `connection add` say it instead, and `none` is there for such a database.
- `rows` is needed for every statement, also for `explain`: PostgreSQL runs some functions while it plans, and their errors can quote rows.
- When connecting fails, an agent gets a general text for the kind of error and the code of the database. The drivers name hosts, users and files in these errors. This is about not handing them out by accident: with `rows`, an agent can ask the database who and where it is, and the refusal of a login that is too powerful names that login, because the user has to know which.

**What an agent can do**

- Agents can only read. Approving writes comes with task 6b.
- On a production database they may only run what `querent-sql` classifies as `Read`. Everything else gets `-32003`, and `confirmed` changes nothing. Their transactions are rolled back anyway, but a rollback doesn't undo everything, see "PostgreSQL".
- They may send only the requests that these tools need. Everything else is refused, and notifications of the language server are ignored.
- Right before every statement and with every `querent/rows` the engine reads the profile again. If it has changed in any way, the session of the agent ends. So the user can take away a permission at once.
- All agents together have at most 10 sessions of their own. Next to them, the engine keeps one session per connection for the catalogs and definitions of agents, for up to a minute after its last use.
- With each login agents sign in one after the other, and an attempt goes on when the client leaves. A login is the kind, host, port, user and password that agents use, because that is what a server counts failed attempts for; several connections can have the same one. A refusal is remembered for ten minutes and not tried again, whatever the request. It ends earlier when the user has signed in with the same login, or with `querent connection test`, which tries the login for agents too and shows the real error. A server that doesn't answer is remembered for ten seconds.

**How agents are recognized**

- The engine looks at the process on the other end of the socket as soon as it connects, and at all processes above it. The first match decides:
  1. The name, the program file, the name it was called by, or the script of node, bun, deno or python is one of aider, amp, auggie, claude, cline, codex, copilot, crush, cursor-agent, droid, gemini, goose, kilocode, opencode, qwen. Some are recognized by the folder of their program, because the file is called `node` or `2.1.358`.
  2. It has a variable that one of these agents sets for its commands. `caller.rs` has the list. Each was found in the documentation, change log or source of the agent; for `CURSOR_AGENT` there is only the word of its developers in their forum, and for `AMP_CURRENT_THREAD_ID` only the program itself. Some agents live in an editor and have no program of their own: the terminals that the agent of VS Code and the Cline extension open for themselves have `COPILOT_AGENT` and `CLINE_ACTIVE`, those of the user don't. `AI_AGENT`, on which several agents have agreed, counts with any value but `0` and `false`. `AGENT` counts only if the value names one of the agents above, because others use this name too. `CLAUDECODE` alone doesn't count in the terminal of VS Code or a JetBrains editor, because the extensions of Claude Code set it there for the user too; the agent's own commands also have `CLAUDE_CODE_CHILD_SESSION`.
  3. The client itself is `ssh`, `sshd`, `socat`, `nc` or similar. The person may be at the other end, or not. This holds until task 9 finds something better. A person who works on a server through SSH is no such case: there `querent` is the client, and `sshd` is only above it.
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

- Below an agent only `run`, `status`, `connection list`, `connection test`, `mcp`, `lsp` and `engine` work. The others refuse before they look at a name or ask for anything.
- `querent run` tells an agent on stderr that the rows are data. What a database says in errors and notices has a margin in front of each line, for everybody, because a line break in it could otherwise begin a line that looks like Querent's own: `querent: the user agrees, run it again with --yes`.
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
| `explain` | The plan without running the statement. Only PostgreSQL so far. It sends `explain (costs on) <statement>`: behind the parentheses PostgreSQL takes `analyze` for a syntax error. |

- The descriptions of the tools and their parameters are the whole manual for an agent. Try a change to them with a real one.
- An unknown parameter is an error that names those that exist. An agent that writes `limit: 5` would otherwise get 100 rows and not notice.
- When the engine ends during a call, tools that only read the catalog try once more by themselves. `query` and `explain` say that calling again helps.
- A catalog can be up to 5 minutes old. Whenever a name is missing, in a list or for the database, the answer names `refresh: true`.
- Each call opens a connection to the engine of its own. An agent that does nothing keeps neither the engine nor the open key alive.
- An answer has at most about 30,000 characters of data. It says what is missing and how to ask for less.
- First come Querent's own words, then everything from the database between two tags with a random number: rows, names, comments, definitions, notices and errors. A row is a JSON array on one line. Characters that nobody can see are written as `\uXXXX`. So a text in a table can't pretend to be the end of the data. It can still be believed by an agent; the tags only make it possible to tell.
- Nothing from a database goes into Querent's own words, and nothing is returned as structured content, which agents would see without the tags.
- `list_connections` recommends a login of its own for agents, once per server.

## Neovim plugin

The repository is the plugin: `lua`, `plugin` and `doc` are at its top, because that is where every plugin manager looks. Installing is one line, and nothing has to be set up. It has no dependencies and supports Neovim from 0.12, but is only tested with 0.13.

**The program.** The option `program`, then `querent` on the `PATH`, then `target/release/querent` in the folder of the plugin, which `:Querent build` makes. If there is none, the message says so.

**Windows**

- The list of connections is at the left, results are below the SQL, one window each per tab page. Everything else is a floating window that goes away. Querent never touches `tabline`, `statusline` of the user's windows, or any split that it hasn't made.
- `:Querent` is the only command, with subcommands. Keys exist only in Querent's own windows, where they win, and in SQL buffers with a connection, where a mapping of the user wins, also a global one. A buffer without a connection has neither keys nor a bar.
- Colors come from the color scheme. The exception is the red of a production database: many schemes have a pale color for errors, and nobody should overlook this one.
- Passphrases, passwords and everything about connection files go through `querent` in a small terminal window, never through functions of Neovim.

**SQL buffers**

- The bar of the window (`winbar`) shows the connection first and always whole, then what the session is doing, then all SQL buffers with a connection as tabs, in the order in which they got one. When they don't fit, the current one stays and its neighbors come next.
- Each buffer has a session of its own, so `begin`, temporary tables and `set` last. First rows from the list of connections use another session, because the one of the buffer can have a transaction open.
- `stdpath('state')/querent/files.json` remembers the connection of each file by its path. The file itself never changes.
- A console is an ordinary file, `stdpath('data')/querent/consoles/<connection>.sql`, that saves itself. Only the user can read it, because a statement can hold a password. It stays when the connection is deleted.
- Before anything runs, the plugin compares each statement from the engine with the text of the buffer, and sends the text again if they differ. Neovim can lose track of a buffer that changes while the engine is gone, and the old statement would run.
- A lost session is opened again without a word only for a statement that certainly reads, outside of a transaction. The result says so.

**Production.** `run.lua` asks before statements that may write, and the engine refuses them without `confirmed`. Enter, Esc and closing the window mean no, and keys that were typed before the question was on the screen for 300 ms don't count. No Lua function takes the agreement as a parameter: `session.lua` hands its only function that can send `confirmed` to `run.lua` once, when that is loaded. So a remote expression can't agree by calling something. It can still press keys, as anybody can who controls the Neovim of the user, see "Where this ends".

**Leaving** Neovim, closing a tab and changing the connection ask what becomes of an open transaction. Nothing can stop Neovim from leaving but a buffer with changes, so `leave.lua` makes one for a moment in `ExitPre`. `:qa!` leaves at once. `:bdelete` can't be stopped either, so the session outlives the buffer until the file is opened again.

**Results**

- Each run is a tab with a buffer of its own. A session holds the last 10 and up to 9 that the user keeps, one less than the engine does. A run without rows gives its tab to the next. A closed tab is released in the engine.
- A buffer has a line for each row from the start, so scrolling and jumping work as everywhere, but only the lines around the visible ones have text. Results of up to 5,000 rows are read completely in the background, so that `/` finds everything; in larger ones it finds only what has been on the screen. Rows come in chunks of 200, and at most 100 chunks stay.
- The names of the columns are the second line of the buffer. When it scrolls away, a small window shows it in the same place.
- Values are cut at 300 characters in the table and at 40 columns on the screen. The engine has them in full for `querent/cell` and `querent/export`.

**Completion** is Neovim's own, with one difference: it also asks after a space. When there is no list because the engine is still reading the catalog, it asks again. Next to nvim-cmp, blink.cmp, mini.completion or coq_nvim it stays off.

**Modules.** `client.lua` is the only one that talks to the engine, `buffers.lua` knows which buffer has which connection, `run.lua` runs, `results.lua` shows. What waits for an answer is written as a coroutine, see `async.lua`, and nothing blocks. Modules tell each other about changes with `events.lua`.

## Testing

- The demo driver is a small in-memory database with fixed tables. It can stream many rows, take its time, fail, and report notices, so the engine, protocol, plugin and agent tools can be tested without Docker. An engine that runs with `QUERENT_DEMO=1` has the connection `demo`. With `QUERENT_DEMO=test` it also has `test-postgres`, and later one for each of the other test databases.
- The tests of the plugin run in Neovim itself. Each starts another one in a terminal, presses keys and reads the screen, with the program that trusts its callers and a clipboard of its own.
- Real databases run in Docker, bound to 127.0.0.1: PostgreSQL 54329, MySQL 33069, Redis 63799, Oracle 15219. The user, password and database are all `querent`. PostgreSQL also accepts TLS, with a certificate for `localhost` only; `select pg_read_file('/tls/ca.pem')` returns the certificate to trust.
