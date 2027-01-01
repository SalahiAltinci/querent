//! Redis has commands instead of SQL: one on each line. What they do is told here without a
//! server, from a table. The driver asks the server itself before it lets an agent run one.

use std::ops::Range;

use querent_core::StatementClass;

use crate::{Completions, Item, ItemKind};

use StatementClass::{Read, Transaction, Unknown, Write};

/// Commands that change no data, a command with subcommands as `NAME SUB`.
const READS: &str = "
    BITCOUNT BITFIELD_RO BITPOS COMMAND DBSIZE DUMP ECHO EXISTS EXPIRETIME GEODIST GEOHASH
    GEOPOS GEORADIUSBYMEMBER_RO GEORADIUS_RO GEOSEARCH GET GETBIT GETRANGE HEXISTS HEXPIRETIME
    HGET HGETALL HKEYS HLEN HMGET HPEXPIRETIME HPTTL HRANDFIELD HSCAN HSTRLEN HTTL HVALS INFO
    KEYS LINDEX LLEN LOLWUT LPOS LRANGE MGET PEXPIRETIME PING PTTL RANDOMKEY SCAN SCARD SDIFF
    SELECT SINTER SINTERCARD SISMEMBER SMEMBERS SMISMEMBER SORT_RO SRANDMEMBER SSCAN STRLEN
    SUBSTR SUNION TIME TTL TYPE XINFO XLEN XPENDING XRANGE XREAD XREVRANGE ZCARD ZCOUNT ZDIFF
    ZINTER ZINTERCARD ZLEXCOUNT ZMSCORE ZRANDMEMBER ZRANGE ZRANGEBYLEX ZRANGEBYSCORE ZRANK
    ZREVRANGE ZREVRANGEBYLEX ZREVRANGEBYSCORE ZREVRANK ZSCAN ZSCORE ZUNION";

/// The subcommands that change nothing, of the commands that have some.
const READING_SUBCOMMANDS: [(&str, &str); 7] = [
    ("CLIENT", "GETNAME ID INFO LIST"),
    ("CONFIG", "GET"),
    ("MEMORY", "STATS USAGE"),
    ("OBJECT", "ENCODING FREQ IDLETIME REFCOUNT"),
    ("SLOWLOG", "GET LEN"),
    ("CLUSTER", "INFO KEYSLOT NODES SLOTS SHARDS"),
    ("ACL", "CAT WHOAMI"),
];

const WRITES: &str = "
    APPEND BITFIELD BITOP BLMOVE BLMPOP BLPOP BRPOP BRPOPLPUSH BZMPOP BZPOPMAX BZPOPMIN COPY
    DECR DECRBY DEL EXPIRE EXPIREAT FLUSHALL FLUSHDB GEOADD GEORADIUS GEORADIUSBYMEMBER
    GEOSEARCHSTORE GETDEL GETEX GETSET HDEL HEXPIRE HINCRBY HINCRBYFLOAT
    HMSET HPERSIST HSET HSETNX INCR INCRBY INCRBYFLOAT LINSERT LMOVE LMPOP LPOP LPUSH LPUSHX
    LREM LSET LTRIM MOVE MSET MSETNX PERSIST PEXPIRE PEXPIREAT PFADD PFMERGE PSETEX PUBLISH
    RENAME RENAMENX RESTORE RPOP RPOPLPUSH RPUSH RPUSHX SADD SDIFFSTORE SET SETBIT SETEX
    SETNX SETRANGE SINTERSTORE SMOVE SPOP SREM SUNIONSTORE SWAPDB UNLINK XACK XADD XAUTOCLAIM XCLAIM XDEL XGROUP XSETID XTRIM ZADD
    ZDIFFSTORE
    ZINCRBY ZINTERSTORE ZMPOP ZPOPMAX ZPOPMIN ZRANGESTORE ZREM ZREMRANGEBYLEX ZREMRANGEBYRANK
    ZREMRANGEBYSCORE ZUNIONSTORE";

