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
    }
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
