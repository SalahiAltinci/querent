//! Whether a table is simple: a change of its rows then runs nothing that somebody has defined,
//! apart from triggers, which are told, and reaches no other rows than its keys say.
//!
//! Everything here is a list of what is allowed. Expressions, such as defaults and checks, are
//! read as the server keeps them, because that form names each function, operator and type by its
//! number, also those that no dependency is recorded for.

use std::collections::{HashMap, HashSet};

use querent_core::{
    Error,
    facts::{Change, Doubt, Facts, FollowUp, NO_TYPE, ObjectName, Question, Reference, TableFacts},
};

use crate::{
    names,
    wire::{TextRow, Wire},
};

/// Objects of the server itself have smaller numbers.
const FIRST_OF_PEOPLE: u32 = 16_384;

/// Extensions whose functions in C only compute. Not one that runs a text as SQL, such as `dblink`
/// or `tablefunc`.
const EXTENSIONS: &str = "('bloom', 'btree_gin', 'btree_gist', 'citext', 'cube', 'fuzzystrmatch', \
    'hstore', 'intarray', 'isn', 'ltree', 'pg_trgm', 'pgcrypto', 'postgis', 'seg', 'unaccent', \
    'uuid-ossp', 'vector')";

/// Built-in functions that change nothing but sequences, although their values differ.
const VOLATILE: &str = "('clock_timestamp', 'currval', 'gen_random_uuid', 'lastval', 'nextval', \
    'random', 'random_normal', 'timeofday', 'uuidv4', 'uuidv7')";

/// What expressions may consist of. All of these only compute, with functions, operators and types
/// that they name.
const NODES: [&str; 31] = [
    "ARRAY",
    "ARRAYCOERCEEXPR",
    "ARRAYEXPR",
    "BOOLEANTEST",
    "BOOLEXPR",
    "CASE",
    "CASEEXPR",
    "CASETESTEXPR",
    "CASEWHEN",
    "COALESCE",
    "COALESCEEXPR",
    "COERCETODOMAIN",
    "COERCETODOMAINVALUE",
    "COERCEVIAIO",
    "COLLATE",
    "COLLATEEXPR",
    "CONST",
    "DISTINCTEXPR",
    "FUNCEXPR",
    "MINMAX",
    "MINMAXEXPR",
    "NEXTVALUEEXPR",
    "NULLIFEXPR",
    "NULLTEST",
    "OPEXPR",
    "RELABELTYPE",
    "SCALARARRAYOPEXPR",
    "SQLVALUEFUNCTION",
    "SUBSCRIPTINGREF",
    "VAR",
    "WHEN",
];

/// Columns of `pg_class` that were looked at for this file. A test fails when a server has another
/// one, because it could stand for something that makes a table less simple.
pub const KNOWN_COLUMNS: &str = "oid relname relnamespace reltype reloftype relowner relam \
    relfilenode reltablespace relpages reltuples relallvisible relallfrozen reltoastrelid \
    relhasindex relisshared relpersistence relkind relnatts relchecks relhasrules relhastriggers \
    relhassubclass relrowsecurity relforcerowsecurity relispopulated relreplident relispartition \
    relrewrite relfrozenxid relminmxid relacl reloptions relpartbound";

/// Whether this object is a part of one of those extensions. Each kind of object has a number in
/// another table.
fn is_of_extension(class: &str, id: &str) -> String {
    format!(
        "exists (select 1 from pg_depend m
            join pg_extension x on x.oid = m.refobjid
                and m.refclassid = 'pg_extension'::regclass
            where m.classid = '{class}'::regclass and m.objid = {id} and m.deptype = 'e'
                and x.extname in {EXTENSIONS})"
    )
}

/// Only an administrator can make a function in C. So nobody else can add one to an extension that
/// is theirs, and then let it count as harmless.
fn is_known_function(id: &str) -> String {
    let is_of_extension = is_of_extension("pg_proc", "f.oid");
    format!(
        "exists (select 1 from pg_proc f join pg_language l on l.oid = f.prolang
            where f.oid = {id} and l.lanname in ('c', 'internal') and {is_of_extension})"
    )
}

