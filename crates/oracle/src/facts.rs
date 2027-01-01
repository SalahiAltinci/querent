//! Whether a table is simple: a change of its rows then does nothing but what its keys and
//! triggers say, which are told. Oracle lets no function of somebody into a default or a check, so
//! it is left to look for them in virtual columns, which the indexes on expressions have too.

use std::collections::HashSet;

use querent_core::{
    Error,
    facts::{Change, Doubt, Facts, FollowUp, ObjectName, Question, Reference, TableFacts},
};

use crate::{
    call::Bind,
    server::{Rows, Server},
};

/// What `all_tables` says about a table that keeps its rows itself and in the usual way. An older
/// server has fewer of these columns, and none of what they tell.
const USUAL: [(&str, &str); 15] = [
    ("CLUSTER_NAME", ""),
    ("IOT_TYPE", ""),
    ("TEMPORARY", "N"),
    ("SECONDARY", "N"),
    ("NESTED", "NO"),
    ("DROPPED", "NO"),
    ("CONTAINER_DATA", "NO"),
    ("DUPLICATED", "N"),
    ("SHARDED", "N"),
    ("EXTERNALLY_SHARDED", "N"),
    ("EXTERNALLY_DUPLICATED", "N"),
    ("EXTERNAL", "NO"),
    ("HYBRID", "NO"),
    ("EXTENDED_DATA_LINK", "NO"),
    ("HAS_RESERVABLE_COLUMN", "NO"),
];

/// Columns of `all_tables` that were looked at for this file. A test fails when a server has
/// another one.
pub const KNOWN_COLUMNS: &str = "OWNER TABLE_NAME TABLESPACE_NAME CLUSTER_NAME IOT_NAME STATUS \
    PCT_FREE PCT_USED INI_TRANS MAX_TRANS INITIAL_EXTENT NEXT_EXTENT MIN_EXTENTS MAX_EXTENTS \
    PCT_INCREASE FREELISTS FREELIST_GROUPS LOGGING BACKED_UP NUM_ROWS BLOCKS EMPTY_BLOCKS \
    AVG_SPACE CHAIN_CNT AVG_ROW_LEN AVG_SPACE_FREELIST_BLOCKS NUM_FREELIST_BLOCKS DEGREE \
    INSTANCES CACHE TABLE_LOCK SAMPLE_SIZE LAST_ANALYZED PARTITIONED IOT_TYPE TEMPORARY \
    SECONDARY NESTED BUFFER_POOL FLASH_CACHE CELL_FLASH_CACHE ROW_MOVEMENT GLOBAL_STATS \
    USER_STATS DURATION SKIP_CORRUPT MONITORING CLUSTER_OWNER DEPENDENCIES COMPRESSION \
    COMPRESS_FOR DROPPED READ_ONLY SEGMENT_CREATED RESULT_CACHE CLUSTERING ACTIVITY_TRACKING \
    DML_TIMESTAMP HAS_IDENTITY CONTAINER_DATA INMEMORY INMEMORY_PRIORITY INMEMORY_DISTRIBUTE \
    INMEMORY_COMPRESSION INMEMORY_DUPLICATE DEFAULT_COLLATION DUPLICATED SYNCHRONOUS_DUPLICATED \
    SHARDED EXTERNALLY_SHARDED EXTERNALLY_DUPLICATED EXTERNAL HYBRID CELLMEMORY \
    CONTAINERS_DEFAULT CONTAINER_MAP EXTENDED_DATA_LINK EXTENDED_DATA_LINK_MAP INMEMORY_SERVICE \
    INMEMORY_SERVICE_NAME CONTAINER_MAP_OBJECT MEMOPTIMIZE_READ MEMOPTIMIZE_WRITE \
    HAS_SENSITIVE_COLUMN ADMIT_NULL DATA_LINK_DML_ENABLED LOGICAL_REPLICATION STAGING \
    ROW_CHANGE_TRACKING HAS_RESERVABLE_COLUMN VECTOR_INDEX_TYPE POSTCOMMIT_DUPLICATED";

const TABLE_COLUMNS: &str = "select column_name from sys.all_tab_columns \
where owner = 'SYS' and table_name = 'ALL_TABLES'";

/// The user that has signed in, and whether the server shows it every trigger.
const LOGIN: &str = "select sys_context('USERENV', 'SESSION_USER'), \
(select count(*) from sys.session_privs where privilege = 'CREATE ANY TRIGGER') from sys.dual";

/// A name that is no table.
const OTHER: &str = "select 'V' from sys.all_views where owner = :1 and view_name = :2 \
union all select 'S' from sys.all_synonyms \
where owner in (:3, 'PUBLIC') and synonym_name = :4 \
union all select 'O' from sys.all_object_tables where owner = :5 and table_name = :6";

const COLUMNS: &str = "select column_name, data_type_owner, virtual_column, hidden_column, \
data_default from sys.all_tab_cols where owner = :1 and table_name = :2 order by column_id";

