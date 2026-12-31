//! What an agent can't do, and the logins that limit it at the server.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use common::{agent, connect, profile, refusal, run, value, with_keys, with_login};
use querent_core::{ErrorKind, Purpose, TransactionState};

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn an_agent_reads_and_does_nothing_else() {
    with_keys(async |user, p| {
        run(user, &format!("set {p}:s hello")).await;
        run(user, &format!("hset {p}:h a 1")).await;
        run(user, &format!("rpush {p}:l 2 1")).await;
        run(user, &format!("sadd {p}:set m")).await;
        let mut agent = agent().await;
        for read in [
            format!("get {p}:s"),
            format!("hgetall {p}:h"),
            format!("lrange {p}:l 0 -1"),
            format!("exists {p}:s"),
            format!("type {p}:s"),
            format!("ttl {p}:s"),
            format!("object encoding {p}:s"),
            format!("memory usage {p}:s"),
            format!("scan 0 match {p}* count 100"),
            format!("sort_ro {p}:l"),
            format!("srandmember {p}:set -3"),
            "dbsize".to_owned(),
        ] {
            run(&mut *agent, &read).await;
        }
        // Everything here would only touch the keys of this test, if it ran after all.
        for other in [
            format!("set {p}:s x"),
            format!("SeT {p}:s x"),
            format!("\"set\" {p}:s x"),
            format!("\"s\\x65t\" {p}:s x"),
            format!("del {p}:s"),
            format!("unlink {p}:s"),
            format!("expire {p}:s 100"),
            format!("getdel {p}:s"),
            format!("getex {p}:s ex 100"),
            format!("rename {p}:s {p}:t"),
            format!("lpop {p}:l"),
            format!("sort {p}:l store {p}:sorted"),
            format!("sort {p}:l"),
            format!("pfcount {p}:none"),
            format!("touch {p}:s"),
            format!("lcs {p}:s {p}:s"),
            format!("eval \"return redis.call('set', KEYS[1], 'x')\" 1 {p}:s"),
            format!("eval_ro \"return 1\" 1 {p}:s"),
            format!("blpop {p}:none 1"),
            format!("xread block 1 streams {p}:x 0"),
            format!("srandmember {p}:set -100000"),
            format!("publish {p}:channel x"),
            "multi".to_owned(),
            format!("watch {p}:s"),
            "select 0".to_owned(),
            "ping".to_owned(),
            "object|encoding x".to_owned(),
            "nosuchcommand".to_owned(),
        ] {
            let error = refusal(&mut *agent, &other).await;
            assert_eq!(error.kind, ErrorKind::ReadOnly, "{other}: {error:?}");
            assert_eq!(agent.transaction(), TransactionState::Idle);
        }
        let error = refusal(&mut *agent, &format!("get {p}:s\ndel {p}:s")).await;
        assert_eq!(error.kind, ErrorKind::SeveralStatements);
        assert_eq!(value(user, &format!("get {p}:s")).await, "hello");
        assert_eq!(value(user, &format!("ttl {p}:s")).await, "-1");
        assert_eq!(value(user, &format!("llen {p}:l")).await, "2");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_login_that_may_only_read_is_enough_for_an_agent() {
    // What the design recommends.
    let rules = "~* resetchannels -@all +@read +select +ping +info +command|info \
                 +client|no-touch -keys";
    with_keys(async |user, p| {
        run(user, &format!("set {p}:s hello")).await;
        with_login(rules, async |_, login| {
            let mut limited = profile();
            limited.agent_login = Some(login.clone());
            let mut agent = connect(&limited, Purpose::Agent).await.unwrap();
            assert_eq!(value(&mut *agent, &format!("get {p}:s")).await, "hello");
            let catalog = agent.catalog().await.unwrap();
            assert!(catalog.missing.is_empty(), "{:?}", catalog.missing);
            // The server itself refuses writes of this login.
            let mut direct = limited.clone();
            direct.user = Some(login.user.clone());
            direct.password = login.password.clone();
            let mut direct = connect(&direct, Purpose::User).await.unwrap();
            let error = refusal(&mut *direct, &format!("set {p}:s x")).await;
            assert_eq!(error.code.as_deref(), Some("NOPERM"), "{error:?}");
        })
        .await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_login_that_may_not_ask_about_commands_is_told_what_to_grant() {
    with_login("~* +@read", async |_, login| {
        let mut limited = profile();
        limited.agent_login = Some(login);
        // `select` of the database of the profile is needed too.
        limited.database = None;
        let mut agent = connect(&limited, Purpose::Agent).await.unwrap();
        let error = refusal(&mut *agent, "get nothing").await;
        let hint = error.hint.unwrap_or_default();
        assert!(hint.contains("+command|info"), "{}: {hint}", error.message);
    })
    .await;
}
