//! Takes apart what says where a database is in one line: `postgres://user@host/db`, the
//! addresses of JDBC that DataGrip shows, the path of a SQLite file, or `host:port`.
//!
//! An address can hold a password, so no error here quotes any part of the text. Parameters that
//! Querent has no place for are named, never followed: many of them name files or classes.

use querent_core::{DatabaseKind, Secret, TlsMode};

/// What an address says. Everything that it doesn't say is `None`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Address {
    /// `None` for `host:port`, which doesn't say.
    pub kind: Option<DatabaseKind>,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// For SQLite the path of the file.
    pub database: Option<String>,
    pub user: Option<String>,
    pub password: Option<Secret>,
    pub tls: Option<TlsMode>,
    /// The old name of an Oracle database, instead of a service.
    pub sid: Option<String>,
    /// The names of the parameters that are left out.
    pub ignored: Vec<String>,
    /// The password was written with `%` codes, which were read as in a URL.
    pub is_decoded: bool,
}

/// The end of an error about an address that can only be typed in parts. The import says it
/// another way.
pub const BY_QUESTIONS: &str = "Type the host, the port and the name of the service at their \
                                questions";

const SPECIAL: &str = "the password seems to have characters such as `/`, `?`, `#` or `@`. In an \
                       address they are written as `%2F`, `%3F`, `%23` and `%40`, or type only \
                       the host, and the password at its question";

/// The text without the quotes around it, as it is often copied from a file of settings.
fn unquoted(text: &str) -> &str {
    let inside = ['"', '\'']
        .iter()
        .find_map(|quote| text.strip_prefix(*quote)?.strip_suffix(*quote));
    inside.unwrap_or(text)
}

/// Whether a text is meant as an address, not as the name of a host.
pub fn is_address(text: &str) -> bool {
    let text = unquoted(text.trim());
    let lower = text.to_ascii_lowercase();
    lower.contains("://")
        || lower.starts_with("jdbc:")
        || lower.starts_with("sqlite:")
        || host_and_port(text).is_some()
}

/// `db.example.com:5433` or `[::1]:5433`, which people type too.
fn host_and_port(text: &str) -> Option<(&str, &str)> {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest.split_once("]:")?;
            (host, port)
        }
        None => text
            .split_once(':')
            .filter(|(_, port)| !port.contains(':'))?,
    };
    let is_name = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
    let is_port = !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit());
    (!host.is_empty() && host.chars().all(is_name) && is_port).then_some((host, port))
}

/// The parameters whose values are no secrets.
const SHOWN: [&str; 8] = [
    "user",
    "sslmode",
    "ssl-mode",
    "ssl",
    "tls",
    "usessl",
    "requiressl",
    "verifyservercertificate",
];

/// Replaces what can be a password in a text with `***`. `None` when there is nothing to hide.
pub fn mask(text: &str) -> Option<String> {
    let mut masked = text.to_owned();
    if is_address(text) {
        mask_login(&mut masked);
        mask_parameters(&mut masked);
    } else if let Some((login, host)) = text.rsplit_once('@')
        // `user:password@host`, or `user/password@service` as for sqlplus.
        && let Some(at) = login.find([':', '/'])
        && at > 0
        && at + 1 < login.len()
    {
        masked = format!("{}***@{host}", &login[..=at]);
    }
    mask_named(&mut masked);
    (masked != text).then_some(masked)
}

/// The password in front of the host of an address.
fn mask_login(masked: &mut String) {
    let lower = masked.to_ascii_lowercase();
    // `jdbc:oracle:thin:user/password@...`
    if let Some(start) = lower.find("jdbc:oracle:thin:") {
        let start = start + "jdbc:oracle:thin:".len();
        if let Some(at) = masked[start..].rfind('@')
            && let Some(slash) = masked[start..start + at].find('/')
        {
            masked.replace_range(start + slash + 1..start + at, "***");
        }
    } else if let Some(start) = lower.find("://").map(|at| at + 3)
        && let Some(at) = masked[start..].rfind('@')
        && let Some(colon) = masked[start..start + at].find(':')
        // Not the `@` of a parameter behind an address without a user.
        && !masked[start..start + colon].contains(['/', '?'])
        && !is_in_a_parameter(&masked[start + colon + 1..start + at])
    {
        masked.replace_range(start + colon + 1..start + at, "***");
    }
}

