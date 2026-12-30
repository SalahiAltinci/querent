//! SQL that would create an object again. The server prints views, functions, indexes,
//! constraints and triggers itself. Tables, types and sequences are put together here.
//!
//! All names come with their schema, so the result doesn't depend on a search path. Owners and
//! privileges are left out.

use querent_core::{
    Error, ErrorKind,
    catalog::{ObjectKind, ObjectPath},
};

use crate::{
    catalog::{SIGNATURE, flag, json, row_of, text},
    wire::{TextRow, Wire},
};

pub async fn load(wire: &mut Wire, object: &ObjectPath) -> Result<String, Error> {
    // Makes the server write every name with its schema. The caller restores the setting.
    wire.query("select pg_catalog.set_config('search_path', '', true)", &[])
        .await?;
    let mut script = match object.kind {
        ObjectKind::Relation => relation(wire, object).await?,
        ObjectKind::Routine => routine(wire, object).await?,
        ObjectKind::Type => a_type(wire, object).await?,
        ObjectKind::Sequence => sequence(wire, object).await?,
        ObjectKind::Index => index(wire, object).await?,
        ObjectKind::Trigger => trigger(wire, object).await?,
    };
    script.lines.retain(|statement| !statement.is_empty());
    Ok(script.lines.join("\n\n") + "\n")
}

/// Statements, each with its semicolon.
#[derive(Default)]
struct Script {
    lines: Vec<String>,
}

impl Script {
    fn add(&mut self, statement: impl Into<String>) {
        let statement = statement.into();
        let statement = statement.trim_end();
        let end = if statement.ends_with(';') { "" } else { ";" };
        self.lines.push(format!("{statement}{end}"));
    }

    /// What each row has in its first column.
    fn add_rows(&mut self, rows: Vec<TextRow>) {
        for statement in rows.into_iter().flat_map(|row| row.into_iter().next()) {
            self.add(text(statement));
        }
    }
}

fn not_found(object: &ObjectPath) -> Error {
    let kind = match object.kind {
        ObjectKind::Relation => "table or view",
        ObjectKind::Routine => "function or procedure",
        ObjectKind::Type => "type",
        ObjectKind::Sequence => "sequence",
        ObjectKind::Index => "index",
        ObjectKind::Trigger => "trigger",
    };
    let arguments = match &object.signature {
        Some(signature) if object.kind == ObjectKind::Routine => format!("({signature})"),
        _ => String::new(),
    };
    Error::new(
        ErrorKind::NotFound,
        format!(
            "there is no {kind} {}.{}{arguments}",
            object.schema, object.name
        ),
    )
}

/// The only row of a query, or nothing if the object doesn't exist.
async fn one<const N: usize>(
    wire: &mut Wire,
    sql: &str,
    values: &[&str],
) -> Result<Option<[Option<String>; N]>, Error> {
    let row = wire.query(sql, values).await?.into_iter().next();
    row.map(row_of).transpose()
}

const RELATION: &str = "\
select c.oid, c.oid::regclass, c.relkind,
    case c.relpersistence when 'u' then 'UNLOGGED ' when 't' then 'TEMPORARY ' else '' end,
    (select pg_catalog.string_agg(
            pg_catalog.quote_ident(o.option_name) || '='
                || pg_catalog.quote_literal(o.option_value), ', ')
        from pg_catalog.pg_options_to_table(c.reloptions) o),
    pg_catalog.pg_get_partkeydef(c.oid),
    case when c.relispartition then pg_catalog.pg_get_expr(c.relpartbound, c.oid) end,
    (select pg_catalog.json_agg(i.inhparent::regclass::text order by i.inhseqno)
        from pg_catalog.pg_inherits i where i.inhrelid = c.oid),
    c.relispopulated,
    pg_catalog.pg_get_viewdef(c.oid)
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1 and c.relname = $2 and c.relkind in ('r', 'p', 'f', 'v', 'm')";

async fn relation(wire: &mut Wire, object: &ObjectPath) -> Result<Script, Error> {
    let names = [object.schema.as_str(), object.name.as_str()];
    let found = one(wire, RELATION, &names).await?;
    let [
        id,
        name,
        kind,
        persistence,
        options,
        partition_key,
        bound,
        parents,
        populated,
        query,
    ] = found.ok_or_else(|| not_found(object))?;
    let (id, name, kind) = (text(id), text(name), text(kind));
    let with = options.map_or(String::new(), |options| format!(" WITH ({options})"));
    let mut script = Script::default();
    match kind.as_str() {
        "v" => {
            let query = text(query);
            script.add(format!("CREATE VIEW {name}{with} AS\n{query}"));
            script.add_rows(wire.query(VIEW_DEFAULTS, &[&id]).await?);
        }
        "m" => {
            let query = text(query);
            let query = query.trim_end().trim_end_matches(';');
            let data = if flag(populated) {
                ""
            } else {
                "\nWITH NO DATA"
            };
            script.add(format!(
                "CREATE MATERIALIZED VIEW {name}{with} AS\n{query}{data}"
            ));
        }
        _ => {
            let table = Table {
                id: &id,
                name: &name,
                kind: &kind,
                persistence: text(persistence),
                with,
                partition_key,
                bound,
                parents: json(parents)?,
            };
            table.write(wire, &mut script).await?;
        }
    }
    for sql in [
        INDEXES, STATISTICS, RULES, TRIGGERS, POLICIES, SETTINGS, COMMENTS,
    ] {
        script.add_rows(wire.query(sql, &[&id]).await?);
    }
    Ok(script)
}