fn tables(version: u32) -> String {
    let generated = match version {
        12.. => "s.attgenerated <> ''",
        _ => "false",
    };
    format!(
        "\
select c.oid, n.nspname, c.relname,
    case
        when c.oid < 16384 then 'belongs to the database itself'
        when c.relkind = 'p' then 'is partitioned'
        when c.relkind in ('v', 'm') then 'is a view'
        when c.relkind = 'f' then 'is a table of another server'
        when c.relkind <> 'r' then 'isn''t an ordinary table'
        when c.relispartition then 'is a part of another table'
        when c.reloftype <> 0 then 'has a type of its own'
        when a.amname is distinct from 'heap' then 'keeps its rows in a way of its own'
        when exists (select 1 from pg_inherits i where i.inhparent = c.oid)
            then 'has tables that share its rows'
        when exists (select 1 from pg_inherits i where i.inhrelid = c.oid)
            then 'shares its rows with another table'
        when exists (select 1 from pg_rewrite r where r.ev_class = c.oid) then 'has rules'
        when row_security_active(c.oid) then 'has policies that hold for this login'
    end,
    (select json_agg(s.attname order by s.attnum) from pg_attribute s
        where s.attrelid = c.oid and s.attnum > 0 and not s.attisdropped),
    (select json_agg(distinct s.atttypid::text) from pg_attribute s
        where s.attrelid = c.oid and s.attnum > 0 and not s.attisdropped),
    (select json_agg(s.attname) from pg_attribute s
        where s.attrelid = c.oid and s.attnum > 0 and not s.attisdropped and {generated})
from pg_class c
join pg_namespace n on n.oid = c.relnamespace
left join pg_am a on a.oid = c.relam and a.oid < 16384
where c.oid = any ($1::oid[])"
    )
}

/// What the server computes when rows change, or when it counts for its statistics.
fn expressions(version: u32) -> String {
    let statistics = match version {
        14.. => {
            "union all select s.stxrelid, s.stxexprs::text from pg_statistic_ext s
                where s.stxexprs is not null"
        }
        _ => "",
    };
    format!(
        "\
select x.id, x.tree from (
    select d.adrelid as id, d.adbin::text as tree from pg_attrdef d
    union all select k.conrelid, k.conbin::text from pg_constraint k where k.conbin is not null
    union all select i.indrelid, i.indexprs::text from pg_index i where i.indexprs is not null
    union all select i.indrelid, i.indpred::text from pg_index i where i.indpred is not null
    {statistics}
) x
where x.id = any ($1::oid[])"
    )
}

/// How indexes and keys compare: with their own operators and ways to keep them.
fn comparisons() -> String {
    format!(
        "\
select i.indrelid, 'an index works in a way of its own', null
from pg_index i
join pg_class c on c.oid = i.indexrelid
where i.indrelid = any ($1::oid[])
    and (c.relam >= 16384 and not {method}
        or exists (select 1 from unnest(i.indclass::oid[]) o (id)
            where o.id >= 16384 and not {class}))
union all
select x.id, null, x.operators::text
from (
    select k.conrelid as id, k.conexclop as operators from pg_constraint k
    union all select k.conrelid, k.conpfeqop from pg_constraint k
    union all select k.conrelid, k.conppeqop from pg_constraint k
    union all select k.conrelid, k.conffeqop from pg_constraint k
    union all select k.confrelid, k.conpfeqop from pg_constraint k
    union all select k.confrelid, k.conppeqop from pg_constraint k
    union all select k.confrelid, k.conffeqop from pg_constraint k
) x
where x.operators is not null and x.id = any ($1::oid[])",
        method = is_of_extension("pg_am", "c.relam"),
        class = is_of_extension("pg_opclass", "o.id"),
    )
}

/// A disabled one doesn't run. The bits are those of the server.
const TRIGGERS: &str = "\
select t.tgrelid, t.tgtype & 4 <> 0, t.tgtype & 16 <> 0, t.tgtype & 8 <> 0, t.tgtype & 32 <> 0
from pg_trigger t
where t.tgrelid = any ($1::oid[]) and not t.tgisinternal and t.tgenabled <> 'D'";