/// The values of parameters that Querent doesn't know: any of them can be a secret.
fn mask_parameters(masked: &mut String) {
    let Some(start) = masked.find('?').map(|at| at + 1) else {
        return;
    };
    let hidden: Vec<String> = masked[start..]
        .split('&')
        .map(|item| match item.split_once('=') {
            Some((name, value)) if !value.is_empty() => {
                if SHOWN.contains(&name.to_ascii_lowercase().as_str()) {
                    item.to_owned()
                } else {
                    format!("{name}=***")
                }
            }
            _ => item.to_owned(),
        })
        .collect();
    masked.replace_range(start.., &hidden.join("&"));
}

/// `password=`, also with blanks around the `=`, as in the settings of a driver.
fn mask_named(masked: &mut String) {
    let lower = masked.to_ascii_lowercase();
    let secret = ["password", "passwd", "pwd"]
        .iter()
        .filter_map(|name| {
            let after = lower.find(name)? + name.len();
            let value = lower[after..].trim_start().strip_prefix('=')?.trim_start();
            Some(lower.len() - value.len())
        })
        .min();
    // All of the rest, because a password that isn't written right can hold anything.
    if let Some(at) = secret.filter(|at| *at < masked.len())
        && &masked[at..] != "***"
    {
        masked.replace_range(at.., "***");
    }
}

/// Whether what stands between a `:` and an `@` is a port, a path and the beginning of a
/// parameter, as in `db:5432/x?user=a@b`.
fn is_in_a_parameter(between: &str) -> bool {
    let Some(end) = between.find(['/', '?']) else {
        return false;
    };
    let parameter = between.rsplit(['?', '&']).next().unwrap_or_default();
    !between[..end].is_empty()
        && between[..end].bytes().all(|byte| byte.is_ascii_digit())
        && between.contains('?')
        && parameter.contains('=')
}

pub fn parse(text: &str) -> Result<Address, String> {
    let text = unquoted(text);
    if text.chars().any(char::is_control) {
        return Err("an address has no control characters in it".to_owned());
    }
    let lower = text.to_ascii_lowercase();
    // Only the path of a file has spaces.
    let is_file = lower.starts_with("sqlite:") || lower.starts_with("jdbc:sqlite:");
    if !is_file && text.contains(char::is_whitespace) {
        return Err("an address has no spaces in it. A space is written as `%20`".to_owned());
    }
    if lower.starts_with("jdbc:oracle:") {
        return oracle_jdbc(&text["jdbc:oracle:".len()..]);
    }
    let (text, is_jdbc) = match lower.strip_prefix("jdbc:") {
        Some(rest) => (&text[text.len() - rest.len()..], true),
        None => (text, false),
    };
    if let Some(at) = text.find(':')
        && text[..at].eq_ignore_ascii_case("sqlite")
    {
        return sqlite(&text[at + 1..]);
    }
    let Some((scheme, rest)) = text.split_once("://") else {
        if let Some((host, port)) = host_and_port(text)
            && !is_jdbc
        {
            return Ok(Address {
                host: Some(host.to_owned()),
                port: Some(port_of(port)?),
                ..Address::default()
            });
        }
        return Err(unknown(text));
    };
    let scheme = scheme.to_ascii_lowercase();
    // `postgresql+psycopg2://`, as programs in Python write it.
    let plain = scheme.split('+').next().unwrap_or_default();
    let kind = match plain {
        "postgres" | "postgresql" => DatabaseKind::Postgres,
        "mysql" | "mariadb" if scheme.ends_with("+srv") => return Err(unknown(&scheme)),
        "mysql" | "mariadb" => DatabaseKind::Mysql,
        "redis" | "rediss" => DatabaseKind::Redis,
        "oracle" => DatabaseKind::Oracle,
        _ => return Err(unknown(&scheme)),
    };
    let mut address = server(kind, rest, is_jdbc)?;
    if plain == "rediss" {
        address.tls = address.tls.max(Some(TlsMode::VerifyFull));
    }
    Ok(address)
}