const VIEW_DEFAULTS: &str = "\
select pg_catalog.format('ALTER VIEW %s ALTER COLUMN %I SET DEFAULT %s', d.adrelid::regclass,
    a.attname, pg_catalog.pg_get_expr(d.adbin, d.adrelid))
from pg_catalog.pg_attrdef d
join pg_catalog.pg_attribute a on a.attrelid = d.adrelid and a.attnum = d.adnum
where d.adrelid = $1::oid
order by a.attnum";

/// Without those that a constraint or the partitioned table brings along.
const INDEXES: &str = "\
select pg_catalog.pg_get_indexdef(i.indexrelid)
from pg_catalog.pg_index i
join pg_catalog.pg_class c on c.oid = i.indexrelid
where i.indrelid = $1::oid and not c.relispartition
    and not exists (select 1 from pg_catalog.pg_constraint k
        where k.conindid = i.indexrelid and k.conrelid = i.indrelid
            and k.contype in ('p', 'u', 'x'))
order by c.relname";

const STATISTICS: &str = "\
select pg_catalog.pg_get_statisticsobjdef(s.oid)
from pg_catalog.pg_statistic_ext s
where s.stxrelid = $1::oid
order by s.stxname";

const RULES: &str = "\
select pg_catalog.pg_get_ruledef(r.oid)
from pg_catalog.pg_rewrite r
where r.ev_class = $1::oid and r.rulename <> '_RETURN'
order by r.rulename";

/// Each with the statement that turns it off, if it is.
const TRIGGERS: &str = "\
select s.sql
from pg_catalog.pg_trigger t
cross join lateral (values
    (1, pg_catalog.pg_get_triggerdef(t.oid)),
    (2, case when t.tgenabled <> 'O' then pg_catalog.format('ALTER TABLE %s %s TRIGGER %I',
        t.tgrelid::regclass,
        case t.tgenabled when 'D' then 'DISABLE' when 'R' then 'ENABLE REPLICA'
            else 'ENABLE ALWAYS' end,
        t.tgname) end)) s (i, sql)
where t.tgrelid = $1::oid and not t.tgisinternal and t.tgparentid = 0 and s.sql is not null
order by t.tgname, s.i";

const POLICIES: &str = "\
select pg_catalog.format('CREATE POLICY %I ON %s AS %s FOR %s TO %s', p.polname,
        p.polrelid::regclass,
        case when p.polpermissive then 'PERMISSIVE' else 'RESTRICTIVE' end,
        case p.polcmd when 'r' then 'SELECT' when 'a' then 'INSERT' when 'w' then 'UPDATE'
            when 'd' then 'DELETE' else 'ALL' end,
        (select pg_catalog.string_agg(
                case when r.id = 0 then 'PUBLIC'
                    else pg_catalog.quote_ident(pg_catalog.pg_get_userbyid(r.id)) end, ', ')
            from pg_catalog.unnest(p.polroles) r (id)))
    || coalesce(' USING (' || pg_catalog.pg_get_expr(p.polqual, p.polrelid) || ')', '')
    || coalesce(' WITH CHECK (' || pg_catalog.pg_get_expr(p.polwithcheck, p.polrelid) || ')', '')
from pg_catalog.pg_policy p
where p.polrelid = $1::oid
order by p.polname";

const SETTINGS: &str = "\
select pg_catalog.format('ALTER TABLE %s %s', c.oid::regclass, s.setting)
from pg_catalog.pg_class c
cross join lateral (values
    (1, case when c.relrowsecurity then 'ENABLE ROW LEVEL SECURITY' end),
    (2, case when c.relforcerowsecurity then 'FORCE ROW LEVEL SECURITY' end),
    (3, case c.relreplident
        when 'f' then 'REPLICA IDENTITY FULL'
        when 'n' then 'REPLICA IDENTITY NOTHING'
        when 'i' then (select 'REPLICA IDENTITY USING INDEX ' || pg_catalog.quote_ident(ic.relname)
            from pg_catalog.pg_index i join pg_catalog.pg_class ic on ic.oid = i.indexrelid
            where i.indrelid = c.oid and i.indisreplident) end)) s (i, setting)
where c.oid = $1::oid and c.relkind in ('r', 'p') and s.setting is not null
    -- Those of the server itself say `nothing`, which is not a decision.
    and c.relnamespace <> 'pg_catalog'::regnamespace
order by s.i";