const REFERENCES: &str = "\
select k.confrelid, n.nspname, c.relname, k.confdeltype, k.confupdtype,
    (select json_agg(a.attname) from pg_attribute a
        where a.attrelid = k.conrelid and a.attnum = any (k.conkey)),
    (select json_agg(a.attname) from pg_attribute a
        where a.attrelid = k.confrelid and a.attnum = any (k.confkey))
from pg_constraint k
join pg_class c on c.oid = k.conrelid
join pg_namespace n on n.oid = c.relnamespace
where k.contype = 'f' and k.confrelid = any ($1::oid[])
order by n.nspname, c.relname, k.conname";

const SEQUENCES: &str = "\
select c.oid from pg_class c where c.oid = any ($1::oid[]) and c.relkind = 'S'";

const OPERATORS: &str = "\
select o.oid, o.oprcode::oid from pg_operator o where o.oid = any ($1::oid[])";

/// What a type consists of, and the checks of a domain.
fn types() -> String {
    format!(
        "\
select t.oid,
    case
        when t.oid < 16384 and t.typtype in ('b', 'r', 'm') then 'simple'
        when t.typtype = 'e' then 'simple'
        when t.typtype = 'd' then t.typbasetype::text
        when t.typtype = 'b' and t.typelem <> 0 and t.typlen = -1
            and exists (select 1 from pg_type e where e.oid = t.typelem and e.typarray = t.oid)
            then t.typelem::text
        when t.typtype = 'b' and {extension} then 'simple'
    end,
    (select json_agg(k.conbin::text) from pg_constraint k
        where k.contypid = t.oid and k.conbin is not null),
    t.typdefaultbin::text
from pg_type t
where t.oid = any ($1::oid[])",
        extension = is_of_extension("pg_type", "t.oid")
    )
}

/// Those of the functions that only compute. What takes the inner form of a value, or the name of
/// a table or type as a text, can reach something that isn't named in the expression.
fn harmless_functions() -> String {
    format!(
        "\
select p.oid from pg_proc p
where p.oid = any ($1::oid[]) and p.prokind = 'f' and (
    p.oid < 16384 and p.pronamespace = 'pg_catalog'::regnamespace
        and not ('cstring'::regtype::oid = any (p.proargtypes::oid[]))
        and not ('internal'::regtype::oid = any (p.proargtypes::oid[]))
        and p.proname !~ '(_to_xml|^pg_input_)'
        and (p.provolatile in ('i', 's') or p.proname in {VOLATILE})
    or {known})",
        known = is_known_function("p.oid")
    )
}

/// What people have defined for the whole database, so that plain signs and values run it.
fn whole_database() -> String {
    format!(
        "\
select
    case
        when exists (select 1 from pg_operator o
            where o.oid >= 16384
                and exists (select 1 from pg_operator b
                    where b.oid < 16384 and b.oprname = o.oprname)
                and not {operator})
            then 'has an operator of its own with a usual sign'
        when exists (select 1 from pg_cast c
            join pg_proc p on p.oid = c.castfunc
            join pg_language l on l.oid = p.prolang
            where c.oid >= 16384 and not {cast}
                -- Every type for ranges gets one.
                and not (l.lanname = 'internal' and p.prosrc = 'multirange_constructor1'))
            then 'has a conversion of its own between types'
    end,
    case when exists (select 1 from pg_event_trigger e where e.evtenabled <> 'D')
        then 'has triggers that wait for definitions'
    end",
        operator = is_known_function("o.oprcode"),
        cast = is_known_function("c.castfunc"),
    )
}

/// `name('x')` is also a conversion to a type of this name, when no function fits. Tables and enums
/// aren't meant: nothing converts to the first, and the others run nothing.
fn routines() -> String {
    format!(
        "\
select p.proname from pg_proc p
where p.proname = any (array(select json_array_elements_text($1::json)))
    and p.oid >= 16384 and not {}
union select t.typname from pg_type t
where t.typname = any (array(select json_array_elements_text($1::json)))
    and t.oid >= 16384 and t.typrelid = 0 and t.typtype <> 'e'",
        is_known_function("p.oid")
    )
}