/// Says which kind of database an address is for, without quoting anything that isn't known to
/// be harmless.
fn unknown(scheme: &str) -> String {
    let lower = scheme.to_ascii_lowercase();
    let known = [
        ("sqlserver", "SQL Server"),
        ("jtds", "SQL Server"),
        ("mongodb", "MongoDB"),
        ("clickhouse", "ClickHouse"),
        ("h2", "H2"),
        ("snowflake", "Snowflake"),
        ("redshift", "Redshift"),
        ("cassandra", "Cassandra"),
        ("bigquery", "BigQuery"),
        ("db2", "Db2"),
        ("derby", "Derby"),
        ("hsqldb", "HSQLDB"),
        ("duckdb", "DuckDB"),
        ("vertica", "Vertica"),
    ];
    match known.iter().find(|(start, _)| lower.starts_with(start)) {
        Some((_, name)) => format!("Querent has no driver for {name}"),
        None => "Querent doesn't know this kind of address. It knows postgres://, mysql://, \
                 redis://, rediss://, sqlite:/// and those of JDBC for PostgreSQL, MySQL, \
                 MariaDB, Oracle, Redis and SQLite"
            .to_owned(),
    }
}

fn port_of(port: &str) -> Result<u16, String> {
    match port.parse::<u16>() {
        Ok(port @ 1..) => Ok(port),
        _ => Err("the port is a number from 1 to 65535".to_owned()),
    }
}

/// `%40` for `@` and so on. A `%` that begins no code stays.
fn decode(text: &str) -> Result<String, String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = bytes
            .get(at + 1..at + 3)
            .filter(|_| bytes[at] == b'%')
            .filter(|code| code.iter().all(u8::is_ascii_hexdigit))
            .and_then(|code| std::str::from_utf8(code).ok())
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        match code {
            Some(code) => {
                decoded.push(code);
                at += 3;
            }
            None => {
                decoded.push(bytes[at]);
                at += 1;
            }
        }
    }
    let text = String::from_utf8(decoded).map_err(|_| "a `%` code gives no UTF-8 text")?;
    if text.chars().any(char::is_control) {
        return Err("a `%` code gives a control character".to_owned());
    }
    Ok(text)
}

/// What follows `://` for a database on a server.
fn server(kind: DatabaseKind, rest: &str, is_jdbc: bool) -> Result<Address, String> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(end);
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (login, host) = match authority.rsplit_once('@') {
        Some((login, host)) => (Some(login), host),
        None => (None, authority),
    };
    // An `@` further on would be the end of a password that broke the address apart. What is in
    // front of it must not be shown as a port or a database.
    // Only the two parameters that are about signing in have a place for one.
    let strays = |item: &str| {
        let name = item
            .split_once('=')
            .map(|(name, _)| name.to_ascii_lowercase());
        !matches!(name.as_deref(), Some("user" | "password"))
    };
    if path.contains('@')
        || fragment.contains('@')
        || query
            .split('&')
            .any(|item| item.contains('@') && strays(item))
    {
        return Err(SPECIAL.to_owned());
    }
    let mut address = Address {
        kind: Some(kind),
        ..Address::default()
    };
    if let Some(login) = login {
        let (user, password) = match login.split_once(':') {
            Some((user, password)) => (user, Some(password)),
            None => (login, None),
        };
        address.user = Some(decode(user)?).filter(|user| !user.is_empty());
        if let Some(password) = password.filter(|password| !password.is_empty()) {
            let decoded = decode(password)?;
            address.is_decoded = decoded != password;
            address.password = Some(Secret::new(decoded));
        }
    }
    if host.contains(',') {
        return Err("Querent connects to one server, and this address names several".to_owned());
    }
    if host.contains(['(', ')', '=', '%']) {
        return Err("the host in this address is not a name or an address".to_owned());
    }
    let (host, port) = match host.strip_prefix('[') {
        Some(rest) => {
            let (host, port) = rest.split_once(']').ok_or("a `[` has no `]`")?;
            match port.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None if port.is_empty() => (host, None),
                None => return Err("after `]` comes `:` and the port".to_owned()),
            }
        }
        None => match host.split_once(':') {
            Some((_, port)) if port.contains(':') => {
                return Err("an address of IPv6 needs brackets, as in [::1]".to_owned());
            }
            Some((host, port)) => (host, Some(port)),
            None => (host, None),
        },
    };
    if host.is_empty() {
        return Err("the address names no host".to_owned());
    }
    address.host = Some(host.to_owned());
    address.port = port
        .filter(|port| !port.is_empty())
        .map(port_of)
        .transpose()
        // A password with an `@` or `/` that isn't written as a code ends up here.
        .map_err(|error| format!("{error}. If it is a part of the password: {SPECIAL}"))?;
    let path = path.trim_matches('/');
    if path.contains('/') {
        return Err("the address has a `/` in the name of the database".to_owned());
    }
    if !path.is_empty() {
        let database = decode(path)?;
        if kind == DatabaseKind::Redis && database.parse::<u32>().is_err() {
            return Err("a Redis database is a number, such as `/0`".to_owned());
        }
        address.database = Some(database);
    }
    parameters(&mut address, query, is_jdbc)?;
    Ok(address)
}