/// Commands that completion offers besides those above. Only ones that can run here: not those
/// that never end or that change the connection, which the driver refuses.
const OTHERS: &str = "
    BGREWRITEAOF BGSAVE DISCARD EVAL EVALSHA EVAL_RO EXEC FCALL FUNCTION LASTSAVE MULTI SCRIPT
    SHUTDOWN SORT TOUCH UNWATCH WAIT WATCH PFCOUNT";

/// Which of its words are the keys that a command writes.
#[derive(Clone, Copy)]
enum Keys {
    First,
    FirstTwo,
    All,
    /// With a value behind each of them.
    EverySecond,
    /// The last one is a time.
    AllButLast,
    /// Behind the word `store` or `storedist`.
    Stored,
    /// Behind the name of an operation.
    Second,
}

const KEYS: [(Keys, &str); 7] = [
    (
        Keys::First,
        "APPEND BITFIELD DECR DECRBY EXPIRE EXPIREAT GEOADD GEOSEARCHSTORE GETDEL GETEX GETSET HDEL
        HEXPIRE HINCRBY HINCRBYFLOAT HMSET HPERSIST HSET HSETNX INCR INCRBY INCRBYFLOAT LINSERT LPOP
        LPUSH LPUSHX LREM LSET LTRIM PERSIST PEXPIRE PEXPIREAT PFADD PFMERGE PSETEX RESTORE RPOP
        RPUSH RPUSHX SADD SDIFFSTORE SET SETBIT SETEX SETNX SETRANGE SINTERSTORE SPOP SREM
        SUNIONSTORE XACK XADD XAUTOCLAIM XCLAIM XDEL XSETID XTRIM ZADD ZDIFFSTORE ZINCRBY
        ZINTERSTORE ZPOPMAX ZPOPMIN ZRANGESTORE ZREM ZREMRANGEBYLEX ZREMRANGEBYRANK
        ZREMRANGEBYSCORE ZUNIONSTORE",
    ),
    (
        Keys::FirstTwo,
        "BLMOVE BRPOPLPUSH COPY LMOVE RENAME RENAMENX RPOPLPUSH SMOVE",
    ),
    (Keys::All, "DEL UNLINK"),
    (Keys::EverySecond, "MSET MSETNX"),
    (Keys::AllButLast, "BLPOP BRPOP BZPOPMAX BZPOPMIN"),
    (Keys::Stored, "GEORADIUS GEORADIUSBYMEMBER"),
    (Keys::Second, "BITOP"),
];

/// The words of a command, as the driver reads them: in `"..."`, `\x61` is an `a`, and `'...'` has
/// only `\'`. A byte that is no text becomes a sign that nobody takes for a letter.
fn words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<Vec<u8>> = None;
    let mut quote = None;
    let bytes = line.as_bytes();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        match quote {
            None if byte.is_ascii_whitespace() || byte == 0x0b => words.extend(word.take()),
            None if matches!(byte, b'"' | b'\'') => {
                quote = Some(byte);
                word.get_or_insert_default();
            }
            Some(open) if byte == open => quote = None,
            Some(b'"') if byte == b'\\' => {
                let next = *bytes.get(at)?;
                at += 1;
                let hex = bytes.get(at..at + 2).filter(|_| next == b'x');
                let hex = hex.and_then(|digits| std::str::from_utf8(digits).ok());
                let hex = hex.filter(|hex| hex.bytes().all(|digit| digit.is_ascii_hexdigit()));
                let value = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok());
                at += if value.is_some() { 2 } else { 0 };
                let meant = value.unwrap_or(match next {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 0x08,
                    b'a' => 0x07,
                    other => other,
                });
                word.get_or_insert_default().push(meant);
            }
            Some(_) if byte == b'\\' && bytes.get(at) == Some(&b'\'') => {
                at += 1;
                word.get_or_insert_default().push(b'\'');
            }
            _ => word.get_or_insert_default().push(byte),
        }
    }
    words.extend(word);
    let text = |word: Vec<u8>| String::from_utf8_lossy(&word).into_owned();
    quote
        .is_none()
        .then(|| words.into_iter().map(text).collect())
}