/// Comments on a relation, its columns, constraints, indexes and triggers.
const COMMENTS: &str = "\
select pg_catalog.format('COMMENT ON %s IS %L', s.object, s.comment)
from (
    select 1, a.attnum::int, '',
        case when d.objsubid = 0
            then case c.relkind when 'v' then 'VIEW ' when 'm' then 'MATERIALIZED VIEW '
                when 'f' then 'FOREIGN TABLE ' else 'TABLE ' end || c.oid::regclass
            else pg_catalog.format('COLUMN %s.%I', c.oid::regclass, a.attname) end,
        d.description
    from pg_catalog.pg_description d
    join pg_catalog.pg_class c on c.oid = d.objoid
    left join pg_catalog.pg_attribute a on a.attrelid = c.oid and a.attnum = d.objsubid
        and d.objsubid <> 0
    where d.classoid = 'pg_catalog.pg_class'::regclass and c.oid = $1::oid
    union all
    select 2, 0, k.conname,
        pg_catalog.format('CONSTRAINT %I ON %s', k.conname, k.conrelid::regclass), d.description
    from pg_catalog.pg_description d
    join pg_catalog.pg_constraint k on k.oid = d.objoid
    where d.classoid = 'pg_catalog.pg_constraint'::regclass and k.conrelid = $1::oid
    union all
    select 3, 0, i.indexrelid::regclass::text, 'INDEX ' || i.indexrelid::regclass, d.description
    from pg_catalog.pg_description d
    join pg_catalog.pg_index i on i.indexrelid = d.objoid
    where d.classoid = 'pg_catalog.pg_class'::regclass and i.indrelid = $1::oid
    union all
    select 4, 0, t.tgname, pg_catalog.format('TRIGGER %I ON %s', t.tgname, t.tgrelid::regclass),
        d.description
    from pg_catalog.pg_description d
    join pg_catalog.pg_trigger t on t.oid = d.objoid
    where d.classoid = 'pg_catalog.pg_trigger'::regclass and t.tgrelid = $1::oid
) s (kind, number, name, object, comment)
order by s.kind, s.number nulls first, s.name";

struct Table<'a> {
    id: &'a str,
    /// Quoted and with its schema.
    name: &'a str,
    kind: &'a str,
    persistence: String,
    with: String,
    partition_key: Option<String>,
    /// Which rows go into this partition.
    bound: Option<String>,
    /// Quoted and with their schemas.
    parents: Vec<String>,
}

const COLUMNS: &str = "\
select pg_catalog.quote_ident(a.attname),
    pg_catalog.format_type(a.atttypid, a.atttypmod),
    a.attislocal,
    case when a.attcollation <> t.typcollation then a.attcollation::regcollation::text end,
    a.attnotnull,
    pg_catalog.pg_get_expr(d.adbin, d.adrelid),
    a.attgenerated,
    a.attidentity,
    case when a.attstorage <> t.typstorage then case a.attstorage when 'p' then 'PLAIN'
        when 'e' then 'EXTERNAL' when 'm' then 'MAIN' else 'EXTENDED' end end,
    (select pg_catalog.string_agg(pg_catalog.quote_ident(o.option_name) || ' '
            || pg_catalog.quote_literal(o.option_value), ', ')
        from pg_catalog.pg_options_to_table(a.attfdwoptions) o),
    a.attnum
from pg_catalog.pg_attribute a
join pg_catalog.pg_type t on t.oid = a.atttypid
left join pg_catalog.pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum
where a.attrelid = $1::oid and a.attnum > 0 and not a.attisdropped
order by a.attnum";

/// Since version 18, `not null` is a constraint with a name. The usual names say nothing.
const NOT_NULL: &str = "\
select k.conkey[1],
    case when k.conname <> c.relname || '_' || a.attname || '_not_null'
        then 'CONSTRAINT ' || pg_catalog.quote_ident(k.conname) || ' ' else '' end
    || 'NOT NULL' || case when k.connoinherit then ' NO INHERIT' else '' end
from pg_catalog.pg_constraint k
join pg_catalog.pg_class c on c.oid = k.conrelid
join pg_catalog.pg_attribute a on a.attrelid = k.conrelid and a.attnum = k.conkey[1]
where k.conrelid = $1::oid and k.contype = 'n'";

/// A partition gets keys from its partitioned table, but must already have the checks.
const CONSTRAINTS: &str = "\
select 'CONSTRAINT ' || pg_catalog.quote_ident(k.conname) || ' '
        || pg_catalog.pg_get_constraintdef(k.oid),
    k.convalidated
from pg_catalog.pg_constraint k
where k.conrelid = $1::oid and k.contype in ('p', 'u', 'x', 'f', 'c') and k.conparentid = 0
    and (k.conislocal or $2::boolean)
order by pg_catalog.strpos('puxcf', k.contype::text), k.conname";