fn parameters(address: &mut Address, query: &str, is_jdbc: bool) -> Result<(), String> {
    // A password with an `&` that isn't written as a code goes on as if it were more parameters.
    // So what has no `=`, and what follows the password, is not named.
    let mut is_behind_password = false;
    for item in query.split('&').filter(|item| !item.is_empty()) {
        let (name, value) = item.split_once('=').unwrap_or((item, ""));
        let has_value = item.contains('=');
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "user" => address.user = Some(decode(value)?).filter(|user| !user.is_empty()),
            "password" => {
                let decoded = decode(value)?;
                address.is_decoded |= decoded != value;
                address.password = (!value.is_empty()).then(|| Secret::new(decoded));
                is_behind_password = true;
            }
            _ => match tls_of(address.kind, &lower, value, is_jdbc) {
                // The strictest of several, so that a mistake is never the lax one.
                Some(tls) => address.tls = address.tls.max(Some(tls)),
                None => {
                    let shown = match () {
                        () if is_behind_password => "what follows the password",
                        () if !has_value => "one without a value",
                        () => plain_name(name),
                    };
                    if !address.ignored.iter().any(|other| other == shown) {
                        address.ignored.push(shown.to_owned());
                    }
                }
            },
        }
    }
    Ok(())
}

/// The name of a parameter from a stranger is shown, so it must look like one.
pub fn plain_name(name: &str) -> &str {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if name.len() <= 40 && name.chars().all(is_plain) {
        name
    } else {
        "one with an odd name"
    }
}

/// The mode that a parameter of a driver asks for, if it is one for TLS.
pub fn tls_of(
    kind: Option<DatabaseKind>,
    name: &str,
    value: &str,
    is_jdbc: bool,
) -> Option<TlsMode> {
    let value = value.to_ascii_lowercase().replace('_', "-");
    let is_on = value == "true";
    let name = name.to_ascii_lowercase();
    match (kind?, name.as_str()) {
        (DatabaseKind::Postgres, "sslmode") => match value.as_str() {
            "disable" => Some(TlsMode::Disable),
            "allow" | "prefer" => Some(TlsMode::Prefer),
            "require" => Some(TlsMode::Require),
            "verify-ca" => Some(TlsMode::VerifyCa),
            "verify-full" => Some(TlsMode::VerifyFull),
            _ => None,
        },
        // JDBC checks the certificate then, and libpq doesn't.
        (DatabaseKind::Postgres, "ssl") if is_on && is_jdbc => Some(TlsMode::VerifyFull),
        (DatabaseKind::Postgres, "ssl") if is_on => Some(TlsMode::Require),
        (DatabaseKind::Mysql, "sslmode" | "ssl-mode") => match value.as_str() {
            "disable" | "disabled" => Some(TlsMode::Disable),
            "preferred" | "prefer" => Some(TlsMode::Prefer),
            "required" | "require" | "trust" => Some(TlsMode::Require),
            "verify-ca" => Some(TlsMode::VerifyCa),
            "verify-identity" | "verify-full" => Some(TlsMode::VerifyFull),
            _ => None,
        },
        (DatabaseKind::Mysql, "usessl" | "requiressl") if is_on => Some(TlsMode::Require),
        (DatabaseKind::Mysql, "verifyservercertificate") if is_on => Some(TlsMode::VerifyCa),
        (DatabaseKind::Mysql, "usessl") if value == "false" => Some(TlsMode::Disable),
        (DatabaseKind::Redis, "ssl" | "tls") if is_on => Some(TlsMode::VerifyFull),
        _ => None,
    }
}

