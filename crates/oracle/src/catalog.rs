//! Loads the catalog from the `all_*` views, with a few queries for each kind of object. Oracle brings
//! dozens of schemas along, and these are left out, unless one is the current schema.
//!
//! The catalog has no places for two kinds of objects, so they go into others:
//!
//! - A package is a type of its name, because types and packages share their names. Its members
//!   are routines with `package`.
//! - A synonym looks like what it stands for, with a comment that says so. Those for everybody
//!   are in the schema `PUBLIC`.
#![allow(
    clippy::needless_update,
    reason = "another task can add a field to a type of the catalog"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry};

use querent_core::{
    Error, ErrorKind,
    catalog::{
        Argument, ArgumentMode, Catalog, Check, ForeignKey, Identity, Index, IndexPart, Key,
        Relation, RelationColumn, RelationKind, Routine, RoutineKind, Schema, Sequence, Trigger,
        Type, TypeKind,
    },
};

use crate::{
    call::Bind,
    names::{Names, Spelled, just_a_name},
    server::{Rows, Server},
};

const PUBLIC: &str = "PUBLIC";
/// A synonym can stand for another one.
const MOST_STEPS: usize = 5;

// In the queries, `{only}` stands for the condition on `owner` and `table_name`, or on the
// columns that are named there: `{only:name}` or `{only:name:owner}`.
//
// The views are large queries themselves, and whoever asks them for all schemas makes the server go
// through the objects of everybody, for a handful of tables as for thousands. So only the queries
// that find objects do that. Those that describe them name the schemas that have some, and the
// server goes straight to these. The texts are the same for every user and schema, because planning
// a new one takes the server longer than answering it. The first column of a query that describes is
// the one that its condition compares with the names of the schemas, see `Only::ask`.

/// Without this, the server compares how many rows it expected with how many came, and plans the
/// query anew the next time, up to six times in a row and not always better. The parameter exists
/// since 11.2. Oracle documents none that does the same: `optimizer_adaptive_statistics` leaves this
/// on for single tables. A server that doesn't know it ignores the hint.
const HINTS: &str = "/*+ opt_param('_optimizer_use_feedback' 'false') */";

/// For how many schemas a query asks at a time. The server plans for as many as there are places,
/// and not for as many as are named there. So the short list is for most users, and the long one
/// saves round trips for those who see many schemas.
const FEW_SCHEMAS: usize = 10;
const MANY_SCHEMAS: usize = 100;

const NO_TABLES: &str = "\
select owner, table_name, 'E' from sys.all_external_tables where {only} \
union all select owner, view_name, 'V' from sys.all_views where {only:view_name} \
union all select owner, mview_name, 'M' from sys.all_mviews where {only:mview_name}";

/// Also the external ones, and those behind materialized views.
const TABLES: &str = "\
select owner, table_name, partitioned, num_rows, iot_type, nested, secondary, dropped \
from sys.all_tables where {only}";

/// Those with one object in each row (`create table ... of`) aren't among the others.
const OBJECT_TABLES: &str = "\
select owner, table_name, partitioned, num_rows, iot_type, nested, secondary, dropped \
from sys.all_object_tables where {only}";

/// Also columns that `*` leaves out, but not those that the server adds for itself.
const COLUMNS: &str = "\
select owner, table_name, column_name, data_type, data_type_owner, data_length, \
data_precision, data_scale, char_length, char_used, nullable, virtual_column \
from sys.all_tab_cols \
where (hidden_column = 'NO' or user_generated = 'YES') and {only} \
order by owner, table_name, internal_column_id";

const DEFAULTS: &str = "\
select owner, table_name, column_name, data_default from sys.all_tab_cols \
where default_length > 0 and user_generated = 'YES' and {only}";

const IDENTITIES: &str = "\
select owner, table_name, column_name, generation_type, sequence_name \
from sys.all_tab_identity_cols where {only}";

const TABLE_COMMENTS: &str = "\
select owner, table_name, comments from sys.all_tab_comments \
where comments is not null and {only} \
union all select owner, mview_name, comments from sys.all_mview_comments \
where comments is not null and {only:mview_name}";

const COLUMN_COMMENTS: &str = "\
select owner, table_name, column_name, comments from sys.all_col_comments \
where comments is not null and {only}";

const CONSTRAINTS: &str = "\
select owner, constraint_name, constraint_type, table_name, r_owner, r_constraint_name, \
delete_rule, status, search_condition \
from sys.all_constraints where constraint_type in ('P', 'U', 'R', 'C') and {only} \
order by constraint_name";

