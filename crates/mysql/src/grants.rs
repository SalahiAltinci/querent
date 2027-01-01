//! What a login may do. A read-only transaction of MySQL ends with every `create`, a procedure
//! can start one that writes, and many rights have nothing to do with transactions. So agents
//! only run statements with a login that can do nothing but read.

use querent_core::{Error, ErrorKind};

use crate::wire::{TextRow, Wire};

/// All that a login of agents may have. Whatever else there is, or will be, is refused.
const HARMLESS: [&str; 5] = [
    "USAGE",
    "SELECT",
    "SHOW VIEW",
    "SHOW DATABASES",
    // Shows the source of procedures and functions.
    "SHOW_ROUTINE",
];

/// One `grant` of privileges.
#[derive(Debug, PartialEq, Eq)]
pub struct Grant {
    /// In capitals, without the columns.
    pub privileges: Vec<String>,
    /// As the server writes it, for example `` `shop`.* ``.
    pub object: String,
}

impl Grant {
    /// The database and the table that it is for, without quotes. `None` instead of a name stands
    /// for `*`. Nothing for a grant on something else, such as a procedure.
    pub fn names(&self) -> Option<(Option<String>, Option<String>)> {
        fn part(text: &str) -> Option<(Option<String>, &str)> {
            if let Some(rest) = text.strip_prefix('*') {
                return Some((None, rest));
            }
            let rest = name(text)?;
            let quoted = &text[1..text.len() - rest.len() - 1];
            Some((Some(quoted.replace("``", "`")), rest))
        }
        let object = self.object.strip_prefix("TABLE ").unwrap_or(&self.object);
        let (schema, rest) = part(object)?;
        let (table, rest) = part(rest.strip_prefix('.')?)?;
        rest.is_empty().then_some((schema, table))
    }
}

/// The privileges of the signed-in user, as lines of `show grants`. With `all_roles` those of all
/// roles that it can switch on are among them, and afterwards they are on with MySQL. The lines
/// can hold hashes of passwords, so they never go into a message.
pub async fn load(wire: &mut Wire, all_roles: bool) -> Result<Vec<String>, Error> {
    if !wire.mariadb {
        if all_roles {
            wire.execute("set role all").await?;
        }
        return Ok(lines(wire.query("show grants").await?));
    }
    let mut all = lines(wire.query("show grants").await?);
    if all_roles {
        all.extend(mariadb_roles(wire).await?);
    }
    match wire.query("show grants for public").await {
        Ok(rows) => all.extend(lines(rows)),
        // Nothing was ever granted to everybody, or the server is too old to do that.
        Err(error) if matches!(error.code.as_deref(), Some("1141" | "1064")) => {}
        Err(error) => return Err(error),
    }
    Ok(all)
}

/// MariaDB has one role at a time, and `show grants` then also shows those that the role has.
async fn mariadb_roles(wire: &mut Wire) -> Result<Vec<String>, Error> {
    let quoted = |role: &str| format!("`{}`", role.replace('`', "``"));
    let before = lines(wire.query("select current_role()").await?);
    let mut all = Vec::new();
    let roles = "select role_name from information_schema.applicable_roles";
    for role in lines(wire.query(roles).await?) {
        if role.eq_ignore_ascii_case("public") {
            continue;
        }
        match wire.execute(&format!("set role {}", quoted(&role))).await {
            Ok(_) => all.extend(lines(wire.query("show grants").await?)),
            // A role of a role, which comes with the one that has it.
            Err(error) if error.code.as_deref() == Some("1959") => {}
            Err(error) => return Err(error),
        }
    }
    let back = before
        .first()
        .map_or_else(|| "none".to_owned(), |role| quoted(role));
    wire.execute(&format!("set role {back}")).await?;
    Ok(all)
}

fn lines(rows: Vec<TextRow>) -> Vec<String> {
    rows.into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .collect()
}

/// Splits at a text that is not inside of quotes or parentheses.
fn find(line: &str, wanted: &str) -> Option<usize> {
    let mut depth = 0u32;
    let mut quote = None;
    let mut escaped = false;
    for (at, c) in line.char_indices() {
        if let Some(open) = quote {
            if !escaped && c == open {
                quote = None;
            }
            escaped = !escaped && open == '\'' && c == '\\';
            continue;
        }
        match c {
            '`' | '\'' | '"' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && line[at..].starts_with(wanted) => return Some(at),
            _ => {}
        }
    }
    None
}