/// The same for the words that this file holds, so that nothing from the database gets into them.
fn doubt(text: &str) -> Doubt {
    const KNOWN: [Doubt; 16] = [
        "belongs to the database itself",
        "is partitioned",
        "is a view",
        "is a table of another server",
        "isn't an ordinary table",
        "is a part of another table",
        "has a type of its own",
        "keeps its rows in a way of its own",
        "has tables that share its rows",
        "shares its rows with another table",
        "has rules",
        "has policies that hold for this login",
        "has an index that works in a way of its own",
        "has an operator of its own with a usual sign",
        "has a conversion of its own between types",
        "has triggers that wait for definitions",
    ];
    let known = KNOWN.iter().find(|known| **known == text);
    known.copied().unwrap_or("isn't simple")
}

const OWN_TYPE: Doubt = "has a column of a type that can run something";
const OWN_FUNCTION: Doubt = "uses a function of somebody in a default, a check or an index";

/// Everything that an expression names.
#[derive(Debug, Default, PartialEq, Eq)]
struct Used {
    functions: HashSet<u32>,
    operators: HashSet<u32>,
    /// Those of people.
    types: HashSet<u32>,
    /// Something that isn't on the list.
    is_strange: bool,
}

impl Used {
    /// Adds what stands in the form in which the server keeps an expression:
    /// `{OPEXPR :opno 521 :opfuncid 147 … :args (…)}`.
    fn read(&mut self, tree: &str) {
        let mut words = tree
            .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '}'))
            .filter(|word| !word.is_empty())
            .peekable();
        while let Some(word) = words.next() {
            if let Some(at) = word.find('{') {
                self.is_strange |= at > 0 || !NODES.contains(&&word[1..]);
                continue;
            }
            let Some(field) = word.strip_prefix(':') else {
                continue;
            };
            let number = words.peek().and_then(|next| next.parse::<u32>().ok());
            let Some(number) = number.filter(|number| *number > 0) else {
                continue;
            };
            let field = field.to_ascii_lowercase();
            match &*field {
                "opno" => drop(self.operators.insert(number)),
                _ if field.ends_with("funcid") => drop(self.functions.insert(number)),
                _ if number >= FIRST_OF_PEOPLE
                    && (field.ends_with("type") || field.ends_with("typeid")) =>
                {
                    self.types.insert(number);
                }
                _ => {}
            }
        }
    }

    fn add(&mut self, other: &Self) {
        self.functions.extend(&other.functions);
        self.operators.extend(&other.operators);
        self.types.extend(&other.types);
        self.is_strange |= other.is_strange;
    }
}

/// A type, and what has to be simple so that it is simple.
struct Kind {
    is_known: bool,
    used: Used,
}

fn number(value: Option<&String>) -> u32 {
    value.and_then(|value| value.parse().ok()).unwrap_or(0)
}

fn list(value: Option<&String>) -> Vec<String> {
    let parsed = value.and_then(|value| serde_json::from_str::<Vec<String>>(value).ok());
    parsed.unwrap_or_default()
}

/// A row with fewer values than its query has would be a mistake here, and then counts as unknown.
fn at(row: &TextRow, place: usize) -> Option<&String> {
    row.get(place)?.as_ref()
}

fn is_true(row: &TextRow, place: usize) -> bool {
    at(row, place).is_some_and(|value| value == "t")
}

fn array(ids: impl IntoIterator<Item = u32>) -> String {
    let ids: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
    format!("{{{}}}", ids.join(","))
}

fn quoted(name: &ObjectName) -> String {
    let quote = |part: &str| format!("\"{}\"", part.replace('"', "\"\""));
    match &name.schema {
        Some(schema) => format!("{}.{}", quote(schema), quote(&name.name)),
        None => quote(&name.name),
    }
}