/// What follows `jdbc:oracle:`.
fn oracle_jdbc(rest: &str) -> Result<Address, String> {
    let lower = rest.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("thin:")
        .map(|left| &rest[rest.len() - left.len()..])
    else {
        return Err(
            "only addresses of the thin driver of Oracle can be read, as jdbc:oracle:thin:@..."
                .to_owned(),
        );
    };
    // At the last `@`, because a password can have a `?`.
    let Some((login, place)) = rest.rsplit_once('@') else {
        return Err("an address of Oracle has an `@` in front of the host".to_owned());
    };
    let (place, query) = place.split_once('?').unwrap_or((place, ""));
    let mut address = Address {
        kind: Some(DatabaseKind::Oracle),
        ..Address::default()
    };
    if let Some((user, password)) = login.split_once('/') {
        address.user = Some(user.to_owned()).filter(|user| !user.is_empty());
        address.password = (!password.is_empty()).then(|| Secret::new(password.to_owned()));
    } else if !login.is_empty() {
        address.user = Some(login.to_owned());
    }
    if place.starts_with('(') {
        return Err(format!(
            "a connect descriptor, with all its parentheses, can't be read. {BY_QUESTIONS}"
        ));
    }
    let lower = place.to_ascii_lowercase();
    let (place, has_slashes) = if lower.starts_with("tcps://") {
        address.tls = Some(TlsMode::VerifyFull);
        (&place["tcps://".len()..], true)
    } else if lower.starts_with("tcp://") {
        (&place["tcp://".len()..], true)
    } else {
        match place.strip_prefix("//") {
            Some(place) => (place, true),
            None => (place, false),
        }
    };
    let (server, service) = match place.split_once('/') {
        Some((server, service)) => (server, Some(service)),
        None => (place, None),
    };
    let (host, rest) = match server.strip_prefix('[') {
        Some(rest) => {
            let (host, rest) = rest.split_once(']').ok_or("a `[` has no `]`")?;
            (host, rest.strip_prefix(':').unwrap_or(rest))
        }
        None => server.split_once(':').unwrap_or((server, "")),
    };
    // `host:1521:SID`
    let (port, sid) = match rest.split_once(':') {
        Some((port, sid)) => (port, Some(sid)),
        None => (rest, None),
    };
    if port.is_empty() && service.is_none() && !has_slashes {
        return Err(format!(
            "this is a name from the file `tnsnames.ora`, which Querent doesn't read. \
             {BY_QUESTIONS}"
        ));
    }
    if host.is_empty() {
        return Err("the address names no host".to_owned());
    }
    if host.contains([',', '(', ')', '=', '%']) {
        return Err("the host in this address is not a name or an address".to_owned());
    }
    address.host = Some(host.to_owned());
    address.port = Some(port)
        .filter(|port| !port.is_empty())
        .map(port_of)
        .transpose()?;
    // `service:dedicated/instance`: only the service has a place.
    address.database = service
        .map(|service| service.split([':', '/']).next().unwrap_or_default())
        .filter(|service| !service.is_empty())
        .map(ToOwned::to_owned);
    address.sid = sid.filter(|sid| !sid.is_empty()).map(ToOwned::to_owned);
    parameters(&mut address, query, true)?;
    Ok(address)
}