/// Takes a name in backticks, where two of them stand for one.
fn name(text: &str) -> Option<&str> {
    let mut rest = text.strip_prefix('`')?;
    loop {
        let (_, after) = rest.split_once('`')?;
        match after.strip_prefix('`') {
            Some(more) => rest = more,
            None => return Some(after),
        }
    }
}

/// `*.*`, `` `shop`.`orders` `` or `` PROCEDURE `shop`.`p` ``
fn is_object(text: &str) -> bool {
    let text = [
        "TABLE ",
        "FUNCTION ",
        "PROCEDURE ",
        "PACKAGE BODY ",
        "PACKAGE ",
    ]
    .iter()
    .find_map(|kind| text.strip_prefix(kind))
    .unwrap_or(text);
    let part = |text| match str::strip_prefix(text, "*") {
        Some(rest) => Some(rest),
        None => name(text),
    };
    part(text)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(part)
        == Some("")
}

/// `SELECT`, or ``SELECT (`a`, `b`)``, without the columns.
fn privilege(text: &str) -> Option<&str> {
    let (word, columns) = match text.split_once(" (") {
        Some((word, columns)) => (word, Some(columns)),
        None => (text, None),
    };
    if let Some(mut rest) = columns {
        loop {
            rest = name(rest)?;
            match rest.strip_prefix(", ") {
                Some(more) => rest = more,
                None if rest == ")" => break,
                None => return None,
            }
        }
    }
    let plain = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == ' ' || c == '_';
    (!word.is_empty() && word.chars().all(plain)).then_some(word)
}

/// ``GRANT `writer`@`%`,`reader` TO ...``
fn grants_roles(line: &str) -> bool {
    let Some(mut rest) = line.strip_prefix("GRANT ") else {
        return false;
    };
    loop {
        let Some(after) = name(rest) else {
            return false;
        };
        rest = match after.strip_prefix('@') {
            Some(host) => match name(host) {
                Some(after) => after,
                None => return false,
            },
            None => after,
        };
        match rest.strip_prefix(',') {
            Some(more) => rest = more.trim_start(),
            None => return rest.starts_with(" TO "),
        }
    }
}

/// Nothing for a line that isn't, in all its parts, a grant of privileges.
pub fn parse(line: &str) -> Option<Grant> {
    let rest = line.strip_prefix("GRANT ")?;
    let on = find(rest, " ON ")?;
    let (mut list, object) = (&rest[..on], &rest[on + 4..]);
    let object = &object[..find(object, " TO ")?];
    if !is_object(object) {
        return None;
    }
    let mut privileges = Vec::new();
    loop {
        let end = find(list, ", ").unwrap_or(list.len());
        privileges.push(privilege(&list[..end])?.to_owned());
        match list.get(end + 2..) {
            Some(rest) => list = rest,
            None => break,
        }
    }
    Some(Grant {
        privileges,
        object: object.to_owned(),
    })
}

/// Lines that give nothing: they take rights away, or name the role that is on at the start.
fn gives_nothing(line: &str) -> bool {
    line.starts_with("REVOKE ") || line.starts_with("SET DEFAULT ROLE ")
}

/// Why this login is too powerful for agents, if it is.
pub fn power(lines: &[String]) -> Option<String> {
    for line in lines {
        let grant = parse(line);
        let on = grant.as_ref().map(|grant| &*grant.object);
        if find(line, " WITH GRANT OPTION").is_some() {
            return Some(format!(
                "it may pass on rights on {}",
                on.unwrap_or("objects")
            ));
        }
        if find(line, " WITH ADMIN OPTION").is_some() {
            return Some("it may pass on a role".to_owned());
        }
        let Some(grant) = grant else {
            if grants_roles(line) || gives_nothing(line) {
                continue;
            }
            // The line can hold the hash of a password.
            return Some("Querent doesn't understand a line of `show grants`".to_owned());
        };
        let more: Vec<&str> = grant
            .privileges
            .iter()
            .map(String::as_str)
            .filter(|privilege| !HARMLESS.contains(privilege))
            .collect();
        if !more.is_empty() {
            let mut named = more.iter().take(4).copied().collect::<Vec<_>>().join(", ");
            if more.len() > 4 {
                named += &format!(" and {} more", more.len() - 4);
            }
            return Some(format!("it has {named} on {}", grant.object));
        }
    }
    None
}

