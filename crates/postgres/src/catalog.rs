//! Loads the catalog with a fixed number of queries.
//!
//! Types are spelled as `psql` would show them in this session, so a type outside of the search
//! path comes with its schema. In expressions, such as defaults and checks, everything has its
//! schema that isn't part of the server.
#![allow(
    clippy::needless_update,
    reason = "another task can add a field to a type of the catalog"
)]

use std::collections::{HashMap, HashSet};

use querent_core::{
    Error, ErrorKind,
    catalog::{
        Argument, ArgumentMode, Catalog, Check, ForeignKey, Identity, Index, IndexPart, Key,
        Relation, RelationColumn, RelationKind, Routine, RoutineKind, Rule, Schema, Sequence,
        Trigger, Type, TypeKind,
    },
};

use crate::{
    names,
    wire::{TextRow, Wire, notice},
};

/// Leaves out what only the server itself uses, and the temporary tables of other sessions.
const SCHEMAS: &str = "\
select n.oid, n.nspname, pg_catalog.obj_description(n.oid, 'pg_namespace')
from pg_catalog.pg_namespace n
where n.nspname !~ '^pg_(toast|temp_)'
order by n.nspname";

const RELATIONS: &str = "\
select c.oid, c.relnamespace, c.relname, c.relkind, d.description, pn.nspname, pc.relname,
    case
        when c.relkind = 'v' or c.reltuples < 0 then null
        -- Before version 14, zero can also mean that nobody has counted.
        when c.reltuples = 0 and c.relpages = 0
            and pg_catalog.current_setting('server_version_num')::int < 140000 then null
        else c.reltuples::bigint
    end,
    -- Rows of tables that inherit from it are rows of this one too.
    c.relkind = 'r' and c.relhassubclass
from pg_catalog.pg_class c
left join pg_catalog.pg_description d
    on d.objoid = c.oid and d.classoid = 'pg_catalog.pg_class'::regclass and d.objsubid = 0
left join pg_catalog.pg_inherits i on i.inhrelid = c.oid and c.relispartition
left join pg_catalog.pg_class pc on pc.oid = i.inhparent
left join pg_catalog.pg_namespace pn on pn.oid = pc.relnamespace
where c.relkind in ('r', 'p', 'f', 'v', 'm')
order by c.relname";

/// Also the fields of composite types.
const COLUMNS: &str = "\
select a.attrelid, a.attname, a.atttypid, a.atttypmod,
    a.attnotnull or (t.typtype = 'd' and t.typnotnull),
    pg_catalog.pg_get_expr(ad.adbin, ad.adrelid), a.attgenerated, a.attidentity, d.description
from pg_catalog.pg_attribute a
join pg_catalog.pg_class c on c.oid = a.attrelid
join pg_catalog.pg_type t on t.oid = a.atttypid
left join pg_catalog.pg_attrdef ad on ad.adrelid = a.attrelid and ad.adnum = a.attnum
left join pg_catalog.pg_description d
    on d.objoid = c.oid and d.classoid = 'pg_catalog.pg_class'::regclass and d.objsubid = a.attnum
where c.relkind in ('r', 'p', 'f', 'v', 'm', 'c') and a.attnum > 0 and not a.attisdropped
order by a.attrelid, a.attnum";

const CONSTRAINTS: &str = "\
select k.conrelid, k.conname, k.contype,
    (select pg_catalog.json_agg(a.attname order by p.i)
        from pg_catalog.unnest(k.conkey) with ordinality p (n, i)
        join pg_catalog.pg_attribute a on a.attrelid = k.conrelid and a.attnum = p.n),
    tn.nspname, tc.relname,
    (select pg_catalog.json_agg(a.attname order by p.i)
        from pg_catalog.unnest(k.confkey) with ordinality p (n, i)
        join pg_catalog.pg_attribute a on a.attrelid = k.confrelid and a.attnum = p.n),
    k.confupdtype, k.confdeltype,
    case when k.contype = 'c' then pg_catalog.pg_get_expr(k.conbin, k.conrelid, true) end
