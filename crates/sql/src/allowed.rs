//! Values that a column certainly refuses, because it says itself which ones it takes: an enum, or a
//! check such as `status in ('new', 'paid')`. Whatever isn't written in one of these simple ways is
//! left to the database.

use querent_core::catalog::{Relation, RelationColumn, TypeKind};

use crate::{
    Dialect, Index,
    literal::{Class, class},
};

/// More would be no help in a message.
const MOST_SHOWN: usize = 8;

/// Why this column can't have the value, if that is certain. It may miss something, but never refuses
/// what the database takes. So it leaves to the database:
///
/// - letters outside of ASCII, in the value or in the list: MySQL gives the text of a check back
///   garbled, and takes `e` for `é` in many collations
/// - checks of columns that aren't texts, because `01` can be the number that `'1'` means
/// - checks of SQLite, which has a setting that ignores them
pub(crate) fn not_allowed(
    index: &Index,
    relation: &Relation,
    column: &RelationColumn,
    value: &str,
) -> Option<String> {
    let values = enum_values(index, &column.type_name).or_else(|| {
        let is_text = matches!(
            class(index, &column.type_name),
            Class::Text | Class::National
        );
        // A trigger can make something else of it before.
        let is_certain =
            is_text && relation.triggers.is_empty() && index.dialect != Dialect::Sqlite;
        let checks = relation.checks.iter().filter(|_| is_certain);
        let mut lists = checks
            .filter_map(|check| values_of_check(&check.expression, &column.name, index.dialect));
        lists.next()
    })?;
    // Not all databases mind capitals or blanks at the end. Only what is wrong in any case counts.
    let same = |text: &str| text.trim_end().to_lowercase();
    // MySQL also takes the number of a value.
    let is_number = index.dialect == Dialect::Mysql && value.trim().parse::<f64>().is_ok();
    let is_plain = value.is_ascii() && values.iter().all(|one| one.is_ascii());
    if !is_plain
        || is_number
        || value.is_empty()
        || values.iter().any(|one| same(one) == same(value))
    {
        return None;
    }
    let shown: Vec<String> = values
        .iter()
        .take(MOST_SHOWN)
        .map(|one| format!("`{one}`"))
        .collect();
    let more = if values.len() > MOST_SHOWN {
        ", …"
    } else {
        ""
    };
    let short: String = value.chars().take(40).collect();
    let dots = if short.len() < value.len() { "…" } else { "" };
    Some(format!(
        "`{}` can't be `{short}{dots}`, only {}{more}",
        column.name,
        shown.join(", ")
    ))
}

fn enum_values(index: &Index, type_name: &str) -> Option<Vec<String>> {
    match index.dialect {
        Dialect::Mysql => {
            let rest = type_name.trim().strip_prefix("enum(")?.strip_suffix(')')?;
            texts(rest, Dialect::Mysql)
        }
        Dialect::Postgres => {
            let schemas = index.catalog().schemas.iter();
            let mut same = schemas.flat_map(|schema| {
                let types = schema.types.iter();
                types.filter(|found| {
                    let own = index.dialect.written(&found.name);
                    found.kind == TypeKind::Enum
                        && (type_name == own
                            || type_name
                                == format!("{}.{own}", index.dialect.written(&schema.name)))
                })
            });
            let found = same.next()?;
            // Two schemas can have a type of this name.
            same.next().is_none().then(|| found.values.clone())
        }
        Dialect::Sqlite | Dialect::Oracle => None,
    }
}

/// The texts of `status in ('new', 'paid')`, in the ways in which the databases write it back.
fn values_of_check(expression: &str, column: &str, dialect: Dialect) -> Option<Vec<String>> {
    if expression.contains('\\') && dialect != Dialect::Mysql {
        // Where one means what isn't certain in each of them.
        return None;
    }
    let mut rest = without_parentheses(expression.trim());
    if dialect == Dialect::Postgres
        && let Some(inner) = rest.strip_prefix("CHECK ")
    {
        rest = without_parentheses(inner.trim());
    }
    // `status`, `"status"` or `(status)::text`.
    let end = rest.find([' ', '='])?;
    let (name, rest) = rest.split_at(end);
    let name = name.split("::").next()?;
    let name = without_parentheses(name).trim_matches(['"', '`']);
    if !name.eq_ignore_ascii_case(column) {
        return None;
    }
    let rest = rest.trim_start();
    let lower = rest.to_ascii_lowercase();
    let list = if lower.starts_with("in (") || lower.starts_with("in(") {
        let list = &rest[rest.find('(')? + 1..];
        list.strip_suffix(')')?
    } else {
        // `= ANY (ARRAY['new'::text, 'paid'::text])`, also with `(ARRAY[...])::text[]`.
        let list = rest.strip_prefix("= ANY (")?.strip_suffix(')')?;
        let list = list.strip_suffix("::text[]").unwrap_or(list);
        without_parentheses(list)
            .strip_prefix("ARRAY[")?
            .strip_suffix(']')?
    };
    texts(list, dialect)
}