/// The sequences of `serial` columns.
const OWNED_SEQUENCES: &str = "\
select d.objid, d.objid::regclass, pg_catalog.format('%s.%I', d.refobjid::regclass, a.attname)
from pg_catalog.pg_depend d
join pg_catalog.pg_class c on c.oid = d.objid and c.relkind = 'S'
join pg_catalog.pg_attribute a on a.attrelid = d.refobjid and a.attnum = d.refobjsubid
where d.classid = 'pg_catalog.pg_class'::regclass and d.objsubid = 0
    and d.refclassid = 'pg_catalog.pg_class'::regclass and d.refobjid = $1::oid
    and d.deptype = 'a'
order by a.attnum, d.objid";

const FOREIGN: &str = "\
select 'SERVER ' || pg_catalog.quote_ident(s.srvname) || coalesce(' OPTIONS ('
    || (select pg_catalog.string_agg(pg_catalog.quote_ident(o.option_name) || ' '
            || pg_catalog.quote_literal(o.option_value), ', ')
        from pg_catalog.pg_options_to_table(t.ftoptions) o) || ')', '')
from pg_catalog.pg_foreign_table t
join pg_catalog.pg_foreign_server s on s.oid = t.ftserver
where t.ftrelid = $1::oid";

impl Table<'_> {
    async fn write(&self, wire: &mut Wire, script: &mut Script) -> Result<(), Error> {
        // A partition is created like any table and attached at the end. Only that keeps the
        // order of its columns.
        let partition = self.bound.is_some();
        let mut owned = Vec::new();
        for row in wire.query(OWNED_SEQUENCES, &[self.id]).await? {
            let [sequence, name, column] = row_of(row)?;
            let name = text(name);
            let options = sequence_options(wire, &text(sequence), false).await?;
            script.add(format!("CREATE SEQUENCE {name} {options}"));
            owned.push(format!("ALTER SEQUENCE {name} OWNED BY {}", text(column)));
        }

        let mut not_null = Vec::new();
        for row in wire.query(NOT_NULL, &[self.id]).await? {
            let [column, constraint] = row_of(row)?;
            not_null.push((text(column), text(constraint)));
        }
        let mut lines = Vec::new();
        let mut later = Vec::new();
        for row in wire.query(COLUMNS, &[self.id]).await? {
            let [
                column,
                type_name,
                local,
                collation,
                required,
                expression,
                generated,
                identity,
                storage,
                options,
                number,
            ] = row_of(row)?;
            let (column, number) = (text(column), text(number));
            let generated = text(generated);
            let alter = |change: String| {
                let foreign = if self.kind == "f" { "FOREIGN " } else { "" };
                format!(
                    "ALTER {foreign}TABLE ONLY {} ALTER COLUMN {column} {change}",
                    self.name
                )
            };
            if let Some(storage) = storage {
                later.push(alter(format!("SET STORAGE {storage}")));
            }
            if !flag(local) && !partition {
                // The column comes from the parent, but can have a default of its own.
                if let Some(default) = expression.filter(|_| generated.is_empty()) {
                    later.push(alter(format!("SET DEFAULT {default}")));
                }
                continue;
            }
            let mut line = format!("{column} {}", text(type_name));
            if let Some(options) = options {
                line += &format!(" OPTIONS ({options})");
            }
            if let Some(collation) = collation {
                line += &format!(" COLLATE {collation}");
            }
            match (generated.as_str(), expression) {
                ("", Some(default)) => line += &format!(" DEFAULT {default}"),
                (kind, Some(expression)) => {
                    let kind = if kind == "s" { "STORED" } else { "VIRTUAL" };
                    line += &format!(" GENERATED ALWAYS AS ({expression}) {kind}");
                }
                (_, None) => {}
            }
            let identity = text(identity);
            if !identity.is_empty() && !partition {
                let when = if identity == "a" {
                    "ALWAYS"
                } else {
                    "BY DEFAULT"
                };
                let options = identity_options(wire, self.id, &number).await?;
                line += &format!(" GENERATED {when} AS IDENTITY{options}");
            }
            if flag(required) {
                let named = not_null.iter().find(|(column, _)| *column == number);
                line += " ";
                line += named.map_or("NOT NULL", |(_, constraint)| constraint);
            }
            lines.push(line);
        }

        let all = if partition { "true" } else { "false" };
        for row in wire.query(CONSTRAINTS, &[self.id, all]).await? {
            let [constraint, valid] = row_of(row)?;
            let constraint = text(constraint);
            if flag(valid) {
                lines.push(constraint);
            } else {
                // In a new table everything counts as checked.
                later.push(format!("ALTER TABLE {} ADD {constraint}", self.name));
            }
        }

        let foreign = if self.kind == "f" { "FOREIGN " } else { "" };
        let body = match lines.is_empty() {
            true => String::new(),
            false => format!("\n    {}\n", lines.join(",\n    ")),
        };
        let mut create = format!(
            "CREATE {}{foreign}TABLE {} ({body})",
            self.persistence, self.name
        );
        if !partition && !self.parents.is_empty() {
            create += &format!("\nINHERITS ({})", self.parents.join(", "));
        }
        if let Some(key) = &self.partition_key {
            create += &format!("\nPARTITION BY {key}");
        }
        if self.kind == "f" {
            let server = one::<1>(wire, FOREIGN, &[self.id]).await?;
            let server = server.map(|[server]| text(server)).unwrap_or_default();
            create += &format!("\n{server}");
        }
        create += &self.with;
        script.add(create);
        for statement in owned.into_iter().chain(later) {
            script.add(statement);
        }
        if let (Some(bound), Some(parent)) = (&self.bound, self.parents.first()) {
            script.add(format!(
                "ALTER TABLE ONLY {parent} ATTACH PARTITION {} {bound}",
                self.name
            ));
        }
        Ok(())
    }
}

