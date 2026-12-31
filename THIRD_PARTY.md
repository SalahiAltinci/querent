# Third-party work in Querent

Libraries that Querent only links to are in `Cargo.toml`. This list is about ideas and code that were taken from the source of other projects.

## oracledb

- `crates/oracle/src/`: what the packets and messages of Oracle's protocol look like, how a password is checked, and how numbers, times, large values and objects are written was learnt from the crate `oracledb` 26.0.0-beta.7 (<https://github.com/oracle/rust-oracledb>). The code was written anew around it, with constants and the order of fields taken over, above all in `buffer.rs`, `call.rs`, `capabilities.rs`, `login.rs`, `object.rs`, `value.rs` and `wire.rs`.
- License: UPL-1.0 or Apache-2.0, used here under UPL-1.0. Copyright (c) 2026, Oracle and/or its affiliates.

## dbento

- `crates/mcp/src/output.rs`: the idea to put everything from a database between tags with a random number, with a notice before it and hidden characters escaped, comes from `crates/dbento-mcp/src/fence.rs`. The code was written anew.
- `crates/cli/src/connection/datagrip.rs`: which file of DataGrip holds what was learned from `crates/dbento-core/src/import/datagrip/`. The code was written anew.
- License: MIT or Apache-2.0, used here under MIT. Copyright (c) 2026 The Dbento authors

## DBeaver

- `crates/cli/src/connection/datagrip.rs`: the names of the elements were checked against `plugins/org.jkiss.dbeaver.ui.config.migration`. No code was taken.
- License: Apache-2.0. Copyright (c) 2010-2025 DBeaver Corp and others