pub fn too_powerful(user: &str, reason: &str, database: Option<&str>) -> Error {
    let object = database.map_or_else(
        || "`your_database`.*".to_owned(),
        |database| format!("`{}`.*", database.replace('`', "``")),
    );
    Error::new(
        ErrorKind::Profile,
        format!(
            "agents can't run statements with this login, because the database can't keep it \
             from changing things: {user}: {reason}"
        ),
    )
    .hint(format!(
        "Create a login that can only read, and name it in `agent-login` of the connection:\n\
         create user 'querent_agent'@'%' identified by '...';\n\
         grant select, show view on {object} to 'querent_agent'@'%';"
    ))
}

/// Which objects the catalog can't show, because the server hides them from this user.
pub fn hidden(lines: &[String]) -> Vec<String> {
    let has = |wanted: &[&str], everywhere: bool| {
        lines.iter().filter_map(|line| parse(line)).any(|grant| {
            (!everywhere || grant.object == "*.*")
                && grant.privileges.iter().any(|privilege| {
                    privilege == "ALL PRIVILEGES" || wanted.contains(&&**privilege)
                })
        })
    };
    let mut missing = Vec::new();
    if !has(&["TRIGGER"], false) {
        missing.push("triggers".to_owned());
    }
    let routines = has(&["SHOW_ROUTINE"], true)
        || has(&["SELECT"], true)
        || has(&["EXECUTE", "ALTER ROUTINE", "CREATE ROUTINE"], false);
    if !routines {
        missing.push("functions and procedures".to_owned());
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn power_of(line: &str) -> Option<String> {
        power(&[line.to_owned()])
    }

    #[test]
    fn only_rights_to_read_are_harmless() {
        for harmless in [
            "GRANT USAGE ON *.* TO `a`@`%`",
            "GRANT SELECT, SHOW DATABASES ON *.* TO `a`@`%` IDENTIFIED BY PASSWORD '*ON TO'",
            "GRANT SELECT (`a ON b`, `c,d`), SHOW VIEW ON `x`.`t` TO `a`@`%`",
            "GRANT SHOW_ROUTINE ON *.* TO `a`@`%`",
            "GRANT `writer`@`%` TO `a`@`%`",
            "GRANT `writer`@`%`,`other``s`@`%` TO `a`@`%`",
            "GRANT `writer` TO `a`@`%`",
            "GRANT SELECT ON TABLE `x`.`a``b` TO `a`@`%`",
            "REVOKE INSERT ON `mysql`.* FROM `a`@`%`",
            "SET DEFAULT ROLE `r` FOR `a`@`%`",
        ] {
            assert_eq!(power_of(harmless), None, "{harmless}");
        }
        for powerful in [
            "GRANT SELECT, INSERT ON `x`.* TO `a`@`%`",
            "GRANT ALL PRIVILEGES ON `x`.* TO `a`@`%`",
            "GRANT EXECUTE ON PROCEDURE `x`.`p` TO `a`@`%`",
            "GRANT FILE ON *.* TO `a`@`%`",
            "GRANT SYSTEM_VARIABLES_ADMIN ON *.* TO `a`@`%`",
            "GRANT SELECT (`a`), UPDATE (`b`) ON `x`.`t` TO `a`@`%`",
            "GRANT PROXY ON ``@`` TO `a`@`%` WITH GRANT OPTION",
            "GRANT SELECT ON `x`.* TO `a`@`%` WITH GRANT OPTION",
            "GRANT `r` TO `a`@`%` WITH ADMIN OPTION",
            // As a server with `ANSI_QUOTES` writes it.
            "GRANT SELECT (\"a(b\"), INSERT (\"x\") ON \"q\".\"g\" TO \"a\"@\"%\"",
            "GRANT SELECT ON \"q\".* TO \"a\"@\"%\"",
            "GRANT SELECT (`a`), INSERT ON `x`.`t` TO `a`@`%`",
            "GRANT SELECT ON `x`.`t` AND MORE TO `a`@`%`",
            "SOMETHING NEW",
        ] {
            assert!(power_of(powerful).is_some(), "{powerful}");
        }
    }
}