/// What differs from a plain sequence of its type.
const SEQUENCE_OPTIONS: &str = "\
select pg_catalog.format_type(s.seqtypid, null), s.seqstart, s.seqincrement, s.seqmax, s.seqmin,
    s.seqcache, s.seqcycle,
    case s.seqtypid when 'int2'::regtype then 32767 when 'int4'::regtype then 2147483647
        else 9223372036854775807 end
from pg_catalog.pg_sequence s
where s.seqrelid = $1::oid";

/// The sequence of an identity column has the type of the column.
async fn sequence_options(wire: &mut Wire, id: &str, identity: bool) -> Result<String, Error> {
    let found = one(wire, SEQUENCE_OPTIONS, &[id]).await?;
    let missing = || Error::new(ErrorKind::NotFound, "a sequence was dropped at this moment");
    let [type_name, start, step, max, min, cache, cycle, largest] = found.ok_or_else(missing)?;
    let (start, step, largest) = (text(start), text(step), text(largest));
    let (max, min) = (text(max), text(min));
    let (usual_min, usual_max) = if step.starts_with('-') {
        // One more in absolute value, as usual for integers.
        let smallest = largest.parse::<i64>().map_or(i64::MIN, |max| -max - 1);
        (smallest.to_string(), "-1".to_owned())
    } else {
        ("1".to_owned(), largest)
    };
    let mut options = Vec::new();
    if !identity {
        options.push(format!("AS {}", text(type_name)));
    }
    if step != "1" {
        options.push(format!("INCREMENT BY {step}"));
    }
    if min != usual_min {
        options.push(format!("MINVALUE {min}"));
    }
    if max != usual_max {
        options.push(format!("MAXVALUE {max}"));
    }
    let usual_start = if step.starts_with('-') { &max } else { &min };
    if start != *usual_start {
        options.push(format!("START WITH {start}"));
    }
    let cache = text(cache);
    if cache != "1" {
        options.push(format!("CACHE {cache}"));
    }
    if flag(cycle) {
        options.push("CYCLE".to_owned());
    }
    Ok(options.join(" "))
}

/// With the name of the sequence, unless it is the usual one.
const IDENTITY: &str = "\
select d.objid,
    case when c.relname <> t.relname || '_' || a.attname || '_seq'
            or c.relnamespace <> t.relnamespace
        then 'SEQUENCE NAME ' || d.objid::regclass end
from pg_catalog.pg_depend d
join pg_catalog.pg_class c on c.oid = d.objid and c.relkind = 'S'
join pg_catalog.pg_class t on t.oid = d.refobjid
join pg_catalog.pg_attribute a on a.attrelid = d.refobjid and a.attnum = d.refobjsubid
where d.classid = 'pg_catalog.pg_class'::regclass and d.objsubid = 0
    and d.refclassid = 'pg_catalog.pg_class'::regclass and d.refobjid = $1::oid
    and d.refobjsubid = $2::int and d.deptype = 'i'";

async fn identity_options(wire: &mut Wire, table: &str, column: &str) -> Result<String, Error> {
    let Some([sequence, name]) = one(wire, IDENTITY, &[table, column]).await? else {
        return Ok(String::new());
    };
    let options = sequence_options(wire, &text(sequence), true).await?;
    let mut parts = vec![text(name), options];
    parts.retain(|part| !part.is_empty());
    Ok(match parts.is_empty() {
        true => String::new(),
        false => format!(" ({})", parts.join(" ")),
    })
}

const SEQUENCE: &str = "\
select c.oid, c.oid::regclass, case when c.relpersistence = 'u' then 'UNLOGGED ' else '' end,
    (select pg_catalog.format('ALTER SEQUENCE %s OWNED BY %s.%I', c.oid::regclass,
            d.refobjid::regclass, a.attname)
        from pg_catalog.pg_depend d
        join pg_catalog.pg_attribute a on a.attrelid = d.refobjid and a.attnum = d.refobjsubid
        where d.classid = 'pg_catalog.pg_class'::regclass and d.objid = c.oid
            and d.refclassid = 'pg_catalog.pg_class'::regclass and d.deptype = 'a'),
    (select pg_catalog.format('-- Belongs to the identity column %I of %s, which creates it.',
            a.attname, d.refobjid::regclass)
        from pg_catalog.pg_depend d
        join pg_catalog.pg_attribute a on a.attrelid = d.refobjid and a.attnum = d.refobjsubid
        where d.classid = 'pg_catalog.pg_class'::regclass and d.objid = c.oid
            and d.refclassid = 'pg_catalog.pg_class'::regclass and d.deptype = 'i'),
    pg_catalog.format('COMMENT ON SEQUENCE %s IS %L', c.oid::regclass,
        pg_catalog.obj_description(c.oid, 'pg_class'))
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1 and c.relname = $2 and c.relkind = 'S'";