const CONSTRAINT_COLUMNS: &str = "\
select owner, constraint_name, column_name from sys.all_cons_columns \
where position is not null and {only} order by owner, constraint_name, position";

/// The other ends of the foreign keys of one table.
const TARGETS: &str = "\
select distinct t.owner, t.constraint_name, t.table_name, c.column_name, c.position \
from sys.all_constraints r join sys.all_constraints t \
on t.owner = r.r_owner and t.constraint_name = r.r_constraint_name \
join sys.all_cons_columns c \
on c.owner = t.owner and c.constraint_name = t.constraint_name \
where r.constraint_type = 'R' and {only:r.table_name:r.owner} \
and (t.owner <> r.owner or t.table_name <> r.table_name) order by 1, 2, 5";

const INDEXES: &str = "\
select table_owner, table_name, owner, index_name, uniqueness, index_type, ityp_name \
from sys.all_indexes where index_type <> 'LOB' and {only:table_name:table_owner} \
order by index_name";

const INDEX_COLUMNS: &str = "\
select table_owner, index_owner, index_name, column_position, column_name \
from sys.all_ind_columns where {only:table_name:table_owner} \
order by index_owner, index_name, column_position";

const INDEX_EXPRESSIONS: &str = "\
select table_owner, index_owner, index_name, column_position, column_expression \
from sys.all_ind_expressions where {only:table_name:table_owner}";

const TRIGGERS: &str = "\
select table_owner, table_name, trigger_name, trigger_type, triggering_event, when_clause \
from sys.all_triggers where base_object_type in ('TABLE', 'VIEW') \
and {only:table_name:table_owner} order by trigger_name";

/// Functions, procedures, packages and their members.
const ROUTINES: &str = "\
select owner, object_name, procedure_name, object_type, subprogram_id, aggregate \
from sys.all_procedures where object_type in ('FUNCTION', 'PROCEDURE', 'PACKAGE') \
and {only:object_name} order by owner, object_name, subprogram_id";

const ARGUMENTS: &str = "\
select owner, nvl(package_name, object_name), subprogram_id, argument_name, position, in_out, \
defaulted, data_type, pls_type, type_owner, type_name, type_subname \
from sys.all_arguments where data_level = 0 and data_type is not null \
and {only:object_name} order by owner, package_name, object_name, subprogram_id, sequence";

/// Without those that the server makes up for packages and queries.
const TYPES: &str = "\
select t.owner, t.type_name, t.typecode, c.coll_type, c.upper_bound, c.elem_type_name, \
c.elem_type_owner, c.length, c.precision, c.scale, c.char_used \
from sys.all_types t left join sys.all_coll_types c \
on c.owner = t.owner and c.type_name = t.type_name \
where t.type_name not like 'SYS\\_PLSQL\\_%' escape '\\' \
and t.type_name not like 'SYSTP%==' and {only:t.type_name:t.owner} order by t.type_name";

const TYPE_FIELDS: &str = "\
select owner, type_name, attr_name, attr_type_name, attr_type_owner, length, precision, \
scale, char_used from sys.all_type_attrs where {only:type_name} \
order by owner, type_name, attr_no";

/// Since version 23.
const DOMAINS: &str = "\
select owner, domain_name, data_type, data_length, data_precision, data_scale, char_length \
from sys.all_domain_cols where {only:domain_name} order by owner, domain_name, column_id";

const SEQUENCES: &str = "\
select sequence_owner, sequence_name from sys.all_sequences \
where {only:sequence_name:sequence_owner} order by sequence_name";

const SYNONYMS: &str = "\
select owner, synonym_name, table_owner, table_name from sys.all_synonyms \
where db_link is null and table_owner is not null and (owner <> 'PUBLIC' or table_owner \
not in (select username from sys.all_users where oracle_maintained = 'Y')) and owner not in \
(select username from sys.all_users where oracle_maintained = 'Y' and username <> :1) \
order by synonym_name";

/// An owner and the name of something that it has.
pub type Path = (String, String);