/// The first column says what each row is about. Whether somebody audits the
/// table, with a function that runs each time, the server tells only its administrators.
const AROUND: &str = "select 'policy', null from sys.all_policies \
where object_owner = :1 and object_name = :2 and enable = 'YES' \
union all select 'log', null from sys.all_mview_logs where log_owner = :3 and master = :4 \
union all select 'copied', null from sys.all_mview_detail_relations \
where detailobj_owner = :5 and detailobj_name = :6 \
union all select 'copy', null from sys.all_mviews where owner = :7 and container_name = :8 \
union all select 'index', index_type from sys.all_indexes \
where table_owner = :9 and table_name = :10 \
union all select 'trigger', triggering_event from sys.all_triggers \
where table_owner = :11 and table_name = :12 and status = 'ENABLED'";

// Joined, these take the server many seconds, see `catalog.rs`.

/// The keys of a table that others can refer to, with their columns.
const KEYS: &str = "select constraint_name, column_name from sys.all_cons_columns \
where owner = :1 and table_name = :2 and position is not null order by constraint_name, position";

const REFERENCES: &str = "select owner, table_name, constraint_name, delete_rule, \
r_constraint_name from sys.all_constraints \
where r_owner = :1 and constraint_type = 'R' and status = 'ENABLED' and r_constraint_name in \
(select constraint_name from sys.all_constraints where owner = :2 and table_name = :3 \
and constraint_type in ('P', 'U')) order by 1, 2, 3";

const REFERENCE_COLUMNS: &str = "select column_name from sys.all_cons_columns \
where owner = :1 and constraint_name = :2 order by position";

const EVENTS: &str = "select triggering_event from sys.all_triggers \
where base_object_type not in ('TABLE', 'VIEW') and status = 'ENABLED'";

const FUNCTION: Doubt = "has a column or an index with a function of somebody";
const HIDDEN: Doubt = "belongs to another user, and can have triggers that this login can't see";

fn at(row: &[Option<String>], place: usize) -> &str {
    row.get(place)
        .and_then(Option::as_deref)
        .unwrap_or_default()
}

/// The server writes what isn't its own with an owner: `"SHOP"."PRICE_OF"("ID")`.
fn names_an_owner(expression: &str) -> bool {
    let packed: String = expression.split_whitespace().collect();
    packed.is_empty() || packed.contains("\".\"")
}

struct Login {
    user: String,
    sees_all: bool,
}

pub async fn load(server: &mut Server, question: &Question) -> Result<Facts, Error> {
    let schema = server.schema.clone();
    let rows = server.ask(LOGIN, &[]).await?;
    let login = Login {
        user: rows.first().map_or("", |row| at(row, 0)).to_owned(),
        sees_all: rows.first().is_some_and(|row| at(row, 1) != "0"),
    };
    let rows = server.ask(TABLE_COLUMNS, &[]).await?;
    let known: HashSet<&str> = rows.iter().map(|row| at(row, 0)).collect();
    let usual: Vec<_> = USUAL
        .into_iter()
        .filter(|(column, _)| known.contains(column))
        .collect();
    let mut facts = Facts {
        // None of those that the words know by themselves.
        types: vec![Some("isn't a type that Querent knows"); question.types.len()],
        new_schema: schema.clone(),
        ..Facts::default()
    };
    for name in &question.tables {
        let owner = name.schema.as_deref().unwrap_or(&schema);
        let found = table(server, owner, name, &usual, &login).await?;
        facts.tables.push(found);
    }
    for name in &question.sequences {
        let owner = name.schema.as_deref().unwrap_or(&schema);
        let sql = "select 'x' from sys.all_sequences \
            where sequence_owner = :1 and sequence_name = :2";
        let found = server.ask(sql, &texts(&[owner, &name.name])).await?;
        facts.sequences.push(!found.is_empty());
    }
    facts.routines = routines(server, &question.routines).await?;
    for row in server.ask(EVENTS, &[]).await? {
        let event = at(&row, 0).to_uppercase();
        // The beginning and the end of a session aren't part of a statement.
        let is_outside = |word: &str| {
            let outside = ["OR", "LOGON", "LOGOFF", "STARTUP", "SHUTDOWN"];
            outside.contains(&word)
        };
        if event.split_whitespace().all(is_outside) {
            continue;
        }
        const WAITS: Doubt = "has triggers that wait for definitions";
        facts.definition_doubt = Some(WAITS);
        if event.contains("ERROR") || event.contains("SUSPEND") {
            facts.doubt = Some("has triggers that wait for errors");
        }
    }
    Ok(facts)
}

fn texts<'a>(all: &[&'a str]) -> Vec<Bind<'a>> {
    all.iter().map(|one| Bind::Text(one)).collect()
}