async fn sequence(wire: &mut Wire, object: &ObjectPath) -> Result<Script, Error> {
    let names = [object.schema.as_str(), object.name.as_str()];
    let found = one(wire, SEQUENCE, &names).await?;
    let [id, name, persistence, owned, identity, comment] =
        found.ok_or_else(|| not_found(object))?;
    let options = sequence_options(wire, &text(id), false).await?;
    let note = identity.map_or(String::new(), |note| note + "\n");
    let mut script = Script::default();
    script.add(format!(
        "{note}CREATE {}SEQUENCE {} {options}",
        text(persistence),
        text(name)
    ));
    for statement in [owned, comment].into_iter().flatten() {
        if !statement.ends_with(" IS NULL") {
            script.add(statement);
        }
    }
    Ok(script)
}

const INDEX: &str = "\
select pg_catalog.pg_get_indexdef(c.oid),
    (select pg_catalog.format('ALTER TABLE %s ADD CONSTRAINT %I %s', k.conrelid::regclass,
            k.conname, pg_catalog.pg_get_constraintdef(k.oid))
        from pg_catalog.pg_constraint k
        where k.conindid = c.oid and k.contype in ('p', 'u', 'x')),
    pg_catalog.obj_description(c.oid, 'pg_class') is not null,
    pg_catalog.format('COMMENT ON INDEX %s IS %L', c.oid::regclass,
        pg_catalog.obj_description(c.oid, 'pg_class'))
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1 and c.relname = $2 and c.relkind in ('i', 'I')";

async fn index(wire: &mut Wire, object: &ObjectPath) -> Result<Script, Error> {
    let names = [object.schema.as_str(), object.name.as_str()];
    let found = one(wire, INDEX, &names).await?;
    let [definition, constraint, commented, comment] = found.ok_or_else(|| not_found(object))?;
    let mut script = Script::default();
    // An index behind a constraint is only created again by the constraint.
    script.add(text(constraint.or(definition)));
    if flag(commented) {
        script.add(text(comment));
    }
    Ok(script)
}

const TRIGGER: &str = "\
select t.oid, t.tgrelid
from pg_catalog.pg_trigger t
join pg_catalog.pg_class c on c.oid = t.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1 and t.tgname = $2 and c.relname = $3";

async fn trigger(wire: &mut Wire, object: &ObjectPath) -> Result<Script, Error> {
    let relation = object.relation.as_deref().ok_or_else(|| {
        Error::new(
            ErrorKind::NotFound,
            "a trigger is only found together with its table, which is missing",
        )
    })?;
    let names = [object.schema.as_str(), object.name.as_str(), relation];
    let found = one::<2>(wire, TRIGGER, &names).await?;
    let [id, _] = found.ok_or_else(|| not_found(object))?;
    let mut script = Script::default();
    let sql = TRIGGERS.replace(
        "t.tgrelid = $1::oid and not t.tgisinternal and t.tgparentid = 0",
        "t.oid = $1::oid",
    );
    script.add_rows(wire.query(&sql, &[&text(id)]).await?);
    Ok(script)
}

async fn routine(wire: &mut Wire, object: &ObjectPath) -> Result<Script, Error> {
    let sql = format!(
        "\
select p.oid, p.prokind, {SIGNATURE},
    case when p.prokind <> 'a' then pg_catalog.pg_get_functiondef(p.oid) end,
    pg_catalog.obj_description(p.oid, 'pg_proc') is not null,
    pg_catalog.format('COMMENT ON %s %s IS %L',
        case p.prokind when 'p' then 'PROCEDURE' when 'a' then 'AGGREGATE' else 'FUNCTION' end,
        p.oid::regprocedure, pg_catalog.obj_description(p.oid, 'pg_proc'))
from pg_catalog.pg_proc p
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
where n.nspname = $1 and p.proname = $2"
    );
    let names = [object.schema.as_str(), object.name.as_str()];
    let mut found = Vec::new();
    for row in wire.query(&sql, &names).await? {
        found.push(row_of::<6>(row)?);
    }
    let signature = object.signature.as_deref();
    if signature.is_none() && found.len() > 1 {
        let signatures: Vec<_> = found
            .into_iter()
            .map(|[_, _, signature, ..]| format!("({})", text(signature)))
            .collect();
        return Err(Error::new(
            ErrorKind::NotFound,
            format!(
                "there are several routines {}.{}, tell them apart by their arguments: {}",
                object.schema,
                object.name,
                signatures.join(", ")
            ),
        ));
    }
    let [id, kind, _, definition, commented, comment] = found
        .into_iter()
        .find(|[_, _, found, ..]| {
            signature.is_none_or(|wanted| wanted == found.as_deref().unwrap_or_default())
        })
        .ok_or_else(|| not_found(object))?;
    let mut script = Script::default();
    if text(kind) == "a" {
        script.add(aggregate(wire, &text(id)).await?);
    } else {
        script.add(text(definition));
    }
    if flag(commented) {
        script.add(text(comment));
    }
    Ok(script)
}