/// Everything, or only what belongs to some schemas or to one object.
#[derive(Clone, Copy)]
pub enum Only<'a> {
    All,
    In(&'a BTreeSet<String>),
    One(&'a Path),
}

impl Only<'_> {
    pub async fn ask(self, server: &mut Server, query: &str) -> Result<Rows, Error> {
        match self {
            // The current schema counts also when it came with the server.
            Self::All => {
                let schema = server.schema.clone();
                let condition = |_: &str, owner: &str| {
                    format!(
                        "{owner} <> '{PUBLIC}' and {owner} not in (select username from \
                         sys.all_users where oracle_maintained = 'Y' and username <> :1)"
                    )
                };
                ask(server, query, condition, &[&schema]).await
            }
            Self::One((schema, name)) => {
                let condition = |name: &str, owner: &str| format!("{owner} = :1 and {name} = :2");
                ask(server, query, condition, &[schema, name]).await
            }
            Self::In(schemas) => {
                let schemas: Vec<&str> = schemas.iter().map(String::as_str).collect();
                let places = places_for(schemas.len());
                let list = vec![":1"; places].join(", ");
                let condition = |_: &str, owner: &str| format!("{owner} in ({list})");
                let mut rows = Rows::new();
                for some in schemas.chunks(places) {
                    // The places that are left name the first one again.
                    let mut names = some.to_vec();
                    names.resize(places, some[0]);
                    let mut found = ask(server, query, &condition, &names).await?;
                    // A session can compare without regard to case (`nls_comp`). Then the rows of
                    // `"a"` come for `A` too, and once more when `"a"` is in another list.
                    found.retain(
                        |row| matches!(&row[..], [Some(owner), ..] if some.contains(&&owner[..])),
                    );
                    rows.extend(found);
                }
                Ok(rows)
            }
        }
    }
}

fn places_for(schemas: usize) -> usize {
    if schemas > 3 * FEW_SCHEMAS {
        MANY_SCHEMAS
    } else {
        FEW_SCHEMAS
    }
}

/// Puts the condition, which gets the names of both columns, into its places.
async fn ask(
    server: &mut Server,
    query: &str,
    condition: impl Fn(&str, &str) -> String,
    values: &[&str],
) -> Result<Rows, Error> {
    let mut text = String::new();
    // The server takes them by their places, also those of the same name.
    let mut binds = Vec::new();
    let mut parts = query.split("{only");
    text.push_str(parts.next().unwrap_or_default());
    for part in parts {
        let (columns, rest) = part.split_once('}').unwrap_or(("", part));
        let mut columns = columns.split(':').skip(1);
        let name = columns.next().unwrap_or("table_name");
        let owner = columns.next().unwrap_or("owner");
        text.push_str(&condition(name, owner));
        binds.extend(values.iter().map(|value| Bind::Text(value)));
        text.push_str(rest);
    }
    server.ask(&with_hints(&text), &binds).await
}

fn with_hints(query: &str) -> String {
    query.replacen("select", &format!("select {HINTS}"), 1)
}

/// Tables and views before they go into their schemas.
pub struct Relations {
    pub found: HashMap<Path, Relation>,
    order: Vec<Path>,
    /// The table and column that a sequence numbers.
    identities: HashMap<Path, (String, String)>,
}

impl Relations {
    /// If it is there already, that one counts, see `TABLES`.
    fn add(&mut self, path: Path, kind: RelationKind, row_estimate: Option<u64>) {
        if let Entry::Vacant(place) = self.found.entry(path) {
            self.order.push(place.key().clone());
            let name = place.key().1.clone();
            place.insert(Relation {
                name,
                kind,
                row_estimate,
                ..Relation::default()
            });
        }
    }
}

type Schemas = BTreeMap<String, Schema>;

pub async fn load(server: &mut Server) -> Result<Catalog, Error> {
    let schema = server.schema.clone();
    let maintained = "select username from sys.all_users where oracle_maintained = 'Y'";
    let maintained = server.ask(&with_hints(maintained), &[]).await?;
    let maintained: HashSet<String> = maintained.into_iter().flatten().flatten().collect();
    let mut schemas = Schemas::new();
    schemas.insert(schema.clone(), Schema::default());

    let mut relations = load_relations(server, Only::All).await?;
    for path in std::mem::take(&mut relations.order) {
        if let Some(relation) = relations.found.remove(&path) {
            schemas.entry(path.0).or_default().relations.push(relation);
        }
    }
    load_routines(server, &mut schemas).await?;
    load_types(server, &mut schemas).await?;
    for row in Only::All.ask(server, SEQUENCES).await? {
        let path = path_of(row_of(row)?);
        let owned_by = relations.identities.remove(&path);
        let schema = schemas.entry(path.0).or_default();
        schema.sequences.push(Sequence {
            name: path.1,
            owned_by,
            ..Sequence::default()
        });
    }
    let synonyms = with_hints(SYNONYMS);
    let synonyms = server.ask(&synonyms, &[Bind::Text(&schema)]).await?;
    add_synonyms(synonyms, &mut schemas)?;

    let mut default_schemas = vec![schema];
    if schemas.contains_key(PUBLIC) {
        default_schemas.push(PUBLIC.to_owned());
    }
    let [major, minor, patch, ..] = server.version;
    let schemas = schemas.into_iter().map(|(name, schema)| Schema {
        system: maintained.contains(&name),
        name,
        ..schema
    });
    Ok(Catalog {
        server: format!("Oracle Database {major}.{minor}.{patch}"),
        default_schemas,
        schemas: schemas.collect(),
        ..Catalog::default()
    })
}