/// Every key that a command writes, also one that it empties. `None` when that isn't known.
pub(crate) fn written_keys(statement: &str) -> Option<Vec<String>> {
    let words = words(statement.trim())?;
    let (name, arguments) = words.split_first()?;
    let name = plain(name)?;
    let (keys, _) = KEYS.iter().find(|(_, names)| listed(names, &name))?;
    let is = |word: &String, wanted: &str| word.eq_ignore_ascii_case(wanted);
    let found: Vec<&String> = match keys {
        // Into another database, which has keys of the same names.
        Keys::FirstTwo if arguments.iter().skip(2).any(|word| is(word, "db")) => return None,
        Keys::First => arguments.iter().take(1).collect(),
        Keys::FirstTwo => arguments.iter().take(2).collect(),
        Keys::All => arguments.iter().collect(),
        Keys::EverySecond => arguments.iter().step_by(2).collect(),
        Keys::AllButLast => arguments.iter().rev().skip(1).rev().collect(),
        Keys::Stored => {
            let pairs = arguments.windows(2);
            let stored = pairs.filter(|pair| is(&pair[0], "store") || is(&pair[0], "storedist"));
            stored.map(|pair| &pair[1]).collect()
        }
        Keys::Second => arguments.iter().skip(1).take(1).collect(),
    };
    let mut all: Vec<String> = Vec::new();
    for key in found {
        if !all.contains(key) {
            all.push(key.clone());
        }
    }
    Some(all)
}

fn listed(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|known| known == name)
}

fn subcommands(name: &str) -> Option<&'static str> {
    let found = READING_SUBCOMMANDS.iter().find(|(known, _)| *known == name);
    found.map(|(_, subcommands)| *subcommands)
}

/// A word that is written without quotes. Quoted ones could be anything.
fn plain(word: &str) -> Option<String> {
    (!word.contains(['"', '\'', '\\'])).then(|| word.to_ascii_uppercase())
}

pub(crate) fn classify(statement: &str) -> StatementClass {
    let mut lines = statement
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Unknown;
    };
    let mut words = line.split_ascii_whitespace();
    let Some(name) = words.next().and_then(plain) else {
        return Unknown;
    };
    if ["MULTI", "EXEC", "DISCARD", "WATCH", "UNWATCH"].contains(&name.as_str()) {
        return Transaction;
    }
    if let Some(reading) = subcommands(&name) {
        let sub = words.next().and_then(plain);
        return match sub {
            Some(sub) if listed(reading, &sub) => Read,
            _ => Unknown,
        };
    }
    if listed(READS, &name) {
        Read
    } else if listed(WRITES, &name) {
        Write
    } else {
        Unknown
    }
}