/// What follows `sqlite:`.
fn sqlite(rest: &str) -> Result<Address, String> {
    let (rest, is_url) = match rest.strip_prefix("file:") {
        Some(rest) => (rest, true),
        None => (rest, rest.starts_with("//")),
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = match path.strip_prefix("//") {
        // `sqlite:////tmp/a.db` is how some programs write an absolute path.
        Some(path) if path.starts_with('/') => format!("/{}", path.trim_start_matches('/')),
        Some(path) => path.to_owned(),
        None => path.to_owned(),
    };
    let path = if is_url { decode(&path)? } else { path };
    let in_memory = query.split('&').any(|item| item == "mode=memory");
    if path.is_empty() || path == ":memory:" || path.starts_with(":resource:") || in_memory {
        return Err("a database in memory or inside of a program has no file to open".to_owned());
    }
    let mut chars = path.chars();
    if chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.next() == Some(':') {
        return Err("this is a path on Windows".to_owned());
    }
    let mut address = Address {
        kind: Some(DatabaseKind::Sqlite),
        database: Some(path),
        ..Address::default()
    };
    parameters(&mut address, query, true)?;
    Ok(address)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// `kind host port database user password tls`, `-` for what an address doesn't say.
    fn read(text: &str) -> String {
        let address = match parse(text) {
            Ok(address) => address,
            Err(problem) => return problem,
        };
        let or = |value: Option<String>| value.unwrap_or_else(|| "-".to_owned());
        [
            or(address.kind.map(|kind| kind.to_string())),
            or(address.host),
            or(address.port.map(|port| port.to_string())),
            or(address
                .database
                .or(address.sid.map(|sid| format!("sid:{sid}")))),
            or(address.user),
            or(address
                .password
                .map(|password| password.expose().to_owned())),
            or(address.tls.map(|tls| format!("{tls:?}"))),
        ]
        .join(" ")
    }

    #[test]
    fn every_form_is_understood() {
        for (text, expected) in [
            (
                "postgres://app@db.example.com:5433/shop",
                "postgres db.example.com 5433 shop app - -",
            ),
            ("postgresql://db/shop", "postgres db - shop - - -"),
            ("POSTGRES://db", "postgres db - - - - -"),
            (
                "postgres://app:p%40ss%2F@db/x",
                "postgres db - x app p@ss/ -",
            ),
            ("postgres://app:100%@db/x", "postgres db - x app 100% -"),
            ("postgres://app:a@b@db/x", "postgres db - x app a@b -"),
            ("postgres://[::1]:5432/x", "postgres ::1 5432 x - - -"),
            (
                "postgres://db/x?sslmode=verify-full",
                "postgres db - x - - VerifyFull",
            ),
            (
                "postgres://db/x?sslmode=disable&ssl=true",
                "postgres db - x - - Require",
            ),
            (
                "postgres://db/x?user=a@b&password=c@d",
                "postgres db - x a@b c@d -",
            ),
            ("postgresql+psycopg2://db/x", "postgres db - x - - -"),
            (
                "jdbc:postgresql://localhost:5432/shop",
                "postgres localhost 5432 shop - - -",
            ),
            (
                "jdbc:postgresql://db/x?ssl=true",
                "postgres db - x - - VerifyFull",
            ),
            (
                "mysql://root@db:3307/shop?ssl-mode=REQUIRED",
                "mysql db 3307 shop root - Require",
            ),
            ("jdbc:mysql://db:3306", "mysql db 3306 - - - -"),
            ("jdbc:mysql://db/x?useSSL=false", "mysql db - x - - Disable"),
            (
                "jdbc:mariadb://db/x?sslMode=verify-full",
                "mysql db - x - - VerifyFull",
            ),
            (
                "redis://:secret@cache:6380/2",
                "redis cache 6380 2 - secret -",
            ),
            ("rediss://cache", "redis cache - - - - VerifyFull"),
            ("jdbc:redis://cache:6379/0", "redis cache 6379 0 - - -"),
            ("oracle://app@db:1521/ORCL", "oracle db 1521 ORCL app - -"),
            (
                "jdbc:oracle:thin:@localhost:1521:XE",
                "oracle localhost 1521 sid:XE - - -",
            ),
            (
                "jdbc:oracle:thin:@//db:1521/XEPDB1",
                "oracle db 1521 XEPDB1 - - -",
            ),
            (
                "jdbc:oracle:thin:@db:1521/orcl:dedicated",
                "oracle db 1521 orcl - - -",
            ),
            ("jdbc:oracle:thin:@db/orcl", "oracle db - orcl - - -"),
            (
                "jdbc:oracle:thin:@tcps://db:2484/s",
                "oracle db 2484 s - - VerifyFull",
            ),
            (
                "jdbc:oracle:thin:scott/ti@er@//db/s",
                "oracle db - s scott ti@er -",
            ),
            ("sqlite:///tmp/a.db", "sqlite - - /tmp/a.db - - -"),
            ("sqlite:////tmp/a.db", "sqlite - - /tmp/a.db - - -"),
            (
                "jdbc:sqlite:/tmp/a%20b.db",
                "sqlite - - /tmp/a%20b.db - - -",
            ),
            (
                "jdbc:sqlite:data/a.db?journal_mode=WAL",
                "sqlite - - data/a.db - - -",
            ),
            (
                "jdbc:sqlite:file:/tmp/a%20b.db",
                "sqlite - - /tmp/a b.db - - -",
            ),
            (
                "jdbc:sqlite:/tmp/My Project/a.db",
                "sqlite - - /tmp/My Project/a.db - - -",
            ),
            ("db.example.com:5433", "- db.example.com 5433 - - - -"),
            ("\"postgres://app@db/x\"", "postgres db - x app - -"),
            ("'jdbc:sqlite:/tmp/a.db'", "sqlite - - /tmp/a.db - - -"),
            ("[::1]:5433", "- ::1 5433 - - - -"),
        ] {
            assert_eq!(read(text), expected, "{text}");
        }
    }

    #[test]
    fn what_cannot_be_taken_over_says_why() {
        for (text, expected) in [
            ("jdbc:sqlserver://db:1433", "no driver for SQL Server"),
            ("mongodb://db", "no driver for MongoDB"),
            ("ftp://db", "doesn't know this kind"),
            ("jdbc:mysql:loadbalance://a,b/x", "doesn't know this kind"),
            ("jdbc:mysql://a:3306,b:3306/x", "one server"),
            ("jdbc:oracle:oci:@db", "thin driver"),
            (
                "jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(HOST=a)))",
                "connect descriptor",
            ),
            ("jdbc:oracle:thin:@PROD", "tnsnames"),
            ("jdbc:sqlite::memory:", "no file"),
            ("jdbc:sqlite:C:\\a.db", "Windows"),
            ("postgres:///shop", "no host"),
            ("postgres://db:0/x", "from 1 to 65535"),
            ("redis://cache/shop", "is a number"),
            ("postgres://db/a/b", "`/` in the name"),
            ("postgres://db/x y", "no spaces"),
            ("postgres://u@::1/db", "needs brackets"),
        ] {
            let problem = read(text);
            assert!(problem.contains(expected), "{text}: {problem}");
        }
    }

    #[test]
    fn a_password_that_breaks_the_address_is_never_shown() {
        for text in [
            "postgres://app:hunter/2@db/shop",
            "postgres://app:hunter?2@db/shop",
            "postgres://app:hunter#2@db/shop",
            "postgres://app:12/hunter@db/shop",
            "postgres://app:12?hunter@db/shop",
            "postgres://app:hunter@db:hunter/shop",
            "jdbc:oracle:thin:app/hunter@(DESCRIPTION=x)",
            "jdbc:oracle:thin:app/hunter?x@(DESCRIPTION=x)",
            "postgres://app:1?hunter=2@db/shop",
            "mysql://db/shop?password=hunter%00",
        ] {
            let problem = read(text);
            assert!(!problem.contains("hunter"), "{text}: {problem}");
        }
    }

    #[test]
    fn parameters_that_name_files_or_classes_are_left_out_by_name() {
        let address = parse(
            "jdbc:postgresql://db/x?sslrootcert=/etc/evil&socketFactory=a.B&options=-c%20x\
             &sslfactory=y&%1b[2J=1",
        )
        .unwrap();
        assert_eq!(
            address.ignored,
            [
                "sslrootcert",
                "socketFactory",
                "options",
                "sslfactory",
                "one with an odd name"
            ]
        );
        assert_eq!(address.tls, None);
    }

    proptest! {
        #[test]
        fn no_text_makes_the_parser_fail_badly(text in "(jdbc:)?(oracle:thin:|sqlite:|postgres://|mysql://|redis://)?[ -~é€🙂\\t]{0,60}") {
            let _ = parse(&text);
            let _ = mask(&text);
            let _ = is_address(&text);
        }

        /// Whatever a password is made of, no part of it is shown as something else.
        #[test]
        fn no_part_of_a_password_is_taken_for_another_value(
            before in "[a-z/?#@:%&=.]{0,6}",
            after in "[a-z/?#@:%&=.]{0,6}",
        ) {
            // A canary in the middle of it.
            let password = format!("{before}Zq9{after}");
            // With these, a password reads like a port and a parameter for the user.
            prop_assume!(!password.to_ascii_lowercase().contains("user="));
            prop_assume!(!password.to_ascii_lowercase().contains("password="));
            for text in [
                format!("postgres://app:{password}@db.example.com/shop"),
                format!("jdbc:oracle:thin:app/{password}@//db.example.com/shop"),
            ] {
                match parse(&text) {
                    Ok(address) => {
                        let shown = [address.host, address.database, address.user, address.sid];
                        let shown = shown.into_iter().flatten().chain(address.ignored);
                        for value in shown {
                            prop_assert!(!value.contains("Zq9"), "{text}: {value}");
                        }
                    }
                    Err(problem) => prop_assert!(!problem.contains("Zq9"), "{text}: {problem}"),
                }
                if let Some(masked) = mask(&text) {
                    prop_assert!(!masked.contains("Zq9"), "{text}: {masked}");
                }
            }
        }
    }

    #[test]
    fn what_could_be_a_part_of_a_password_is_not_named() {
        let ignored = |address| parse(address).unwrap().ignored;
        let found = ignored("postgres://db/x?password=a&Zq9&Zq9x=1&user=b&Zq9y");
        assert_eq!(found, ["what follows the password"]);
        let found = ignored("postgres://db/x?Zq9&sslfactory=y");
        assert_eq!(found, ["one without a value", "sslfactory"]);
    }

    #[test]
    fn a_password_is_masked_wherever_it_stands() {
        for (text, masked) in [
            ("postgres://app:hunter2@db/x", "postgres://app:***@db/x"),
            ("postgres://app:a@b:c@db/x", "postgres://app:***@db/x"),
            ("postgres://app:hun/ter2@db/x", "postgres://app:***@db/x"),
            (
                "jdbc:mysql://db/x?user=a&password=h&b",
                "jdbc:mysql://db/x?user=a&password=***",
            ),
            (
                "jdbc:oracle:thin:a/hunter2@//db/s",
                "jdbc:oracle:thin:a/***@//db/s",
            ),
            ("redis://:hunter2@cache", "redis://:***@cache"),
            ("\"redis://:hunter2@cache\"", "\"redis://:***@cache\""),
            ("app/hunter2@db/s", "app/***@db/s"),
            ("app:hunter2@db", "app:***@db"),
            (
                "postgres://db/s?user=a&pass=hunter2",
                "postgres://db/s?user=a&pass=***",
            ),
            (
                "host=db user=a password = hunter2",
                "host=db user=a password = ***",
            ),
        ] {
            assert_eq!(mask(text).as_deref(), Some(masked));
        }
        assert_eq!(mask("app:hunter2@db").as_deref(), Some("app:***@db"));
        for text in [
            "postgres://app@db/x",
            "postgres://db:5432/x?user=a@b",
            "db:5432",
            "app@db",
            "me@jump:2222",
        ] {
            assert_eq!(mask(text), None, "{text}");
        }
    }
}