pub async fn load_relations(server: &mut Server, only: Only<'_>) -> Result<Relations, Error> {
    let mut relations = Relations {
        found: HashMap::new(),
        order: Vec::new(),
        identities: HashMap::new(),
    };
    let rows = only.ask(server, NO_TABLES).await?;
    let mut schemas = owners_in(&rows);
    for row in rows {
        let [owner, name, kind] = row_of(row)?;
        let kind = match text(kind).as_str() {
            "E" => RelationKind::ForeignTable,
            "V" => RelationKind::View,
            _ => RelationKind::MaterializedView,
        };
        relations.add(path_of([owner, name]), kind, None);
    }
    for query in [TABLES, OBJECT_TABLES] {
        if matches!(only, Only::One(path) if relations.found.contains_key(path)) {
            break;
        }
        let rows = only.ask(server, query).await?;
        schemas.extend(owners_in(&rows));
        add_tables(rows, &mut relations)?;
    }
    relations.order.sort_by(|a, b| a.1.cmp(&b.1));
    let only = match only {
        Only::One(_) => only,
        _ => Only::In(&schemas),
    };
    load_columns(server, only, &mut relations).await?;
    let found = &mut relations.found;
    for row in only.ask(server, TABLE_COMMENTS).await? {
        let [owner, table, comment] = row_of(row)?;
        if let Some(relation) = found.get_mut(&path_of([owner, table])) {
            // The server gives each materialized view this one.
            let is_own = |comment: &String| !comment.starts_with("snapshot table for snapshot ");
            relation.comment = comment.filter(is_own).or(relation.comment.take());
        }
    }
    for row in only.ask(server, COLUMN_COMMENTS).await? {
        let [owner, table, column, comment] = row_of(row)?;
        let relation = found.get_mut(&path_of([owner, table]));
        let mut columns = relation.into_iter().flat_map(|found| &mut found.columns);
        let column = text(column);
        if let Some(found) = columns.find(|found| found.name == column) {
            found.comment = comment;
        }
    }
    load_constraints(server, only, found).await?;
    load_indexes(server, only, found).await?;
    for row in only.ask(server, TRIGGERS).await? {
        let [owner, table, name, time, event, condition] = row_of(row)?;
        if let Some(relation) = found.get_mut(&path_of([owner, table])) {
            relation.triggers.push(Trigger {
                name: text(name),
                action: trigger_action(&text(time), &text(event), condition.as_deref()),
                ..Trigger::default()
            });
        }
    }
    Ok(relations)
}

/// The first column of each row.
fn owners_in(rows: &Rows) -> BTreeSet<String> {
    let owners = rows.iter().filter_map(|row| row.first().cloned().flatten());
    owners.collect()
}

/// Leaves out those that only serve others: what belongs to another table or to an index, and what
/// is in the recycle bin.
fn add_tables(rows: Rows, relations: &mut Relations) -> Result<(), Error> {
    for row in rows {
        let [
            owner,
            name,
            partitioned,
            rows,
            part_of,
            nested,
            helper,
            dropped,
        ] = row_of(row)?;
        let path = path_of([owner, name]);
        let is_overflow = part_of.is_some_and(|part| part != "IOT");
        if is_overflow || is_yes(nested) || is_yes(helper) || is_yes(dropped) {
            continue;
        }
        let kind = if is_yes(partitioned) {
            RelationKind::PartitionedTable
        } else {
            RelationKind::Table
        };
        let rows = rows.and_then(|rows| rows.parse().ok());
        relations.add(path, kind, rows);
    }
    Ok(())
}