from pg_catalog.pg_constraint k
left join pg_catalog.pg_class tc on tc.oid = k.confrelid
left join pg_catalog.pg_namespace tn on tn.oid = tc.relnamespace
where k.conrelid <> 0 and k.contype in ('p', 'u', 'f', 'c')
    -- A foreign key to a partitioned table has a copy for each of its partitions.
    and not exists (select 1 from pg_catalog.pg_constraint o
        where o.oid = k.conparentid and o.conrelid = k.conrelid)
order by k.conrelid, k.conname";

const INDEXES: &str = "\
select i.indrelid, c.relname, i.indisunique, m.amname,
    pg_catalog.pg_get_expr(i.indpred, i.indrelid, true),
    (select pg_catalog.json_agg(pg_catalog.json_build_array(
            a.attname,
            case when i.indkey[p.n] = 0
                then pg_catalog.pg_get_indexdef(i.indexrelid, p.n + 1, true) end)
        order by p.n)
        from pg_catalog.generate_series(0, i.indnkeyatts - 1) p (n)
        left join pg_catalog.pg_attribute a
            on a.attrelid = i.indrelid and a.attnum = i.indkey[p.n] and a.attnum <> 0)
from pg_catalog.pg_index i
join pg_catalog.pg_class c on c.oid = i.indexrelid
join pg_catalog.pg_am m on m.oid = c.relam
order by i.indrelid, c.relname";

/// Without the name and the table, which the catalog holds elsewhere.
const TRIGGERS: &str = "\
select t.tgrelid, t.tgname,
    pg_catalog.pg_get_triggerdef(t.oid),
    pg_catalog.quote_ident(t.tgname),
    pg_catalog.quote_ident(n.nspname) || '.' || pg_catalog.quote_ident(c.relname)
from pg_catalog.pg_trigger t
join pg_catalog.pg_class c on c.oid = t.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where not t.tgisinternal
order by t.tgrelid, t.tgname";

/// Those behind views are their definitions.
const RULES: &str = "\
select r.ev_class, r.rulename, pg_catalog.pg_get_ruledef(r.oid)
from pg_catalog.pg_rewrite r
where r.rulename <> '_RETURN' and r.ev_enabled <> 'D'
order by r.ev_class, r.rulename";

/// Functions of people that run when rows of a table change: in defaults, generated columns,
/// checks, also those of domains, policies and indexes, with or without an operator in front.
/// Objects of people have numbers from 16384. Only an administrator can install one in C.
const FUNCTIONS: &str = "\
select distinct x.id, p.proname
from (
    select a.adrelid as id, 'pg_catalog.pg_attrdef'::regclass as class, a.oid as object
        from pg_catalog.pg_attrdef a
    union all select c.conrelid, 'pg_catalog.pg_constraint'::regclass, c.oid
        from pg_catalog.pg_constraint c where c.conrelid <> 0
    union all select a.attrelid, 'pg_catalog.pg_constraint'::regclass, c.oid
        from pg_catalog.pg_constraint c
        join pg_catalog.pg_attribute a on a.atttypid = c.contypid where c.contypid <> 0
    union all select y.polrelid, 'pg_catalog.pg_policy'::regclass, y.oid
        from pg_catalog.pg_policy y
    union all select i.indrelid, 'pg_catalog.pg_class'::regclass, i.indexrelid
        from pg_catalog.pg_index i
) x
join pg_catalog.pg_depend d on d.classid = x.class and d.objid = x.object
left join pg_catalog.pg_operator o
    on d.refclassid = 'pg_catalog.pg_operator'::regclass and o.oid = d.refobjid
join pg_catalog.pg_proc p on p.oid = case
    when d.refclassid = 'pg_catalog.pg_proc'::regclass then d.refobjid else o.oprcode end