/// Everything that can be called, or can stand for something that can.
async fn routines(server: &mut Server, names: &[String]) -> Result<Vec<String>, Error> {
    let mut found = Vec::new();
    for names in names.chunks(100) {
        let places: Vec<String> = (1..=names.len()).map(|at| format!(":{at}")).collect();
        let sql = format!(
            "select distinct object_name from sys.all_objects where oracle_maintained = 'N' \
             and object_type in ('FUNCTION', 'PROCEDURE', 'PACKAGE', 'SYNONYM', 'OPERATOR', \
             'TYPE') and object_name in ({})",
            places.join(", ")
        );
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let rows = server.ask(&sql, &texts(&names)).await?;
        found.extend(rows.iter().map(|row| at(row, 0).to_owned()));
    }
    Ok(found)
}

async fn table(
    server: &mut Server,
    owner: &str,
    name: &ObjectName,
    usual: &[(&str, &str)],
    login: &Login,
) -> Result<Option<TableFacts>, Error> {
    let columns: Vec<&str> = usual.iter().map(|(column, _)| *column).collect();
    let sql = format!(
        "select {} from sys.all_tables where owner = :1 and table_name = :2",
        columns.join(", ")
    );
    let name = &*name.name;
    let path = [owner, name];
    let mut table = TableFacts {
        schema: owner.to_owned(),
        name: name.to_owned(),
        ..TableFacts::default()
    };
    let rows = server.ask(&sql, &texts(&path)).await?;
    let Some(row) = rows.first() else {
        let binds = texts(&[owner, name, owner, name, owner, name]);
        let rows = server.ask(OTHER, &binds).await?;
        let Some(kind) = rows.first() else {
            return Ok(None);
        };
        table.doubt = Some(match at(kind, 0) {
            "V" => "is a view",
            "S" => "is another name for something else",
            _ => "has a type of its own",
        });
        return Ok(Some(table));
    };
    let is_usual = usual
        .iter()
        .enumerate()
        .all(|(place, (_, value))| at(row, place).trim() == *value);

    let (mut has_type, mut has_function) = (false, false);
    for row in server.ask(COLUMNS, &texts(&path)).await? {
        has_type |= !at(&row, 1).is_empty();
        has_function |= at(&row, 2) != "NO" && names_an_owner(at(&row, 4));
        if at(&row, 3) == "NO" {
            table.columns.push(at(&row, 0).to_owned());
        }
    }
    let binds: Vec<&str> = path.iter().copied().cycle().take(12).collect();
    let around = server.ask(AROUND, &texts(&binds)).await?;
    let has = |what: &str| around.iter().any(|row| at(row, 0) == what);
    let is_known = |kind: &str| {
        let kind = kind.strip_prefix("FUNCTION-BASED ").unwrap_or(kind);
        matches!(kind, "NORMAL" | "NORMAL/REV" | "BITMAP" | "LOB")
    };
    let mut indexes = around.iter().filter(|row| at(row, 0) == "index");
    let has_odd_index = indexes.any(|row| !is_known(at(row, 1)));
    table.triggers = triggers(&around);
    table.doubt = [
        (!is_usual, "isn't an ordinary table"),
        (has("copy"), "is a view"),
        (has_type, "has a column of a type that can run something"),
        (has_function, FUNCTION),
        (has("policy"), "has policies"),
        (
            has("log") || has("copied"),
            "has a materialized view that follows it",
        ),
        (has_odd_index, "has an index of an unusual kind"),
        (owner != login.user && !login.sees_all, HIDDEN),
    ]
    .into_iter()
    .find_map(|(holds, doubt)| holds.then_some(doubt));
    table.referred_by = references(server, owner, name).await?;
    Ok(Some(table))
}

fn triggers(around: &Rows) -> Vec<Change> {
    let events = around.iter().filter(|row| at(row, 0) == "trigger");
    let events: String = events.map(|row| format!(" {} ", at(row, 1))).collect();
    let kinds = [
        ("INSERT", Change::Insert),
        ("UPDATE", Change::Update),
        ("DELETE", Change::Delete),
    ];
    let has = |kind: &str| events.split_whitespace().any(|word| word == kind);
    let found = kinds.into_iter().filter(|(kind, _)| has(kind));
    found.map(|(_, change)| change).collect()
}

async fn references(
    server: &mut Server,
    owner: &str,
    table: &str,
) -> Result<Vec<Reference>, Error> {
    let rows = server
        .ask(REFERENCES, &texts(&[owner, owner, table]))
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let keys = server.ask(KEYS, &texts(&[owner, table])).await?;
    let mut found = Vec::new();
    for row in rows {
        let columns = texts(&[at(&row, 0), at(&row, 2)]);
        let columns = server.ask(REFERENCE_COLUMNS, &columns).await?;
        let target = keys.iter().filter(|key| at(key, 0) == at(&row, 4));
        found.push(Reference {
            schema: at(&row, 0).to_owned(),
            name: at(&row, 1).to_owned(),
            columns: columns.iter().map(|row| at(row, 0).to_owned()).collect(),
            target_columns: target.map(|key| at(key, 1).to_owned()).collect(),
            on_delete: match at(&row, 3) {
                "NO ACTION" => FollowUp::Nothing,
                "CASCADE" => FollowUp::Cascade,
                _ => FollowUp::Set,
            },
            on_update: FollowUp::Nothing,
        });
    }
    Ok(found)
}