/// Takes parentheses away that are around the whole.
fn without_parentheses(mut text: &str) -> &str {
    'again: while let Some(inner) = text
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'))
    {
        let (mut depth, mut in_text) = (0, false);
        let mut chars = inner.chars();
        while let Some(char) = chars.next() {
            match char {
                '\\' => {
                    chars.next();
                }
                '\'' => in_text = !in_text,
                '(' if !in_text => depth += 1,
                ')' if !in_text => depth -= 1,
                _ => {}
            }
            if depth < 0 {
                // `(a) or (b)`
                break 'again;
            }
        }
        text = inner.trim();
    }
    text
}

/// The texts of a list, if there is nothing else in it: `'a', 'it''s'::text, _utf8mb4'b'`.
fn texts(list: &str, dialect: Dialect) -> Option<Vec<String>> {
    let mut values = Vec::new();
    let mut rest = list.trim();
    loop {
        if dialect == Dialect::Mysql && rest.starts_with('_') {
            rest = &rest[rest.find('\'')?..];
        }
        rest = rest.strip_prefix('\'')?;
        let mut value = String::new();
        loop {
            let end = rest.find(['\'', '\\'])?;
            value.push_str(&rest[..end]);
            // Only MySQL has any, and writes `it\'s`.
            if let Some(after) = rest[end..].strip_prefix('\\') {
                let char = after.chars().next().filter(|char| "'\\".contains(*char))?;
                value.push(char);
                rest = &after[1..];
                continue;
            }
            rest = &rest[end + 1..];
            match rest.strip_prefix('\'') {
                Some(after) => {
                    value.push('\'');
                    rest = after;
                }
                None => break,
            }
        }
        values.push(value);
        // `::character varying`
        if let Some(cast) = rest.strip_prefix("::") {
            let end = cast.find(',').unwrap_or(cast.len());
            let is_plain = |c: char| c.is_ascii_alphanumeric() || " _.\"".contains(c);
            if !cast[..end].chars().all(is_plain) {
                return None;
            }
            rest = &cast[end..];
        }
        rest = rest.trim_start();
        if rest.is_empty() {
            return Some(values);
        }
        rest = rest.strip_prefix(',')?.trim_start();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_list_of_texts_is_understood() {
        use Dialect::{Mysql, Oracle, Postgres, Sqlite};
        for (dialect, expression) in [
            (
                Postgres,
                "(status = ANY (ARRAY['new'::text, 'it''s'::text]))",
            ),
            (
                Postgres,
                "CHECK (((status)::text = ANY ((ARRAY['new'::character varying, 'it''s'::character varying])::text[])))",
            ),
            (Mysql, "(`status` in (_utf8mb4'new',_utf8mb4'it''s'))"),
            (Mysql, r"(`status` in (_utf8mb4'new',_utf8mb4'it\'s'))"),
            (Mysql, "`status` in ('new','it''s')"),
            (Sqlite, "status IN ('new', 'it''s')"),
            (Oracle, "\"STATUS\" in ('new', 'it''s')"),
            (Oracle, "status in('new','it''s')"),
        ] {
            let values = values_of_check(expression, "status", dialect);
            assert_eq!(
                values.as_deref(),
                Some(&["new".to_owned(), "it's".to_owned()][..]),
                "{expression}"
            );
        }
        for expression in [
            "status in ('new', upper('a'))",
            "status in ('new') or price > 0",
            "(status in ('new')) or (status in ('old'))",
            "status not in ('new')",
            "other in ('new')",
            "lower(status) in ('new')",
            "status in (select name from states)",
            "status in (1, 2)",
            "status = 'new'",
            r"status in ('new\', 'old')",
            "status in ('new') not enforced",
            "",
        ] {
            assert_eq!(
                values_of_check(expression, "status", Sqlite),
                None,
                "{expression}"
            );
        }
    }
}