join pg_catalog.pg_language l on l.oid = p.prolang
where p.oid >= 16384 and l.lanname not in ('internal', 'c')
order by p.proname";

/// See `Catalog::hidden_calls`.
const HIDDEN_CALLS: &str = "\
select o.oprname::text
from pg_catalog.pg_operator o
join pg_catalog.pg_proc p on p.oid = o.oprcode
join pg_catalog.pg_language l on l.oid = p.prolang
where p.oid >= 16384 and l.lanname not in ('internal', 'c')
union select 'cast'
from pg_catalog.pg_cast c
join pg_catalog.pg_proc p on p.oid = c.castfunc
join pg_catalog.pg_language l on l.oid = p.prolang
where p.oid >= 16384 and l.lanname not in ('internal', 'c')
order by 1";

/// Tells routines of the same name apart: the types of the arguments that a call passes. It
/// doesn't depend on the search path. For `pg_proc p`.
pub const SIGNATURE: &str = "\
(select pg_catalog.string_agg(
        case when tn.nspname = 'pg_catalog' then pg_catalog.format_type(t.oid, null)
            else pg_catalog.quote_ident(tn.nspname) || '.' || pg_catalog.quote_ident(t.typname)
        end, ', ' order by a.i)
    from pg_catalog.unnest(p.proargtypes::oid[]) with ordinality a (t, i)
    join pg_catalog.pg_type t on t.oid = a.t
    join pg_catalog.pg_namespace tn on tn.oid = t.typnamespace)";

const TYPES: &str = "\
select t.oid, t.typnamespace, t.typname, t.typtype, t.typrelid, d.description,
    (select pg_catalog.json_agg(e.enumlabel order by e.enumsortorder)
        from pg_catalog.pg_enum e where e.enumtypid = t.oid),
    case t.typtype
        when 'd' then t.typbasetype
        when 'r' then (select r.rngsubtype from pg_catalog.pg_range r where r.rngtypid = t.oid)
    end,
    case t.typtype when 'd' then t.typtypmod end
from pg_catalog.pg_type t
left join pg_catalog.pg_class c on c.oid = t.typrelid
left join pg_catalog.pg_description d
    on d.objoid = t.oid and d.classoid = 'pg_catalog.pg_type'::regclass and d.objsubid = 0
where t.typtype in ('b', 'c', 'd', 'e', 'r')
    -- Every table has a type too.
    and (t.typrelid = 0 or c.relkind = 'c')
    -- And every type has one for arrays.
    and not exists (select 1 from pg_catalog.pg_type e where e.typarray = t.oid)
order by t.typname";

const SEQUENCES: &str = "\
select c.relnamespace, c.relname, s.seqtypid,
    pg_catalog.obj_description(c.oid, 'pg_class'), oc.relname, oa.attname
from pg_catalog.pg_sequence s
join pg_catalog.pg_class c on c.oid = s.seqrelid
left join pg_catalog.pg_depend o
    on o.classid = 'pg_catalog.pg_class'::regclass and o.objid = c.oid and o.objsubid = 0
    and o.refclassid = 'pg_catalog.pg_class'::regclass and o.refobjsubid <> 0
    and o.deptype in ('a', 'i')
left join pg_catalog.pg_class oc on oc.oid = o.refobjid
left join pg_catalog.pg_attribute oa on oa.attrelid = o.refobjid and oa.attnum = o.refobjsubid
order by c.relname";

fn routines() -> String {
    format!(
        "\
select p.pronamespace, p.proname, p.prokind,
    pg_catalog.array_to_json(p.proargnames),
    pg_catalog.array_to_json(p.proargmodes),
    (select pg_catalog.json_agg(a.t::text order by a.i)
        from pg_catalog.unnest(coalesce(p.proallargtypes, p.proargtypes::oid[]))
            with ordinality a (t, i)),
    p.pronargdefaults,
    p.oid,
    {SIGNATURE},
    d.description
from pg_catalog.pg_proc p
left join pg_catalog.pg_description d
    on d.objoid = p.oid and d.classoid = 'pg_catalog.pg_proc'::regclass and d.objsubid = 0
order by p.proname, p.oid"
    )
}

