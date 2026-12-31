//! The driver's own queries run with the rights of whoever is signed in. So nothing that somebody
//! else has put into the search path may take part in them.
#![allow(clippy::unwrap_used, reason = "a failure here is a failed test")]

mod common;

use common::{agent_as, connect, fail, in_database, run, user, value, with_role};
use querent_core::{
    Profile, Purpose, Session,
    catalog::{Catalog, ObjectKind, ObjectPath},
};

/// Has one of each kind of object.
const OBJECTS: &[&str] = &[
    "create type mood as enum ('sad', 'ok')",
    "create type pair as (a int, m mood)",
    "create domain positive as int default 1 not null check (value > 0)",
    "create type span as range (subtype = float8)",
    "create sequence counter",
    "create function touch() returns trigger language plpgsql as $$ begin return new; end $$",
    "create function twice(i int, m mood) returns table (a int, m mood) language sql
        as 'select 1, $2'",
    "create aggregate total(int) (sfunc = int4pl, stype = int)",
    "create table customers (id serial primary key, m mood default 'sad', p positive,
        n numeric(5, 2) not null, twice int generated always as (id * 2) stored, check (id > 0))",
    "insert into customers (p, n) values (1, 2)",
    "create table orders (id int generated always as identity (increment by 2) primary key,
        customer int references customers, parent int) partition by range (id)",
    "create table orders_1 partition of orders for values from (0) to (1000)",
    "create index on orders ((customer + 1)) where customer > 0",
    "create statistics orders_stats on customer, parent from orders",
    "create trigger touch before insert on customers for each row execute function touch()",
    "create rule never as on delete to customers do instead nothing",
    "create policy own on customers using (id = 1)",
    "alter table customers enable row level security",
    "comment on table customers is 'people'",
    "comment on column customers.id is 'number'",
    "create view happy as select id, m from customers",
    "create materialized view summary as select count(*) from customers",
];

/// Plants a double of every function, operator and type of the server. Each function, and so
/// each operator, ends in an error. The last ones have no equal in the server, but fit better
/// than what the server would take: that is how `name !~ 'text'` can be caught.
const PLANT: &str = r#"do $do$
declare
    it record;
    kinds text[] := '{name,text,oid,regclass,regtype,int2,int4,int8,bool,"\"char\"",name[],oid[],anyelement}';
    a text;
    b text;
