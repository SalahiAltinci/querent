//! Redis has no list of what it holds that could be read whole. So the catalog shows the
//! databases, and in each the beginnings of key names, from a sample that `scan` takes.
//! Never `keys *`, which stops the server.

use std::collections::BTreeMap;

use querent_core::{
    Error, ErrorKind,
    catalog::{Catalog, ObjectKind, ObjectPath, Relation, Schema},
    text::escape,
};

use crate::{connect::Connection, resp::Value};

/// How many keys of a database are looked at, at most.
const SAMPLE: usize = 10_000;
const STEPS: usize = 100;
/// How many databases are sampled, and groups shown in each.
const DATABASES: usize = 16;
const GROUPS: usize = 200;
const PREFIX: usize = 100;
const NO_PREFIX: &str = "(no prefix)";

/// The databases with keys, and how many each has.
async fn keyspace(connection: &mut Connection) -> Result<BTreeMap<u32, u64>, Error> {
    let answer = connection.ask(&["INFO", "keyspace"]).await?;
    let entry = |line: &str| {
        let (name, rest) = line.split_once(':')?;
        let number = name.strip_prefix("db")?.parse().ok()?;
        let keys = rest
            .split(',')
            .find_map(|part| part.strip_prefix("keys="))?;
        Some((number, keys.parse().ok()?))
    };
    Ok(answer
        .as_str()
        .unwrap_or_default()
        .lines()
        .filter_map(entry)
        .collect())
}

fn show(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    escape(&text, char::is_control, |c| c.escape_default().collect())
}

/// The keys of the current database, grouped by what stands before the first colon.
async fn sample(connection: &mut Connection, total: Option<u64>) -> Result<Schema, Error> {
    let mut cursor = "0".to_owned();
    // The number of keys, and one of them.
    let mut groups: BTreeMap<Vec<u8>, (u64, Vec<u8>)> = BTreeMap::new();
    let mut seen = 0;
    for _ in 0..STEPS {
        let answer = connection.ask(&["SCAN", &cursor, "COUNT", "1000"]).await?;
        let [next, Value::Array(keys)] = answer.as_array().unwrap_or_default() else {
            return Err(Error::new(ErrorKind::Internal, "an odd answer to `scan`"));
        };
        cursor = next.as_str().unwrap_or("0").to_owned();
        for key in keys {
            let Value::Text(key) = key else { continue };
            seen += 1;
            let colon = key.bytes.iter().position(|&b| b == b':');
            let prefix = colon.map_or(Vec::new(), |at| key.bytes[..at.min(PREFIX)].to_vec());
            let group = groups.entry(prefix).or_insert((0, key.bytes.clone()));
            group.0 += 1;
        }
        if cursor == "0" || seen >= SAMPLE {
            break;
        }
    }
    let total = total.unwrap_or(seen as u64);
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    let more = groups.len().saturating_sub(GROUPS);
    groups.truncate(GROUPS);
    let mut relations = Vec::new();
    for (prefix, (count, example)) in groups {
        let kind = connection.ask(&[&b"TYPE"[..], &example]).await;
        let kind = match kind {
            Ok(value) => value.as_str().unwrap_or("?").to_owned(),
            Err(error) if error.kind == ErrorKind::Lost => return Err(error),
            Err(_) => "?".to_owned(),
        };
        let estimate = count.saturating_mul(total) / (seen as u64).max(1);
        relations.push(Relation {
            name: if prefix.is_empty() {
                NO_PREFIX.to_owned()
            } else {
                format!("{}:*", show(&prefix))
            },
            // The first words say the most, because an editor has little room for this.
            comment: Some(format!(
                "one is a {kind}. {count} of {seen} keys in a sample, of {total}"
            )),
            row_estimate: Some(estimate),
            ..Relation::default()
        });
    }
    relations.sort_by(|a, b| a.name.cmp(&b.name));
    let mut comment =
        format!("{total} keys. The groups are a sample of {seen} of them, not a list of all");
    if more > 0 {
        comment += &format!(". {more} smaller groups are left out");
    }
    Ok(Schema {
        comment: Some(comment),
        relations,
        ..Schema::default()
    })
}

pub async fn load(
    connection: &mut Connection,
    current: u32,
    agent: bool,
) -> Result<Catalog, Error> {
    let mut missing = Vec::new();
    let databases = match keyspace(connection).await {
        Ok(databases) => databases,
        Err(error) if error.code.as_deref() == Some("NOPERM") => {
            missing.push("the other databases and how many keys they have".to_owned());
            BTreeMap::new()
        }
        Err(error) => return Err(error),
    };
    let mut wanted: Vec<u32> = databases.keys().copied().collect();
    if !wanted.contains(&current) {
        wanted.push(current);
    }
    wanted.sort_by_key(|&number| (number != current, number));
    let mut schemas = Vec::new();
    let mut selected = current;
    for (at, &number) in wanted.iter().enumerate() {
        let total = databases.get(&number).copied();
        let total = match total {
            Some(total) => Some(total),
            None => match connection.ask(&["DBSIZE"]).await {
                Ok(Value::Integer(size)) => u64::try_from(size).ok(),
                _ => None,
            },
        };
        // An agent can't `select`, so it could not look at what it was told about.
        let reachable = number == current || (!agent && at < DATABASES);
        let mut schema = if reachable {
            if number != selected {
                connection.ask(&["SELECT", &number.to_string()]).await?;
                selected = number;
            }
            sample(connection, total).await?
        } else {
            Schema {
                comment: Some(format!("{} keys, not sampled", total.unwrap_or_default())),
                ..Schema::default()
            }
        };
        schema.name = format!("db{number}");
        schemas.push(schema);
    }
    if selected != current {
        connection.ask(&["SELECT", &current.to_string()]).await?;
    }
    Ok(Catalog {
        hidden_calls: Vec::new(),
        exact_names: None,
        server: format!("Redis {}", connection.version)
            .trim_end()
            .to_owned(),
        default_schemas: vec![format!("db{current}")],
        missing,
        schemas,
    })
}

/// The command that lists the keys of a group.
pub fn definition(object: &ObjectPath) -> Result<String, Error> {
    if object.kind != ObjectKind::Relation {
        return Err(Error::new(ErrorKind::NotFound, "Redis has only keys"));
    }
    let Some(prefix) = object.name.strip_suffix('*') else {
        let message = "keys without a colon have nothing in common to search for";
        return Err(Error::new(ErrorKind::NotFound, message));
    };
    let mut pattern = String::new();
    for c in prefix.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('*');
    if pattern.contains([' ', '"', '\'', '\\']) {
        pattern = format!("\"{}\"", pattern.replace('\\', "\\\\").replace('"', "\\\""));
    }
    Ok(format!(
        "# The keys of the group `{}` in {}, a part at a time.\nSCAN 0 MATCH {pattern} COUNT 100\n",
        object.name, object.schema
    ))
}