/// The numbers of what these names mean with the search path of the user, 0 for nothing.
async fn resolve(wire: &mut Wire, query: &str, names: &[ObjectName]) -> Result<Vec<u32>, Error> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let quoted: Vec<String> = names.iter().map(quoted).collect();
    let quoted = serde_json::to_string(&quoted).unwrap_or_default();
    let rows = wire.query_on_any_path(query, &[&quoted]).await?;
    let mut found: Vec<u32> = rows.iter().map(|row| number(at(row, 0))).collect();
    found.resize(names.len(), 0);
    Ok(found)
}

/// The caller ends the transaction, or goes back to a savepoint, which restores the search path.
pub async fn load(wire: &mut Wire, question: &Question) -> Result<Facts, Error> {
    let session = wire.query_on_any_path(names::SESSION, &[]).await?;
    let schemas = list(session.first().and_then(|row| at(row, 2)));
    let tables = resolve(wire, names::TABLE_IDS, &question.tables).await?;
    let sequences = resolve(wire, names::TABLE_IDS, &question.sequences).await?;
    let types = resolve(wire, names::TYPE_IDS, &question.types).await?;
    wire.use_safe_path().await?;

    let mut facts = Facts::default();
    let is_temporary = |schema: &&String| schema.starts_with("pg_temp_");
    let mut usual = schemas.iter().filter(|schema| !is_temporary(schema));
    // Otherwise the usual names and signs can mean something else.
    let is_usual_path = usual.next().is_some_and(|first| first == "pg_catalog");
    let new_schema = schemas.iter().find(|one| !one.starts_with("pg_"));
    facts.new_schema = new_schema.cloned().unwrap_or_default();
    let whole = wire.query(&whole_database(), &[]).await?;
    let whole = whole.first();
    let text = |place| whole.and_then(|row| at(row, place)).map(|text| doubt(text));
    facts.doubt = text(0);
    if !is_usual_path {
        facts.doubt = Some("looks for usual names elsewhere first");
    }
    facts.definition_doubt = text(1);

    let wanted = serde_json::to_string(&question.routines).unwrap_or_default();
    let found = wire.query(&routines(), &[&wanted]).await?;
    facts.routines = found.iter().filter_map(|row| at(row, 0).cloned()).collect();
    let wanted = array(sequences.iter().copied());
    let found = wire.query(SEQUENCES, &[&wanted]).await?;
    let found: HashSet<u32> = found.iter().map(|row| number(at(row, 0))).collect();
    facts.sequences = sequences.iter().map(|id| found.contains(id)).collect();

    let (mut known, mut used) = table_facts(wire, &tables).await?;
    let kinds = type_kinds(wire, &used, &types).await?;
    let mut all = Used::default();
    used.values().for_each(|used| all.add(used));
    kinds.values().for_each(|kind| all.add(&kind.used));
    let harmless = harmless(wire, &all).await?;
    let is_harmless = |used: &Used| {
        used.functions.iter().all(|one| harmless.0.contains(one))
            && used.operators.iter().all(|one| harmless.1.contains(one))
    };
    for (id, table) in &mut known {
        let used = used.remove(id).unwrap_or_default();
        let found = if used
            .types
            .iter()
            .any(|one| !is_simple(*one, &kinds, &is_harmless))
        {
            Some(OWN_TYPE)
        } else if used.is_strange || !is_harmless(&used) {
            Some(OWN_FUNCTION)
        } else {
            None
        };
        table.doubt = table.doubt.or(found);
    }
    facts.types = types
        .iter()
        .map(|id| match is_simple(*id, &kinds, &is_harmless) {
            _ if *id == 0 => Some(NO_TYPE),
            true => None,
            false => Some("isn't a simple type"),
        })
        .collect();
    facts.tables = tables.iter().map(|id| known.get(id).cloned()).collect();
    Ok(facts)
}

