//! Rule 8 for drivers in `docs/design.md`: the driver's own queries and blocks run nothing that
//! somebody else has put in the way.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use common::{fail, in_schema, run, value};
use querent_core::{
    Session,
    catalog::{ObjectKind, ObjectPath},
};

/// Whoever uses one of these by mistake leaves a line in the table `log`.
async fn plant(session: &mut dyn Session, schema: &str) {
    run(session, "create table log (what varchar2(100))").await;
    run(
        session,
        "create procedure note(what varchar2) is pragma autonomous_transaction; begin insert \
         into log values (what); commit; end;",
    )
    .await;
    let function = |name: &str, arguments: &str| {
        format!(
            "function {name}{arguments} return varchar2 is begin {schema}.note('{name}'); return \
             'x'; end;"
        )
    };
    let any = "(a varchar2 default null, b varchar2 default null, c varchar2 default null)";
    for name in ["sys_context", "nvl", "chr", "lengthb"] {
        run(session, &format!("create {}", function(name, any))).await;
    }
    // In PL/SQL, `sys.dbms_output` can be a variable in this package.
    let sys = format!(
        "create package sys as
            type fake is record (x number);
            dbms_output fake; dbms_metadata fake;
            {}
         end;",
        "function sys_context(a varchar2, b varchar2) return varchar2;"
    );
    run(session, &sys).await;
    run(
        session,
        &format!(
            "create package body sys as {} begin {schema}.note('package sys'); end;",
            function("sys_context", "(a varchar2, b varchar2)")
        ),
    )
    .await;
    for name in ["dbms_output", "dbms_metadata", "dbms_xplan"] {
        run(
            session,
            &format!(
                "create package {name} as procedure enable(a number default null); procedure \
                 get_line(a out varchar2, b out number); {} end;",
                "function get_ddl(a varchar2, b varchar2, c varchar2) return clob;"
            ),
        )
        .await;
        run(
            session,
            &format!(
                "create package body {name} as
                 procedure enable(a number default null) is begin {schema}.note('{name}'); end;
                 procedure get_line(a out varchar2, b out number) is begin
                    {schema}.note('{name}'); b := 1; end;
                 function get_ddl(a varchar2, b varchar2, c varchar2) return clob is begin
                    {schema}.note('{name}'); return 'x'; end;
                 end;"
            ),
        )
        .await;
    }
    for view in [
        "dual",
        "all_objects",
        "all_users",
        "all_tab_cols",
        "session_privs",
    ] {
        let sql =
            format!("create view {view} as select {schema}.nvl('{view}') dummy from sys.dual");
        run(session, &sql).await;
    }
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nothing_that_is_planted_in_the_current_schema_runs() {
    in_schema(async |session, schema| {
        plant(session, schema).await;
        run(
            session,
            "create table t (a number, b clob, c timestamp with time zone)",
        )
        .await;
        run(session, "insert into t values (1, 'x', systimestamp)").await;
        run(
            session,
            "select t.*, cursor(select 1 from sys.dual) d from t",
        )
        .await;
        run(session, "explain plan for select a from t").await;
        let broken = "create procedure broken is begin nope; end;";
        fail(session, broken).await;
        session.catalog().await.unwrap();
        for (kind, name) in [
            (ObjectKind::Relation, "T"),
            (ObjectKind::Relation, "DUAL"),
            (ObjectKind::Routine, "NOTE"),
        ] {
            let definition = session
                .definition(&ObjectPath::new(kind, schema, name))
                .await;
            assert!(definition.unwrap().starts_with("CREATE"), "{name}");
        }
        let log = "select listagg(what, ',') within group (order by what) from log";
        assert_eq!(value(session, log).await, "∅");
        // The trap works for whoever steps into it.
        run(
            session,
            "select dbms_metadata.get_ddl('a', 'b', 'c') from t",
        )
        .await;
        assert_eq!(value(session, log).await, "dbms_metadata");
    })
    .await;
}