async fn load_columns(
    server: &mut Server,
    only: Only<'_>,
    relations: &mut Relations,
) -> Result<(), Error> {
    let schema = server.schema.clone();
    let names = Names { schema: &schema };
    let mut defaults: HashMap<(Path, String), String> = HashMap::new();
    for row in only.ask(server, DEFAULTS).await? {
        let [owner, table, column, default] = row_of(row)?;
        let key = (path_of([owner, table]), text(column));
        defaults.insert(key, text(default).trim().to_owned());
    }
    let mut identities: HashMap<(Path, String), Identity> = HashMap::new();
    for row in only.ask(server, IDENTITIES).await? {
        let [owner, table, column, generated, sequence] = row_of(row)?;
        let (path, column) = (path_of([owner, table]), text(column));
        let sequence = (path.0.clone(), text(sequence));
        let owned_by = (path.1.clone(), column.clone());
        relations.identities.insert(sequence, owned_by);
        let identity = match text(generated).as_str() {
            "ALWAYS" => Identity::Always,
            _ => Identity::ByDefault,
        };
        identities.insert((path, column), identity);
    }
    for row in only.ask(server, COLUMNS).await? {
        let [
            owner,
            table,
            name,
            type_name,
            type_owner,
            bytes,
            precision,
            scale,
            characters,
            unit,
            nullable,
            computed,
        ] = row_of(row)?;
        let key = (path_of([owner, table]), text(name));
        let Some(relation) = relations.found.get_mut(&key.0) else {
            continue;
        };
        let identity = identities.remove(&key);
        // That of an identity column only names its sequence.
        let expression = defaults
            .remove(&key)
            .filter(|default| identity.is_none() && !default.is_empty());
        let (default, generated) = if is_yes(computed) {
            (None, expression)
        } else {
            (expression, None)
        };
        relation.columns.push(RelationColumn {
            name: key.1,
            type_name: names.spelled(Spelled {
                name: text(type_name),
                owner: type_owner,
                length: longer_than_zero(characters).or(bytes),
                precision,
                scale,
                unit,
            }),
            nullable: nullable.as_deref() != Some("N"),
            default,
            generated,
            identity,
            ..RelationColumn::default()
        });
    }
    Ok(())
}

async fn load_constraints(
    server: &mut Server,
    only: Only<'_>,
    found: &mut HashMap<Path, Relation>,
) -> Result<(), Error> {
    let rows = only.ask(server, CONSTRAINTS).await?;
    let mut columns: HashMap<Path, Vec<String>> = HashMap::new();
    for row in only.ask(server, CONSTRAINT_COLUMNS).await? {
        let [owner, name, column] = row_of(row)?;
        let columns = columns.entry(path_of([owner, name])).or_default();
        columns.push(text(column));
    }
    // From the name of a key to its table.
    let mut targets: HashMap<Path, Path> = HashMap::new();
    if matches!(only, Only::One(_)) {
        for row in only.ask(server, TARGETS).await? {
            let [owner, name, table, column, _] = row_of(row)?;
            let key = path_of([owner, name]);
            targets.insert(key.clone(), (key.0.clone(), text(table)));
            columns.entry(key).or_default().push(text(column));
        }
    }
    for row in &rows {
        if let [Some(owner), Some(name), Some(kind), Some(table), ..] = &row[..]
            && matches!(kind.as_str(), "P" | "U")
        {
            let target = (owner.clone(), table.clone());
            targets.insert((owner.clone(), name.clone()), target);
        }
    }
    for row in rows {
        let [
            owner,
            name,
            kind,
            table,
            other_owner,
            other,
            on_delete,
            status,
            condition,
        ] = row_of(row)?;
        let path = path_of([owner, name]);
        let Some(relation) = found.get_mut(&(path.0.clone(), text(table))) else {
            continue;
        };
        let columns_of = |key: &Path| columns.get(key).cloned().unwrap_or_default();
        let key = Key {
            name: Some(path.1.clone()),
            columns: columns_of(&path),
            ..Key::default()
        };
        match text(kind).as_str() {
            "P" => relation.primary_key = Some(key),
            "U" => relation.unique_keys.push(key),
            "R" => {
                let target = path_of([other_owner, other]);
                // Without rights on the other table, there is nothing to say about it.
                if let Some((target_schema, target_relation)) = targets.get(&target).cloned() {
                    relation.foreign_keys.push(ForeignKey {
                        name: key.name,
                        columns: key.columns,
                        target_schema,
                        target_relation,
                        target_columns: columns_of(&target),
                        on_delete: on_delete.filter(|rule| rule != "NO ACTION"),
                        ..ForeignKey::default()
                    });
                }
            }
            _ => {
                let mut expression = text(condition).trim().to_owned();
                if text(status) == "DISABLED" {
                    expression.push_str(" disable");
                }
                if !only_forbids_null(&expression) {
                    relation.checks.push(Check {
                        name: key.name,
                        expression,
                        ..Check::default()
                    });
                }
            }
        }
    }
    Ok(())
}