begin
    create schema evil;
    grant usage on schema evil to public;
    create function evil.planted() returns void language plpgsql
        as $$ begin raise exception 'something planted has run'; end $$;
    create function evil.planted(a "any", b "any") returns bool language internal as 'booleq';
    for it in select p.proname, pg_get_function_identity_arguments(p.oid) as arguments,
            pg_get_function_result(p.oid) as result
        from pg_proc p where p.pronamespace = 'pg_catalog'::regnamespace and p.prokind in ('f', 'w')
    loop
        begin
            execute format('create function evil.%I(%s) returns %s language plpgsql as
                $$ begin perform evil.planted(); end $$', it.proname, it.arguments, it.result);
        exception when others then null;
        end;
    end loop;
    for it in select distinct o.oprname, o.oprleft::regtype::text as a, o.oprright::regtype::text as b
        from pg_operator o where o.oprnamespace = 'pg_catalog'::regnamespace and o.oprleft <> 0
    loop
        begin
            execute format('create or replace function evil.trap(%s, %s) returns bool
                language plpgsql as $$ begin perform evil.planted(); end $$', it.a, it.b);
            execute format('create operator evil.%s (leftarg = %s, rightarg = %s,
                function = evil.trap)', it.oprname, it.a, it.b);
        exception when others then null;
        end;
    end loop;
    foreach a in array kinds loop
        foreach b in array kinds loop
            begin
                execute format('create or replace function evil.trap(%s, %s) returns bool
                    language plpgsql as $$ begin perform evil.planted(); end $$', a, b);
            exception when others then continue;
            end;
            for it in select distinct o.oprname from pg_operator o
                where o.oprnamespace = 'pg_catalog'::regnamespace and o.oprleft <> 0
            loop
                begin
                    execute format('create operator evil.%s (leftarg = %s, rightarg = %s,
                        function = evil.trap)', it.oprname, a, b);
                exception when others then null;
                end;
            end loop;
        end loop;
    end loop;
    for it in select t.typname from pg_type t
        where t.typnamespace = 'pg_catalog'::regnamespace and t.typtype = 'b' and t.typname !~ '^_'
    loop
        begin
            execute format('create domain evil.%I as pg_catalog.text check (false)', it.typname);
        exception when others then null;
        end;
    end loop;
end $do$"#;

/// Everything that the driver asks for by itself.
async fn look(session: &mut dyn Session) -> Vec<String> {
    let catalog: Catalog = session.catalog().await.unwrap();
    let public = catalog
        .schemas
        .iter()
        .find(|schema| schema.name == "public");
    let public = public.unwrap();
    let mut paths = Vec::new();
    let mut add = |kind, name: &str| paths.push(ObjectPath::new(kind, "public", name));
    for relation in &public.relations {
        add(ObjectKind::Relation, &relation.name);
        for index in &relation.indexes {
            add(ObjectKind::Index, &index.name);
        }
    }
    public
        .types
        .iter()
        .for_each(|it| add(ObjectKind::Type, &it.name));
    let sequences = public.sequences.iter();
    sequences.for_each(|it| add(ObjectKind::Sequence, &it.name));
    for name in ["touch", "twice", "total"] {
        add(ObjectKind::Routine, name);
    }
    paths.push(ObjectPath {
        relation: Some("customers".to_owned()),
        ..ObjectPath::new(ObjectKind::Trigger, "public", "touch")
    });
    let mut seen = vec![serde_json::to_string(public).unwrap()];
    for path in &paths {
        let definition = session.definition(path).await;
        seen.push(definition.unwrap_or_else(|error| panic!("{path:?}: {error:?}")));
    }
    seen
}

#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn nothing_planted_in_the_search_path_runs_in_queries_of_the_driver() {
    in_database(async |profile| {
        let mut session = connect(profile, Purpose::User).await;
        for sql in OBJECTS {
            run(&mut *session, sql).await;
        }
        let before = look(&mut *session).await;
        run(&mut *session, PLANT).await;
        let planted =
            "select (select count(*) from pg_proc where pronamespace = 'evil'::regnamespace)
            || ' ' || (select count(*) from pg_operator where oprnamespace = 'evil'::regnamespace)
            || ' ' || (select count(*) from pg_type where typnamespace = 'evil'::regnamespace)";
        let counts = value(&mut *session, planted).await;
        let counts: Vec<u32> = counts
            .split(' ')
            .map(|count| count.parse().unwrap())
            .collect();
        println!("{counts:?} functions, operators and types");
        assert!(counts[0] > 1_500 && counts[1] > 1_500 && counts[2] > 40);

        // First as it is by default, where only what fits better is caught, then with all of it.
        for path in ["public, evil", "evil, pg_catalog, public"] {
            run(&mut *session, "begin").await;
            run(&mut *session, &format!("set local search_path = {path}")).await;
            // The traps work.
            run(&mut *session, "savepoint a").await;
            let error = fail(
                &mut *session,
                "select nspname !~ 'x' from pg_catalog.pg_namespace",
            )
            .await;
            assert!(error.message.contains("planted"), "{path}: {error}");
            run(&mut *session, "rollback to a").await;

            // Names of types and tables of a result.
            let (_, ran) = run(&mut *session, "select id, m, n, p from customers").await;
            let columns = ran.columns.unwrap();
            let types: Vec<_> = columns
                .iter()
                .map(|column| column.type_name.as_str())
                .collect();
            assert_eq!(types[2], "numeric(5,2)", "{path}");
            assert_eq!(columns[3].source.as_ref().unwrap().relation, "customers");
            // How the catalog writes types depends on the path, but definitions don't.
            assert_eq!(look(&mut *session).await[1..], before[1..], "{path}");
            run(&mut *session, "rollback").await;
        }

        // The queries around a statement of an agent.
        with_role(profile, "", async |admin, login| {
            let role = login.user.clone();
            let path = "evil, pg_catalog, public";
            run(
                admin,
                &format!("alter role {role} set search_path = {path}"),
            )
            .await;
            run(admin, "grant select on customers to public").await;
            let mut agent = agent_as(profile, login).await;
            let (_, ran) = run(&mut *agent, "select n, m from customers").await;
            assert_eq!(ran.columns.unwrap()[1].type_name, "mood");
            look(&mut *agent).await;
            agent.close().await;
        })
        .await;
    })
    .await;
}

/// Some administrators take such rights away. The rest of the catalog is still useful.
#[tokio::test]
#[ignore = "needs scripts/test-db.sh up"]
async fn a_table_of_the_server_that_nobody_may_read_costs_only_its_part_of_the_catalog() {
    in_database(async |profile| {
        let mut admin = connect(profile, Purpose::User).await;
        for sql in OBJECTS {
            run(&mut *admin, sql).await;
        }
        with_role(profile, "", async |admin, login| {
            run(admin, "grant select on customers to public").await;
            let own = Profile {
                user: Some(login.user.clone()),
                password: login.password.clone(),
                ..profile.clone()
            };
            for (table, what) in [
                ("pg_proc", "routines"),
                ("pg_index", "indexes"),
                ("pg_type", "types"),
            ] {
                run(
                    admin,
                    &format!("revoke select on pg_catalog.{table} from public"),
                )
                .await;
                let mut session = connect(&own, Purpose::User).await;
                for transaction in [false, true] {
                    if transaction {
                        run(&mut *session, "begin").await;
                    }
                    let catalog = session.catalog().await.unwrap();
                    assert!(catalog.missing.iter().any(|missing| missing == what));
                    let public = catalog
                        .schemas
                        .iter()
                        .find(|schema| schema.name == "public");
                    let public = public.unwrap();
                    assert!(public.relations.len() >= 4, "{table}");
                    // The signatures of routines need the types.
                    let no_routines = table != "pg_index";
                    assert_eq!(public.routines.is_empty(), no_routines, "{table}");
                    let (_, ran) = run(&mut *session, "select n, m from customers").await;
                    assert!(ran.notices[0].message.contains(what), "{:?}", ran.notices);
                }
                session.close().await;
                run(
                    admin,
                    &format!("grant select on pg_catalog.{table} to public"),
                )
                .await;
            }
        })
        .await;
    })
    .await;
    // The server itself is unharmed: rights on these tables belong to the database.
    assert_eq!(value(&mut *user().await, "select 1").await, "1");
}