/// The properties of the tables, and what they use.
async fn table_facts(
    wire: &mut Wire,
    ids: &[u32],
) -> Result<(HashMap<u32, TableFacts>, HashMap<u32, Used>), Error> {
    let mut known = HashMap::new();
    let mut used: HashMap<u32, Used> = HashMap::new();
    if ids.iter().all(|id| *id == 0) {
        return Ok((known, used));
    }
    let wanted = array(ids.iter().copied());
    for row in wire.query(&tables(wire.version), &[&wanted]).await? {
        let id = number(at(&row, 0));
        let table = TableFacts {
            schema: at(&row, 1).cloned().unwrap_or_default(),
            name: at(&row, 2).cloned().unwrap_or_default(),
            doubt: at(&row, 3).map(|text| doubt(text)),
            columns: list(at(&row, 4)),
            also_change: list(at(&row, 6)),
            ..TableFacts::default()
        };
        let types = list(at(&row, 5));
        let types = types.iter().map(|id| number(Some(id)));
        used.entry(id).or_default().types.extend(types);
        known.insert(id, table);
    }
    for row in wire.query(&expressions(wire.version), &[&wanted]).await? {
        let used = used.entry(number(at(&row, 0))).or_default();
        used.read(at(&row, 1).map_or("", String::as_str));
    }
    for row in wire.query(&comparisons(), &[&wanted]).await? {
        let id = number(at(&row, 0));
        if at(&row, 1).is_some()
            && let Some(table) = known.get_mut(&id)
        {
            let index = "has an index that works in a way of its own";
            table.doubt = table.doubt.or(Some(index));
        }
        let operators = at(&row, 2).map_or("", String::as_str);
        let operators = operators.trim_matches(['{', '}']).split(',');
        let operators = operators.filter_map(|one| one.parse::<u32>().ok());
        used.entry(id).or_default().operators.extend(operators);
    }
    for row in wire.query(TRIGGERS, &[&wanted]).await? {
        let Some(table) = known.get_mut(&number(at(&row, 0))) else {
            continue;
        };
        let kinds = [
            Change::Insert,
            Change::Update,
            Change::Delete,
            Change::Truncate,
        ];
        for (place, kind) in kinds.into_iter().enumerate() {
            if is_true(&row, place + 1) && !table.triggers.contains(&kind) {
                table.triggers.push(kind);
            }
        }
    }
    for row in wire.query(REFERENCES, &[&wanted]).await? {
        let Some(table) = known.get_mut(&number(at(&row, 0))) else {
            continue;
        };
        let follow_up = |place| match at(&row, place).map(String::as_str) {
            Some("a" | "r") => FollowUp::Nothing,
            Some("c") => FollowUp::Cascade,
            _ => FollowUp::Set,
        };
        table.referred_by.push(Reference {
            schema: at(&row, 1).cloned().unwrap_or_default(),
            name: at(&row, 2).cloned().unwrap_or_default(),
            on_delete: follow_up(3),
            on_update: follow_up(4),
            columns: list(at(&row, 5)),
            target_columns: list(at(&row, 6)),
        });
    }
    Ok((known, used))
}

/// Looks up types until nothing new comes: a domain has a base, and its checks can name others.
async fn type_kinds(
    wire: &mut Wire,
    used: &HashMap<u32, Used>,
    named: &[u32],
) -> Result<HashMap<u32, Kind>, Error> {
    let mut kinds: HashMap<u32, Kind> = HashMap::new();
    let first = used.values().flat_map(|used| &used.types).chain(named);
    let mut open: HashSet<u32> = first.copied().filter(|id| *id != 0).collect();
    while !open.is_empty() {
        let rows = wire.query(&types(), &[&array(open.drain())]).await?;
        let mut next = HashSet::new();
        for row in rows {
            let mut used = Used::default();
            let base = at(&row, 1).map(String::as_str);
            if let Some(base) = base.and_then(|base| base.parse().ok()) {
                used.types.insert(base);
            }
            for check in list(at(&row, 2)) {
                used.read(&check);
            }
            used.read(at(&row, 3).map_or("", String::as_str));
            next.extend(&used.types);
            let kind = Kind {
                is_known: base.is_some(),
                used,
            };
            kinds.insert(number(at(&row, 0)), kind);
        }
        next.retain(|id| !kinds.contains_key(id));
        // One that is gone would come again and again.
        for id in &next {
            let gone = Kind {
                is_known: false,
                used: Used::default(),
            };
            kinds.insert(*id, gone);
        }
        open = next;
    }
    Ok(kinds)
}