/// In the order in which they are written, with the values that say nothing.
const AGGREGATE: &str = "\
select pg_catalog.format('%I.%I(%s)', n.nspname, p.proname,
        coalesce(nullif(pg_catalog.pg_get_function_identity_arguments(p.oid), ''), '*')),
    (select pg_catalog.json_agg(o.name || coalesce(' = ' || o.value, '') order by o.i)
        from (values
            (1, 'SFUNC', a.aggtransfn::text, false),
            (2, 'STYPE', pg_catalog.format_type(a.aggtranstype, null), false),
            (3, 'SSPACE', nullif(a.aggtransspace, 0)::text, false),
            (4, 'FINALFUNC', a.aggfinalfn::text, false),
            (5, 'FINALFUNC_EXTRA', null, a.aggfinalextra),
            (6, 'FINALFUNC_MODIFY', case when a.aggfinalfn <> 0 then case a.aggfinalmodify
                when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end,
                false),
            (7, 'COMBINEFUNC', a.aggcombinefn::text, false),
            (8, 'SERIALFUNC', a.aggserialfn::text, false),
            (9, 'DESERIALFUNC', a.aggdeserialfn::text, false),
            (10, 'INITCOND', pg_catalog.quote_literal(a.agginitval), false),
            (11, 'MSFUNC', a.aggmtransfn::text, false),
            (12, 'MINVFUNC', a.aggminvtransfn::text, false),
            (13, 'MSTYPE', case when a.aggmtranstype <> 0
                then pg_catalog.format_type(a.aggmtranstype, null) end, false),
            (14, 'MSSPACE', nullif(a.aggmtransspace, 0)::text, false),
            (15, 'MFINALFUNC', a.aggmfinalfn::text, false),
            (16, 'MFINALFUNC_EXTRA', null, a.aggmfinalextra),
            (17, 'MFINALFUNC_MODIFY', case when a.aggmfinalfn <> 0 then case a.aggmfinalmodify
                when 'r' then 'READ_ONLY' when 's' then 'SHAREABLE' else 'READ_WRITE' end end,
                false),
            (18, 'MINITCOND', pg_catalog.quote_literal(a.aggminitval), false),
            (19, 'SORTOP', (select pg_catalog.format('OPERATOR(%I.%s)', sn.nspname, s.oprname)
                from pg_catalog.pg_operator s
                join pg_catalog.pg_namespace sn on sn.oid = s.oprnamespace
                where s.oid = a.aggsortop), false),
            (20, 'PARALLEL', case p.proparallel when 's' then 'SAFE' when 'r' then 'RESTRICTED'
                end, false),
            (21, 'HYPOTHETICAL', null, a.aggkind = 'h')
        ) o (i, name, value, present)
        where o.present or o.value <> '-')
from pg_catalog.pg_aggregate a
join pg_catalog.pg_proc p on p.oid = a.aggfnoid
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
where p.oid = $1::oid";

async fn aggregate(wire: &mut Wire, id: &str) -> Result<String, Error> {
    let missing = || {
        Error::new(
            ErrorKind::NotFound,
            "the aggregate was dropped at this moment",
        )
    };
    let [head, options] = one(wire, AGGREGATE, &[id]).await?.ok_or_else(missing)?;
    let options: Vec<String> = json(options)?;
    Ok(format!(
        "CREATE AGGREGATE {} (\n    {}\n)",
        text(head),
        options.join(",\n    ")
    ))
}

const TYPE: &str = "\
select t.oid, t.oid::regtype, t.typtype, t.typrelid,
    pg_catalog.obj_description(t.oid, 'pg_type') is not null,
    pg_catalog.format('COMMENT ON %s %s IS %L',
        case when t.typtype = 'd' then 'DOMAIN' else 'TYPE' end, t.oid::regtype,
        pg_catalog.obj_description(t.oid, 'pg_type'))
from pg_catalog.pg_type t
join pg_catalog.pg_namespace n on n.oid = t.typnamespace
where n.nspname = $1 and t.typname = $2";

const ENUM: &str = "\
select pg_catalog.quote_literal(e.enumlabel) from pg_catalog.pg_enum e
where e.enumtypid = $1::oid
order by e.enumsortorder";

const FIELDS: &str = "\
select pg_catalog.format('%I %s', a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod))
    || case when a.attcollation <> t.typcollation
        then ' COLLATE ' || a.attcollation::regcollation else '' end