/// What a query returned. A user who may not read one table of the server gets the rest.
async fn part(
    wire: &mut Wire,
    missing: &mut Vec<&str>,
    what: &'static str,
    sql: &str,
) -> Result<Vec<TextRow>, Error> {
    let rows = wire.query_if_allowed(sql, &[]).await?;
    if rows.is_none() {
        missing.push(what);
    }
    Ok(rows.unwrap_or_default())
}

/// The caller ends the transaction, or goes back to a savepoint, which restores the search path.
pub async fn load(wire: &mut Wire) -> Result<Catalog, Error> {
    let mut catalog = Catalog::default();
    let session = wire.query_on_any_path(names::SESSION, &[]).await?;
    let mut user_path = String::new();
    for row in session {
        let [version, path, schemas] = row_of(row)?;
        // Behind the first word, the packager may have added something.
        let version = text(version);
        let version = version.split(' ').next().unwrap_or_default();
        catalog.server = format!("PostgreSQL {version}");
        user_path = text(path);
        catalog.default_schemas = json(schemas)?;
        let schemas = &mut catalog.default_schemas;
        schemas.retain(|schema| !schema.starts_with("pg_temp_"));
    }

    wire.use_safe_path().await?;
    let mut missing = Vec::new();
    let lost = &mut missing;
    let schema_rows = part(wire, lost, "schemas", SCHEMAS).await?;
    let relation_rows = part(wire, lost, "tables", RELATIONS).await?;
    let column_rows = part(wire, lost, "columns", COLUMNS).await?;
    let constraint_rows = part(wire, lost, "constraints", CONSTRAINTS).await?;
    let index_rows = part(wire, lost, "indexes", INDEXES).await?;
    let trigger_rows = part(wire, lost, "triggers", TRIGGERS).await?;
    let rule_rows = part(wire, lost, "rules", RULES).await?;
    let function_rows = part(wire, lost, "functions behind tables", FUNCTIONS).await?;
    for row in part(wire, lost, "functions behind tables", HIDDEN_CALLS).await? {
        let [call] = row_of(row)?;
        catalog.hidden_calls.push(text(call));
    }
    let routine_rows = part(wire, lost, "routines", &routines()).await?;
    let type_rows = part(wire, lost, "types", TYPES).await?;
    let sequence_rows = part(wire, lost, "sequences", SEQUENCES).await?;
    if !missing.is_empty() {
        let mut notice = notice(
            "WARNING",
            format!(
                "this database user may not read everything about the database, so the catalog \
                 has no {}",
                missing.join(", ")
            ),
        );
        notice.code = Some("42501".to_owned());
        wire.notices.push(notice);
        catalog.missing = missing.into_iter().map(str::to_owned).collect();
    }

    // How types are written depends on the search path of the user.
    let mut types = HashSet::new();
    let mut used = |id: &Option<String>, modifier: &Option<String>| {
        if let Some(id) = id {
            types.insert((id.clone(), modifier.clone().unwrap_or_default()));
        }
    };
    for row in &column_rows {
        used(&row[2], &row[3]);
    }
    for row in &type_rows {
        used(&row[7], &row[8]);
    }
    for row in &sequence_rows {
        used(&row[2], &None);
    }
    for row in &routine_rows {
        for id in json::<Vec<String>>(row[5].clone())? {
            used(&Some(id), &None);
        }
    }
    let types: Vec<_> = types.into_iter().collect();
    wire.query_on_any_path(names::SET_PATH, &[&user_path])
        .await?;
    wire.leave_safe_path();
    let names = names::type_names(wire, &types).await?;
    let spelled = |id: Option<String>, modifier: Option<String>| {
        let id = id?;
        let unnamed = format!("type {id}");
        let name = names.get(&(id, text(modifier)));
        Some(name.cloned().unwrap_or(unnamed))
    };
    let mut results = HashMap::new();
    let result_rows = wire.query_if_allowed_on_any_path(names::RESULTS, &[]);
    for row in result_rows.await?.unwrap_or_default() {
        let [id, result] = row_of(row)?;
        results.insert(text(id), result);
    }

    let mut schemas = HashMap::new();
    for row in schema_rows {
        let [id, name, comment] = row_of(row)?;
        let name = text(name);
        schemas.insert(text(id), catalog.schemas.len());
        catalog.schemas.push(Schema {
            system: name.starts_with("pg_") || name == "information_schema",
            name,
            comment,
            ..Schema::default()
        });
    }

    // Where each relation goes in the end, and what is known about it.
    let mut order = Vec::new();
    let mut relations: HashMap<String, Relation> = HashMap::new();
    for row in relation_rows {
        let [
            id,
            schema,
            name,
            kind,
            comment,
            parent_schema,
            parent,
            rows,
            has_children,
        ] = row_of(row)?;
        let id = text(id);
        order.push((id.clone(), text(schema)));
        let relation = Relation {
            name: text(name),
            kind: match text(kind).as_str() {
                "p" => RelationKind::PartitionedTable,
                "f" => RelationKind::ForeignTable,
                "v" => RelationKind::View,
                "m" => RelationKind::MaterializedView,
                _ => RelationKind::Table,
            },
            comment,
            row_estimate: rows.and_then(|rows| rows.parse().ok()),
            partition_of: parent_schema.zip(parent),
            indirect: flag(has_children),
            ..Relation::default()
        };
        relations.insert(id, relation);
    }

    let mut fields: HashMap<String, Vec<RelationColumn>> = HashMap::new();
    for row in column_rows {
        let [
            relation,
            name,
            type_id,
            modifier,
            not_null,
            expression,
            generated,
            identity,
            comment,
        ] = row_of(row)?;
        let (default, generated) = match text(generated).as_str() {
            "" => (expression, None),
            _ => (None, expression),
        };
        let column = RelationColumn {
            name: text(name),
            type_name: text(spelled(type_id, modifier)),
            nullable: !flag(not_null),
            default,
            generated,
            identity: match text(identity).as_str() {
                "a" => Some(Identity::Always),
                "d" => Some(Identity::ByDefault),
                _ => None,
            },
            comment,
            ..RelationColumn::default()
        };
        let id = text(relation);
        match relations.get_mut(&id) {
            Some(relation) => relation.columns.push(column),
            None => fields.entry(id).or_default().push(column),
        }
    }

    for row in constraint_rows {
        let [
            relation,
            name,
            kind,
            columns,
            target_schema,
            target,
            target_columns,
            on_update,
            on_delete,
            check,
        ] = row_of(row)?;
        let Some(relation) = relations.get_mut(&text(relation)) else {
            continue;
        };
        let columns = json(columns)?;
        match text(kind).as_str() {
            "p" => {
                relation.primary_key = Some(Key {
                    name,
                    columns,
                    ..Key::default()
                })
            }
            "u" => relation.unique_keys.push(Key {
                name,
                columns,
                ..Key::default()
            }),
            "f" => relation.foreign_keys.push(ForeignKey {
                name,
                columns,
                target_schema: text(target_schema),
                target_relation: text(target),
                target_columns: json(target_columns)?,
                on_update: action(on_update),
                on_delete: action(on_delete),
                ..ForeignKey::default()
            }),
            _ => relation.checks.push(Check {
                name,
                expression: text(check),
                ..Check::default()
            }),
        }
    }

    for row in index_rows {
        let [relation, name, unique, method, condition, parts] = row_of(row)?;
        let Some(relation) = relations.get_mut(&text(relation)) else {
            continue;
        };
        let parts: Vec<(Option<String>, Option<String>)> = json(parts)?;
        let part = |part| match part {
            (Some(column), None) => IndexPart::Column(column),
            (_, expression) => IndexPart::Expression(text(expression)),
        };
        relation.indexes.push(Index {
            name: text(name),
            unique: flag(unique),
            parts: parts.into_iter().map(part).collect(),
            method,
            condition,
            ..Index::default()
        });
    }

    for row in trigger_rows {
        let [relation, name, definition, quoted, table] = row_of(row)?;
        if let Some(relation) = relations.get_mut(&text(relation)) {
            relation.triggers.push(Trigger {
                name: text(name),
                action: trigger_action(&text(definition), &text(quoted), &text(table)),
                ..Trigger::default()
            });
        }
    }

    for row in rule_rows {
        let [relation, name, definition] = row_of(row)?;
        if let Some(relation) = relations.get_mut(&text(relation)) {
            relation.rules.push(Rule {
                name: text(name),
                action: rule_action(&text(definition)),
                ..Rule::default()
            });
        }
    }
    for row in function_rows {
        let [relation, name] = row_of(row)?;
        if let Some(relation) = relations.get_mut(&text(relation)) {
            relation.functions.push(text(name));
        }
    }

    let place = |id: &str| schemas.get(id).copied();
    for (id, schema) in order {
        if let (Some(schema), Some(relation)) = (place(&schema), relations.remove(&id)) {
            catalog.schemas[schema].relations.push(relation);
        }
    }

    for row in routine_rows {
        let [
            schema,
            name,
            kind,
            names,
            modes,
            types,
            defaults,
            id,
            signature,
            comment,
        ] = row_of(row)?;
        let Some(schema) = place(&text(schema)) else {
            continue;
        };
        let defaults = text(defaults).parse().unwrap_or(0);
        let types: Vec<String> = json(types)?;
        let types = types
            .into_iter()
            .map(|id| text(spelled(Some(id), None)))
            .collect();
        catalog.schemas[schema].routines.push(Routine {
            name: text(name),
            kind: match text(kind).as_str() {
                "p" => RoutineKind::Procedure,
                "a" => RoutineKind::Aggregate,
                "w" => RoutineKind::Window,
                _ => RoutineKind::Function,
            },
            arguments: arguments(json(names)?, json(modes)?, types, defaults),
            returns: results.remove(&text(id)).flatten(),
            signature: text(signature),
            comment,
            ..Routine::default()
        });
    }

    for row in type_rows {
        let [
            _,
            schema,
            name,
            kind,
            relation,
            comment,
            values,
            base,
            modifier,
        ] = row_of(row)?;
        let Some(schema) = place(&text(schema)) else {
            continue;
        };
        catalog.schemas[schema].types.push(Type {
            name: text(name),
            kind: match text(kind).as_str() {
                "e" => TypeKind::Enum,
                "c" => TypeKind::Composite,
                "d" => TypeKind::Domain,
                "r" => TypeKind::Range,
                _ => TypeKind::Other,
            },
            values: json(values)?,
            fields: fields.remove(&text(relation)).unwrap_or_default(),
            base: spelled(base, modifier),
            comment,
            ..Type::default()
        });
    }

    for row in sequence_rows {
        let [schema, name, type_id, comment, relation, column] = row_of(row)?;
        if let Some(schema) = place(&text(schema)) {
            catalog.schemas[schema].sequences.push(Sequence {
                name: text(name),
                type_name: spelled(type_id, None),
                owned_by: relation.zip(column),
                comment,
                ..Sequence::default()
            });
        }
    }
    Ok(catalog)
}