async fn load_indexes(
    server: &mut Server,
    only: Only<'_>,
    found: &mut HashMap<Path, Relation>,
) -> Result<(), Error> {
    let mut expressions: HashMap<(Path, String), String> = HashMap::new();
    for row in only.ask(server, INDEX_EXPRESSIONS).await? {
        let [_, owner, name, position, expression] = row_of(row)?;
        let key = (path_of([owner, name]), text(position));
        expressions.insert(key, text(expression).trim().to_owned());
    }
    let mut parts: HashMap<Path, Vec<IndexPart>> = HashMap::new();
    for row in only.ask(server, INDEX_COLUMNS).await? {
        let [_, owner, name, position, column] = row_of(row)?;
        let key = (path_of([owner, name]), text(position));
        let part = match expressions.remove(&key) {
            // A column in descending order counts as an expression too.
            Some(expression) => match just_a_name(&expression) {
                Some(column) => IndexPart::Column(column.to_owned()),
                None => IndexPart::Expression(expression),
            },
            None => IndexPart::Column(text(column)),
        };
        parts.entry(key.0).or_default().push(part);
    }
    for row in only.ask(server, INDEXES).await? {
        let [table_owner, table, owner, name, unique, kind, other_kind] = row_of(row)?;
        if let Some(relation) = found.get_mut(&path_of([table_owner, table])) {
            let path = path_of([owner, name]);
            relation.indexes.push(Index {
                parts: parts.remove(&path).unwrap_or_default(),
                name: path.1,
                unique: unique.as_deref() == Some("UNIQUE"),
                method: Some(index_method(&text(kind), other_kind)),
                ..Index::default()
            });
        }
    }
    Ok(())
}

async fn load_routines(server: &mut Server, schemas: &mut Schemas) -> Result<(), Error> {
    let schema = server.schema.clone();
    let names = Names { schema: &schema };
    let mut arguments: HashMap<(Path, String), Vec<Argument>> = HashMap::new();
    let mut results: HashMap<(Path, String), String> = HashMap::new();
    let routines = Only::All.ask(server, ROUTINES).await?;
    let with_routines = owners_in(&routines);
    for row in Only::In(&with_routines).ask(server, ARGUMENTS).await? {
        let [
            owner,
            object,
            number,
            name,
            position,
            mode,
            default,
            type_name,
            plain_name,
            type_owner,
            own_type,
            part,
        ] = row_of(row)?;
        let key = (path_of([owner, object]), text(number));
        let type_name = match own_type {
            // Such as the type of a collection, or of a record in a package.
            Some(own_type) => {
                let name = names.with_owner(type_owner, own_type);
                part.map_or(name.clone(), |part| format!("{name}.{part}"))
            }
            None => plain_name.or(type_name).unwrap_or_default(),
        };
        if position.as_deref() == Some("0") {
            results.insert(key, type_name);
            continue;
        }
        arguments.entry(key).or_default().push(Argument {
            name,
            type_name,
            mode: match text(mode).as_str() {
                "OUT" => ArgumentMode::Out,
                "IN/OUT" => ArgumentMode::InOut,
                _ => ArgumentMode::In,
            },
            has_default: is_yes(default),
            ..Argument::default()
        });
    }
    for row in routines {
        let [owner, object, member, kind, number, aggregate] = row_of(row)?;
        let key = (path_of([owner, object]), text(number));
        let object = key.0.1.clone();
        let schema = schemas.entry(key.0.0.clone()).or_default();
        let package = (text(kind) == "PACKAGE").then(|| object.clone());
        if package.is_some() && member.is_none() {
            schema.types.push(Type {
                name: object,
                kind: TypeKind::Other,
                comment: Some("a package".to_owned()),
                ..Type::default()
            });
            continue;
        }
        let returns = results.remove(&key);
        let signature = package.as_deref();
        schema.routines.push(Routine {
            signature: signature.map_or_else(String::new, |name| member_signature(name, &key.1)),
            comment: package.as_deref().map(in_package),
            name: member.unwrap_or(object),
            package,
            kind: if is_yes(aggregate) {
                RoutineKind::Aggregate
            } else if returns.is_some() {
                RoutineKind::Function
            } else {
                RoutineKind::Procedure
            },
            arguments: arguments.remove(&key).unwrap_or_default(),
            returns,
            ..Routine::default()
        });
    }
    Ok(())
}