from pg_catalog.pg_attribute a
join pg_catalog.pg_type t on t.oid = a.atttypid
where a.attrelid = $1::oid and a.attnum > 0 and not a.attisdropped
order by a.attnum";

const FIELD_COMMENTS: &str = "\
select pg_catalog.format('COMMENT ON COLUMN %s.%I IS %L', $2::text, a.attname, d.description)
from pg_catalog.pg_description d
join pg_catalog.pg_attribute a on a.attrelid = d.objoid and a.attnum = d.objsubid
where d.classoid = 'pg_catalog.pg_class'::regclass and d.objoid = $1::oid and d.objsubid > 0
order by a.attnum";

const DOMAIN: &str = "\
select ' AS ' || pg_catalog.format_type(t.typbasetype, t.typtypmod)
    || case when t.typcollation <> b.typcollation
        then ' COLLATE ' || t.typcollation::regcollation else '' end
    || coalesce(' DEFAULT ' || pg_catalog.pg_get_expr(t.typdefaultbin, 0),
        ' DEFAULT ' || pg_catalog.quote_literal(t.typdefault), '')
    || case when t.typnotnull then ' NOT NULL' else '' end
    || coalesce((select pg_catalog.string_agg(pg_catalog.format(E'\\n    CONSTRAINT %I %s',
            k.conname, pg_catalog.pg_get_constraintdef(k.oid)), '' order by k.conname)
        from pg_catalog.pg_constraint k
        where k.contypid = t.oid and k.contype = 'c' and k.convalidated), '')
from pg_catalog.pg_type t
join pg_catalog.pg_type b on b.oid = t.typbasetype
where t.oid = $1::oid";

/// Constraints that hold only for new values.
const DOMAIN_LATER: &str = "\
select pg_catalog.format('ALTER DOMAIN %s ADD CONSTRAINT %I %s', k.contypid::regtype, k.conname,
    pg_catalog.pg_get_constraintdef(k.oid))
from pg_catalog.pg_constraint k
where k.contypid = $1::oid and k.contype = 'c' and not k.convalidated
order by k.conname";

/// `to_jsonb` because the name of the multirange is only there since version 14.
const RANGE: &str = "\
select 'SUBTYPE = ' || pg_catalog.format_type(r.rngsubtype, null)
    || case when not o.opcdefault
        then pg_catalog.format(', SUBTYPE_OPCLASS = %I.%I', n.nspname, o.opcname) else '' end
    || case when r.rngcollation <> t.typcollation
        then ', COLLATION = ' || r.rngcollation::regcollation else '' end
    || case when r.rngcanonical <> 0 then ', CANONICAL = ' || r.rngcanonical else '' end
    || case when r.rngsubdiff <> 0 then ', SUBTYPE_DIFF = ' || r.rngsubdiff else '' end
    || coalesce(', MULTIRANGE_TYPE_NAME = '
        || (pg_catalog.to_jsonb(r) ->> 'rngmultitypid')::oid::regtype, '')
from pg_catalog.pg_range r
join pg_catalog.pg_type t on t.oid = r.rngsubtype
join pg_catalog.pg_opclass o on o.oid = r.rngsubopc
join pg_catalog.pg_namespace n on n.oid = o.opcnamespace
where r.rngtypid = $1::oid";

async fn a_type(wire: &mut Wire, object: &ObjectPath) -> Result<Script, Error> {
    let names = [object.schema.as_str(), object.name.as_str()];
    let found = one(wire, TYPE, &names).await?;
    let [id, name, kind, relation, commented, comment] = found.ok_or_else(|| not_found(object))?;
    let (id, name, relation) = (text(id), text(name), text(relation));
    let list = |rows: Vec<TextRow>, separator: &str| {
        let items: Vec<String> = rows
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect();
        items.join(separator)
    };
    let mut script = Script::default();
    match text(kind).as_str() {
        "e" => {
            let values = list(wire.query(ENUM, &[&id]).await?, ", ");
            script.add(format!("CREATE TYPE {name} AS ENUM ({values})"));
        }
        "c" => {
            let fields = list(wire.query(FIELDS, &[&relation]).await?, ",\n    ");
            script.add(format!("CREATE TYPE {name} AS (\n    {fields}\n)"));
            let comments = wire.query(FIELD_COMMENTS, &[&relation, &name]).await?;
            script.add_rows(comments);
        }
        "d" => {
            let rest = list(wire.query(DOMAIN, &[&id]).await?, "");
            script.add(format!("CREATE DOMAIN {name}{rest}"));
            script.add_rows(wire.query(DOMAIN_LATER, &[&id]).await?);
        }
        "r" => {
            let options = list(wire.query(RANGE, &[&id]).await?, "");
            script.add(format!("CREATE TYPE {name} AS RANGE ({options})"));
        }
        _ => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "{name} is a type written in C, for which there is no definition in SQL. \
                     It usually comes with an extension"
                ),
            ));
        }
    }
    if flag(commented) {
        script.add(text(comment));
    }
    Ok(script)
}