/// Whether everything behind a type is known and only computes.
fn is_simple(id: u32, kinds: &HashMap<u32, Kind>, is_harmless: &impl Fn(&Used) -> bool) -> bool {
    let mut open = vec![id];
    let mut seen = HashSet::new();
    while let Some(id) = open.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(kind) = kinds.get(&id) else {
            return false;
        };
        if !kind.is_known || kind.used.is_strange || !is_harmless(&kind.used) {
            return false;
        }
        open.extend(&kind.used.types);
    }
    true
}

/// The functions and operators among these that only compute.
async fn harmless(wire: &mut Wire, used: &Used) -> Result<(HashSet<u32>, HashSet<u32>), Error> {
    let operators = array(used.operators.iter().copied());
    let mut behind = HashMap::new();
    for row in wire.query(OPERATORS, &[&operators]).await? {
        behind.insert(number(at(&row, 0)), number(at(&row, 1)));
    }
    let all = used.functions.iter().chain(behind.values()).copied();
    let rows = wire.query(&harmless_functions(), &[&array(all)]).await?;
    let functions: HashSet<u32> = rows.iter().map(|row| number(at(row, 0))).collect();
    behind.retain(|_, function| functions.contains(function));
    Ok((functions, behind.into_keys().collect()))
}

/// Takes the lock that a change of rows needs, which a new trigger, rule or policy has to wait for.
/// Without the right to change rows, the one that only reads has to do.
pub async fn hold(wire: &mut Wire, tables: &[ObjectName]) -> Result<(), Error> {
    for table in tables {
        for mode in ["row exclusive", "access share"] {
            let lock = format!("lock table only {} in {mode} mode", quoted(table));
            wire.simple(&["savepoint querent_hold"]).await?;
            let held = wire.simple(&[&lock]).await;
            match held {
                Ok(_) => {
                    wire.simple(&["release savepoint querent_hold"]).await?;
                    break;
                }
                // A view, no right, or it is gone. The facts tell that.
                Err(error)
                    if matches!(
                        error.code.as_deref(),
                        Some("42501" | "42809" | "42P01" | "3F000")
                    ) =>
                {
                    let back = [
                        "rollback to savepoint querent_hold",
                        "release savepoint querent_hold",
                    ];
                    wire.simple(&back).await?;
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(tree: &str) -> Used {
        let mut used = Used::default();
        used.read(tree);
        used
    }

    #[test]
    fn an_expression_names_its_functions_operators_and_types() {
        // `value > 0 and f(value) > 0`, where `f` is somebody's.
        let found = used(
            "{BOOLEXPR :boolop and :args ({OPEXPR :opno 521 :opfuncid 147 :opresulttype 16 :args \
             ({COERCETODOMAINVALUE :typeId 20001 :typeMod -1} {CONST :consttype 23 :constlen 4 \
             :constvalue 4 [ 0 0 0 0 ]})} {FUNCEXPR :funcid 20002 :funcresulttype 23 :args <>})}",
        );
        assert_eq!(found.functions, HashSet::from([147, 20002]));
        assert_eq!(found.operators, HashSet::from([521]));
        assert_eq!(found.types, HashSet::from([20001]));
        assert!(!found.is_strange);
    }

    #[test]
    fn a_node_that_is_not_on_the_list_is_strange() {
        for tree in [
            "{XMLEXPR :op 0}",
            "{FUNCEXPR :funcid 1 :args ({ROW :args <>})}",
            "{}",
            "x{CONST}",
        ] {
            assert!(used(tree).is_strange, "{tree}");
        }
        assert!(!used("({CONST :consttype 23} {VAR :varno 1})").is_strange);
        assert!(!used("").is_strange);
    }
}