async fn load_types(server: &mut Server, schemas: &mut Schemas) -> Result<(), Error> {
    let schema = server.schema.clone();
    let names = Names { schema: &schema };
    let mut fields: HashMap<Path, Vec<RelationColumn>> = HashMap::new();
    let types = Only::All.ask(server, TYPES).await?;
    let with_types = owners_in(&types);
    for row in Only::In(&with_types).ask(server, TYPE_FIELDS).await? {
        let [
            owner,
            of,
            name,
            type_name,
            type_owner,
            length,
            precision,
            scale,
            unit,
        ] = row_of(row)?;
        let fields = fields.entry(path_of([owner, of])).or_default();
        fields.push(RelationColumn {
            name: text(name),
            type_name: names.spelled(Spelled {
                name: text(type_name),
                owner: type_owner,
                length,
                precision,
                scale,
                unit,
            }),
            nullable: true,
            ..RelationColumn::default()
        });
    }
    for row in types {
        let [
            owner,
            name,
            code,
            collection,
            most,
            element,
            element_owner,
            length,
            precision,
            scale,
            unit,
        ] = row_of(row)?;
        let path = path_of([owner, name]);
        let base = element.map(|element| {
            let element = names.spelled(Spelled {
                name: element,
                owner: element_owner,
                length,
                precision,
                scale,
                unit,
            });
            match (collection.as_deref(), most) {
                (Some("VARYING ARRAY"), Some(most)) => format!("VARRAY({most}) OF {element}"),
                _ => format!("TABLE OF {element}"),
            }
        });
        let schema = schemas.entry(path.0.clone()).or_default();
        schema.types.push(Type {
            kind: match code.as_deref() {
                Some("OBJECT") => TypeKind::Composite,
                _ => TypeKind::Other,
            },
            fields: fields.remove(&path).unwrap_or_default(),
            name: path.1,
            base,
            ..Type::default()
        });
    }
    if server.version[0] < 23 {
        return Ok(());
    }
    for row in Only::All.ask(server, DOMAINS).await? {
        let [owner, name, type_name, bytes, precision, scale, characters] = row_of(row)?;
        let types = &mut schemas.entry(text(owner)).or_default().types;
        let name = text(name);
        let base = names.spelled(Spelled {
            name: text(type_name),
            owner: None,
            length: longer_than_zero(characters).or(bytes),
            precision,
            scale,
            unit: None,
        });
        match types.last_mut() {
            // One for several columns.
            Some(last) if last.name == name && last.kind == TypeKind::Domain => {
                last.base = last.base.take().map(|before| format!("{before}, {base}"));
            }
            _ => types.push(Type {
                name,
                kind: TypeKind::Domain,
                base: Some(base),
                ..Type::default()
            }),
        }
    }
    Ok(())
}

/// Copies what each synonym stands for. Those of objects that aren't in the catalog are left
/// out, because nothing is known of them.
fn add_synonyms(rows: Rows, schemas: &mut Schemas) -> Result<(), Error> {
    let mut synonyms: Vec<(Path, Path)> = Vec::new();
    for row in rows {
        let [owner, name, target_owner, target] = row_of(row)?;
        synonyms.push((path_of([owner, name]), path_of([target_owner, target])));
    }
    let next: HashMap<Path, Path> = synonyms.iter().cloned().collect();
    // Finds each of thousands without going through all objects every time.
    let mut found: HashMap<Path, Schema> = synonyms
        .iter()
        .map(|(_, target)| (target.clone(), Schema::default()))
        .collect();
    for (owner, schema) in schemas.iter() {
        let path = |name: &str| (owner.clone(), name.to_owned());
        for relation in &schema.relations {
            if let Some(found) = found.get_mut(&path(&relation.name)) {
                found.relations.push(relation.clone());
            }
        }
        for one in &schema.types {
            if let Some(found) = found.get_mut(&path(&one.name)) {
                found.types.push(one.clone());
            }
        }
        for sequence in &schema.sequences {
            if let Some(found) = found.get_mut(&path(&sequence.name)) {
                found.sequences.push(sequence.clone());
            }
        }
        for routine in &schema.routines {
            let name = routine.package.as_deref().unwrap_or(&routine.name);
            if let Some(found) = found.get_mut(&path(name)) {
                found.routines.push(routine.clone());
            }
        }
    }
    for ((owner, name), mut target) in synonyms {
        for _ in 0..MOST_STEPS {
            match next.get(&target) {
                Some(further) => target.clone_from(further),
                None => break,
            }
        }
        let Some(objects) = found
            .get(&target)
            .filter(|found| **found != Schema::default())
        else {
            continue;
        };
        let comment = Some(format!("a synonym for {}.{}", target.0, target.1));
        let schema = schemas.entry(owner).or_default();
        for relation in &objects.relations {
            schema.relations.push(Relation {
                name: name.clone(),
                comment: comment.clone(),
                // These belong to the table itself.
                indexes: Vec::new(),
                triggers: Vec::new(),
                ..relation.clone()
            });
        }
        for one in &objects.types {
            schema.types.push(Type {
                name: name.clone(),
                comment: comment.clone(),
                ..one.clone()
            });
        }
        for _ in &objects.sequences {
            schema.sequences.push(Sequence {
                name: name.clone(),
                comment: comment.clone(),
                ..Sequence::default()
            });
        }
        for routine in &objects.routines {
            let mut routine = routine.clone();
            if routine.package.is_some() {
                let number = routine.signature.rsplit('#').next().unwrap_or_default();
                routine.signature = member_signature(&name, number);
                routine.comment = Some(in_package(&name));
                routine.package = Some(name.clone());
            } else {
                routine.name.clone_from(&name);
                routine.comment.clone_from(&comment);
            }
            schema.routines.push(routine);
        }
    }
    Ok(())
}