/// Offers the names of commands, at the start of a line and behind a command that has
/// subcommands.
pub fn complete(text: &str, cursor: usize) -> Completions {
    let cursor = text.floor_char_boundary(cursor.min(text.len()));
    let start = text[..cursor].rfind('\n').map_or(0, |at| at + 1);
    let before = &text[start..cursor];
    let typed_from = before.rfind(char::is_whitespace).map_or(0, |at| {
        at + before[at..].chars().next().map_or(1, char::len_utf8)
    });
    let typed = &before[typed_from..];
    let replace: Range<usize> = start + typed_from..cursor;
    let earlier: Vec<String> = before[..typed_from]
        .split_whitespace()
        .map(str::to_ascii_uppercase)
        .collect();
    let names: Vec<&str> = match earlier.as_slice() {
        [] => [READS, WRITES, OTHERS]
            .iter()
            .flat_map(|list| list.split_whitespace())
            .chain(READING_SUBCOMMANDS.iter().map(|(name, _)| *name))
            .collect(),
        [name] => subcommands(name).map_or_else(Vec::new, |s| s.split_whitespace().collect()),
        _ => Vec::new(),
    };
    let wanted = typed.to_ascii_uppercase();
    let lower = typed.chars().any(char::is_lowercase) && !typed.chars().any(char::is_uppercase);
    let mut names: Vec<&str> = names
        .into_iter()
        .filter(|name| name.starts_with(&wanted))
        .collect();
    names.sort_unstable();
    names.dedup();
    let chosen = !typed.is_empty() && !names.is_empty();
    let items = names
        .into_iter()
        .map(|name| {
            let written = if lower {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            Item {
                label: written.clone(),
                kind: ItemKind::Keyword,
                detail: None,
                insert: written.clone(),
                filter: written,
                wants_arguments: false,
            }
        })
        .collect();
    Completions {
        items,
        replace,
        incomplete: false,
        chosen,
    }
}

/// The command that reads the value of a key, or a part of a large one. `kind` is the answer to
/// `type`. `None` for a type of a module that isn't known here.
pub fn read_key(key: &str, kind: &str) -> Option<String> {
    // What isn't plain text is shown in quotes with escapes, which the command takes too.
    let is_quoted =
        key.len() > 1 && key.starts_with('"') && key.ends_with('"') && key.contains('\\');
    let is_plain = !key.is_empty()
        && !key.contains(|c: char| c.is_whitespace() || c.is_control() || "\"'\\".contains(c));
    let key = if is_quoted || is_plain {
        key.to_owned()
    } else {
        let mut quoted = String::from("\"");
        for c in key.chars() {
            match c {
                '"' | '\\' => quoted.extend(['\\', c]),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                _ => quoted.push(c),
            }
        }
        quoted + "\""
    };
    Some(match kind {
        "string" => format!("get {key}"),
        "hash" => format!("hgetall {key}"),
        "list" => format!("lrange {key} 0 4999"),
        "set" => format!("smembers {key}"),
        "zset" => format!("zrange {key} 0 4999 withscores"),
        "stream" => format!("xrange {key} - + count 5000"),
        "ReJSON-RL" => format!("json.get {key}"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_certainly_reads_is_a_read() {
        for (statement, class) in [
            ("get a", Read),
            ("  HGetAll h", Read),
            ("# a note\nget a\n", Read),
            ("object encoding a", Read),
            ("config get maxmemory", Read),
            ("set a b", Write),
            ("DEL a", Write),
            ("multi", Transaction),
            ("config set a b", Unknown),
            ("eval x 0", Unknown),
            ("sort a", Unknown),
            ("pfcount a", Unknown),
            ("\"set\" a b", Unknown),
            ("get a\ndel a", Unknown),
            ("", Unknown),
        ] {
            assert_eq!(classify(statement), class, "{statement:?}");
        }
    }

    #[test]
    fn a_key_is_read_with_the_command_for_its_type() {
        let read = |key, kind| read_key(key, kind).unwrap();
        assert_eq!(read("user:1", "hash"), "hgetall user:1");
        assert_eq!(read("a b\"\n", "string"), r#"get "a b\"\n""#);
        assert_eq!(read(r#""\x00\xff""#, "set"), r#"smembers "\x00\xff""#);
        assert_eq!(read("", "list"), r#"lrange "" 0 4999"#);
        assert_eq!(read_key("a", "TSDB-TYPE"), None);
        for kind in ["string", "hash", "list", "set", "zset", "stream"] {
            assert_eq!(classify(&read("a", kind)), Read, "{kind}");
        }
    }

    #[test]
    fn command_names_are_offered_where_a_command_begins() {
        let names = |text: &str| -> Vec<String> {
            let found = complete(text, text.len());
            found.items.into_iter().map(|item| item.insert).collect()
        };
        assert!(names("hge").contains(&"hgetall".to_owned()));
        assert!(names("get a\nHGE").contains(&"HGETALL".to_owned()));
        assert_eq!(names("object enc"), ["encoding"]);
        assert!(names("get hge").is_empty());
        for offered in ["bitfield", "bitop", "sunionstore", "zrangestore"] {
            assert!(names(offered).contains(&offered.to_owned()), "{offered}");
        }
        for refused in ["monitor", "subscribe", "auth"] {
            assert!(!names(refused).contains(&refused.to_owned()), "{refused}");
        }
        let found = complete("x\nse", 4);
        assert_eq!(found.replace, 2..4);
    }
}