fn arguments(
    names: Vec<Option<String>>,
    modes: Vec<String>,
    types: Vec<String>,
    defaults: usize,
) -> Vec<Argument> {
    let mut arguments: Vec<Argument> = types
        .into_iter()
        .enumerate()
        .map(|(index, type_name)| Argument {
            // Arguments without a name have an empty one when others have a name.
            name: names
                .get(index)
                .cloned()
                .flatten()
                .filter(|name| !name.is_empty()),
            type_name,
            // Without modes, all are of the usual kind.
            mode: match modes.get(index).map(String::as_str) {
                Some("o") => ArgumentMode::Out,
                Some("b") => ArgumentMode::InOut,
                Some("v") => ArgumentMode::Variadic,
                Some("t") => ArgumentMode::Table,
                _ => ArgumentMode::In,
            },
            has_default: false,
            ..Argument::default()
        })
        .collect();
    // The last arguments that a call passes are the ones with a default.
    arguments
        .iter_mut()
        .rev()
        .filter(|argument| !matches!(argument.mode, ArgumentMode::Out | ArgumentMode::Table))
        .take(defaults)
        .for_each(|argument| argument.has_default = true);
    arguments
}

fn trigger_action(definition: &str, name: &str, table: &str) -> String {
    let action = definition
        .strip_prefix("CREATE CONSTRAINT TRIGGER ")
        .or_else(|| definition.strip_prefix("CREATE TRIGGER "))
        .and_then(|rest| rest.strip_prefix(name))
        .unwrap_or(definition);
    action
        .replacen(&format!(" ON {table}"), "", 1)
        .trim()
        .to_owned()
}