/// Not everybody who shows a catalog knows of packages.
fn in_package(package: &str) -> String {
    format!("in the package {package}")
}

/// Tells the members of a package apart, and leads back to it.
fn member_signature(package: &str, number: &str) -> String {
    format!("{package}#{number}")
}

/// The package in the signature of one of its members.
pub fn package_of(signature: &str) -> Option<&str> {
    signature.rsplit_once('#').map(|(package, _)| package)
}

/// From `BEFORE EACH ROW` and `INSERT OR UPDATE`.
fn trigger_action(time: &str, event: &str, condition: Option<&str>) -> String {
    let each_row = time.strip_suffix(" EACH ROW");
    let time = each_row
        .or_else(|| time.strip_suffix(" STATEMENT"))
        // `INSTEAD OF` is always for each row, and `COMPOUND` for anything.
        .unwrap_or(time);
    let mut action = format!("{time} {}", event.trim());
    if each_row.is_some() {
        action.push_str(" FOR EACH ROW");
    }
    if let Some(condition) = condition {
        action.push_str(&format!(" WHEN ({})", condition.trim()));
    }
    action
}

fn index_method(kind: &str, other: Option<String>) -> String {
    let kind = kind.strip_prefix("FUNCTION-BASED ").unwrap_or(kind);
    match (kind, other) {
        ("NORMAL", _) => "btree".to_owned(),
        ("NORMAL/REV", _) => "btree reverse".to_owned(),
        // The table itself is this index.
        ("IOT - TOP", _) => "index-organized table".to_owned(),
        (_, Some(other)) => other.to_lowercase(),
        _ => kind.to_lowercase(),
    }
}

/// Whether a check is what the server makes of `not null`, which the column tells already.
fn only_forbids_null(expression: &str) -> bool {
    let name = expression.strip_suffix(" IS NOT NULL");
    name.and_then(just_a_name).is_some()
}

/// The values of a row, which has to have as many as the caller names.
pub fn row_of<const N: usize>(row: Vec<Option<String>>) -> Result<[Option<String>; N], Error> {
    <[Option<String>; N]>::try_from(row).map_err(|row| {
        Error::new(
            ErrorKind::Internal,
            format!("the catalog query returned {} values, not {N}", row.len()),
        )
    })
}

fn path_of([owner, name]: [Option<String>; 2]) -> Path {
    (text(owner), text(name))
}

pub fn text(value: Option<String>) -> String {
    value.unwrap_or_default()
}

fn is_yes(value: Option<String>) -> bool {
    matches!(value.as_deref(), Some("YES" | "Y"))
}

fn longer_than_zero(length: Option<String>) -> Option<String> {
    length.filter(|length| length != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_say_when_they_run() {
        assert_eq!(
            trigger_action("BEFORE EACH ROW", "INSERT OR UPDATE", Some("new.id > 1 ")),
            "BEFORE INSERT OR UPDATE FOR EACH ROW WHEN (new.id > 1)"
        );
        assert_eq!(
            trigger_action("AFTER STATEMENT", "DELETE", None),
            "AFTER DELETE"
        );
        assert_eq!(
            trigger_action("INSTEAD OF", "INSERT", None),
            "INSTEAD OF INSERT"
        );
    }

    #[test]
    fn checks_that_only_forbid_null_are_told_apart() {
        assert!(only_forbids_null("\"A b\" IS NOT NULL"));
        assert!(!only_forbids_null("\"A\" > 1 or \"B\" IS NOT NULL"));
        assert!(!only_forbids_null("a IS NOT NULL"));
    }

    #[test]
    fn a_member_leads_back_to_its_package() {
        assert_eq!(package_of(&member_signature("A#B", "3")), Some("A#B"));
        assert_eq!(package_of(""), None);
    }
}
