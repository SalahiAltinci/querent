# Third-party work in Querent

Libraries that Querent only links to are in `Cargo.toml`. This list is about ideas and code that were taken from the source of other projects.

## dbento

- `crates/mcp/src/output.rs`: the idea to put everything from a database between tags with a random number, with a notice before it and hidden characters escaped, comes from `crates/dbento-mcp/src/fence.rs`. The code was written anew.
- `crates/cli/src/connection/datagrip.rs`: which file of DataGrip holds what was learned from `crates/dbento-core/src/import/datagrip/`. The code was written anew.
- License: MIT or Apache-2.0, used here under MIT. Copyright (c) 2026 The Dbento authors

## DBeaver

- `crates/cli/src/connection/datagrip.rs`: the names of the elements were checked against `plugins/org.jkiss.dbeaver.ui.config.migration`. No code was taken.
- License: Apache-2.0. Copyright (c) 2010-2025 DBeaver Corp and others