/// The server writes the name on a line of its own.
fn rule_action(definition: &str) -> String {
    let action = definition
        .split_once('\n')
        .map_or(definition, |(_, rest)| rest);
    let words = action.trim_end_matches(';').split_whitespace();
    words.collect::<Vec<_>>().join(" ")
}

fn action(letter: Option<String>) -> Option<String> {
    let action = match letter?.as_str() {
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => return None,
    };
    Some(action.to_owned())
}

/// The values of a row, which has to have as many as the caller names.
pub fn row_of<const N: usize>(row: TextRow) -> Result<[Option<String>; N], Error> {
    <[Option<String>; N]>::try_from(row).map_err(|row| {
        Error::new(
            ErrorKind::Internal,
            format!("the catalog query returned {} values, not {N}", row.len()),
        )
    })
}

pub fn text(value: Option<String>) -> String {
    value.unwrap_or_default()
}

pub fn flag(value: Option<String>) -> bool {
    value.as_deref() == Some("t")
}

/// NULL stands for an empty list, as in the results of `json_agg`.
pub fn json<T: serde::de::DeserializeOwned + Default>(value: Option<String>) -> Result<T, Error> {
    let Some(value) = value else {
        return Ok(T::default());
    };
    serde_json::from_str(&value).map_err(|error| {
        Error::new(
            ErrorKind::Internal,
            format!("the database described its objects in an unexpected way: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_belong_to_the_last_arguments_that_a_call_passes() {
        let strings = |list: &[&str]| list.iter().map(|text| (*text).to_owned()).collect();
        let names = vec![Some("a".to_owned()), Some(String::new()), None, None];
        let list = arguments(
            names,
            strings(&["i", "i", "o", "b"]),
            strings(&["integer", "text", "text", "date"]),
            2,
        );
        let defaults: Vec<_> = list.iter().map(|argument| argument.has_default).collect();
        assert_eq!(defaults, [false, true, false, true]);
        assert_eq!(list[0].name.as_deref(), Some("a"));
        assert_eq!(list[1].name, None);
        assert_eq!(list[3].mode, ArgumentMode::InOut);
    }

    #[test]
    fn the_action_of_a_trigger_leaves_out_its_name_and_table() {
        let definition = "CREATE CONSTRAINT TRIGGER \"a b\" AFTER UPDATE OF x ON s.\"T\" FOR EACH \
                          ROW EXECUTE FUNCTION s.f(' ON s.\"T\"')";
        assert_eq!(
            trigger_action(definition, "\"a b\"", "s.\"T\""),
            "AFTER UPDATE OF x FOR EACH ROW EXECUTE FUNCTION s.f(' ON s.\"T\"')"
        );
    }
}
