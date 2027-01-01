//! Recognizes statements that could hold a password, so that nobody writes them into a history.
//!
//! A list of the statements that set one would never be complete. So this is a wide net: a word for a
//! secret anywhere in the text, also in a comment or inside of another text, together with a value.
//! It catches many statements that hold none, which costs an entry in the history. It is a help and
//! no promise: a password that nothing around it calls one goes through.

use querent_core::DatabaseKind;

use crate::{
    Dialect,
    token::{Kind, Lexer},
};

/// Parts of a word, see [`parts`]. An `s` behind them counts too. `auth` and `wallet` count only
/// where [`is_secret`] says so. Without accents, see [`plain`].
const WORDS: &str = "pass password passwd passphrase passcode pwd pw pswd psw secret token credential \
    authentication authorization bearer encrypt decrypt hmac crypt otp jwt \
    apikey privatekey accesskey accountkey \
    requirepass masterauth authtoken sshpass \
    userpass dbpass adminpass rootpass loginpass \
    userpwd dbpwd adminpwd rootpwd loginpwd \
    userpw dbpw adminpw rootpw loginpw \
    sifre parola senha motdepasse mdp";

/// These say enough inside of a longer word too, such as `sslpassword` or `Benutzerkennwort`.
const WITHIN: [&str; 7] = [
    "password",
    "passwd",
    "passphrase",
    "credential",
    "passwort",
    "kennwort",
    "contrasena",
];

/// Two parts, one behind the other. `auth` alone says too little: each project with Django has a
/// table `auth_user`, and each one with Supabase a schema `auth`.
const PAIRS: [(&str, &str); 16] = [
    ("api", "key"),
    ("private", "key"),
    ("access", "key"),
    ("encryption", "key"),
    ("signing", "key"),
    ("master", "key"),
    ("ssh", "key"),
    ("storage", "key"),
    ("consumer", "key"),
    ("account", "key"),
    ("de", "passe"),
    ("auth", "key"),
    ("auth", "string"),
    ("auth", "code"),
    ("auth", "salt"),
    ("acl", "setuser"),
];

/// Two parts of a name that counts or limits tokens, such as those of a language model, and holds
/// none. `used_tokens` and `cached_tokens` aren't here, because they can be a list of real ones.
const COUNTS: [(&str, &str); 16] = [
    ("tokens", "used"),
    ("tokens", "per"),
    ("tokens", "count"),
    ("tokens", "remaining"),
    ("token", "count"),
    ("token", "usage"),
    ("token", "limit"),
    ("token", "lifespan"),
    ("max", "tokens"),
    ("min", "tokens"),
    ("total", "tokens"),
    ("num", "tokens"),
    ("prompt", "tokens"),
    ("completion", "tokens"),
    ("input", "tokens"),
    ("output", "tokens"),
];

/// Whole words that are followed by the key of an encrypted file in SQLite.
const FILE_KEYS: &str = "key rekey hexkey hexrekey textkey textrekey sqlite3_key sqlite3_rekey";

/// Whether a statement could hold a password: it has a word for one, and a value. That is any text or
/// number, or a word right behind it, as in `password hunter2`.
pub fn holds_password(statement: &str, kind: DatabaseKind) -> bool {
    let plain = plain(&without_escapes(statement));
    let words = words(&plain);
    let dialect = Dialect::of(kind);
    // Oracle takes a bare word there, and a comment can stand in between.
    let identified = words.iter().position(|word| word.lower == "identified");
    if identified.is_some_and(|at| {
        words[at..words.len() - 1]
            .iter()
            .any(|word| word.lower == "by")
    }) {
        return true;
    }
    let is_about_keys = dialect == Some(Dialect::Sqlite)
        && words.iter().any(|word| {
            ["pragma", "attach", "sqlite3_key", "sqlite3_rekey"].contains(&&*word.lower)
        });
    let found: Vec<usize> = (0..words.len())
        .filter(|&at| {
            let word = &words[at];
            let next = words.get(at + 1).and_then(|next| next.parts.first());
            // `auth.jwt()` gets nothing, and `auth.users` is a table.
            let behind = plain[word.end..].trim_start_matches(['"', '`']);
            !behind.starts_with("()")
                && is_secret(&word.parts, next, dialect, behind.starts_with('.'))
                || is_about_keys && FILE_KEYS.split_whitespace().any(|key| key == word.lower)
        })
        .collect();
    if found.is_empty() {
        return names_a_login(&plain);
    }
    let has_value = dialect.is_some_and(|dialect| {
        let mut lexer = Lexer::new(statement, 0, dialect);
        std::iter::from_fn(|| lexer.next()).any(|token| match token.kind {
            Kind::Number => true,
            // MySQL runs what is in there.
            Kind::Executable => statement[token.start..token.end].contains(['\'', '"']),
            Kind::String => !statement[token.start..token.end]
                .trim_matches(['\'', '"'])
                .is_empty(),
            _ => false,
        })
    });
    has_value
        || names_a_login(&plain)
        || found.into_iter().any(|at| {
            let (word, next) = (&words[at], words.get(at + 1));
            // In `api key x`, the value stands behind the second word.
            let next = match next {
                Some(by) if is_pair(word, by) => words.get(at + 2).map(|next| (by, next)),
                next => next.map(|next| (word, next)),
            };
            next.is_some_and(|(word, next)| {
                let between = &plain[word.end..next.start];
                // A script in Redis has commas between its words.
                let is_behind = dialect.is_none() || !between.contains([',', ')', ';', '.', '\n']);
                let is_value = dialect.is_none_or(|dialect| !dialect.is_reserved(&next.lower))
                    && !["null", "is", "from", "set"].contains(&&*next.lower);
                is_behind && is_value
            })
        })
}

struct Word {
    start: usize,
    end: usize,
    lower: String,
    /// In small letters.
    parts: Vec<String>,
}

fn is_pair(word: &Word, next: &Word) -> bool {
    match (word.parts.last(), next.parts.first()) {
        (Some(first), Some(second)) => PAIRS.contains(&(first, second)),
        _ => false,
    }
}

/// Everything that consists of letters, digits and `_`.
fn words(text: &str) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    let mut start = None;
    for (at, char) in text.char_indices().chain([(text.len(), ' ')]) {
        match (start, char.is_alphanumeric() || char == '_') {
            (None, true) => start = Some(at),
            (Some(from), false) => {
                start = None;
                words.push(Word {
                    start: from,
                    end: at,
                    lower: text[from..at].to_lowercase(),
                    parts: parts(&text[from..at]),
                });
            }
            _ => {}
        }
    }
    words
}

/// `smtp_password`, `smtpPassword` and `password2` have a part `password`. So `passengers` and
/// `author` have none that counts.
fn parts(word: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut before = ' ';
    for char in word.chars() {
        let begins = char.is_uppercase() && before.is_lowercase();
        if begins || !char.is_alphabetic() {
            parts.push(String::new());
        }
        if char.is_alphabetic()
            && let Some(part) = parts.last_mut()
        {
            part.extend(char.to_lowercase());
        }
        before = char;
    }
    parts.retain(|part| !part.is_empty());
    parts
}

/// `next` is the first part of the next word, for `api key` in two words. Without a dialect it is
/// Redis, where `auth` is the command to sign in. `is_schema` when something in it follows.
fn is_secret(
    parts: &[String],
    next: Option<&String>,
    dialect: Option<Dialect>,
    is_schema: bool,
) -> bool {
    // `password_changed_at` says when, not what.
    if parts.len() > 1 && parts.last().is_some_and(|last| last == "at") {
        return false;
    }
    let counts_tokens = parts
        .windows(2)
        .any(|two| COUNTS.contains(&(two[0].as_str(), two[1].as_str())));
    // As in `basic_auth`, or a column `auth`.
    let ends_with_auth = !is_schema && parts.last().is_some_and(|last| last == "auth");
    let is_word = |part: &str| {
        match part {
            "token" | "tokens" if counts_tokens => return false,
            "auth" => return dialect.is_none() || ends_with_auth,
            // `pins` are on a board.
            "pin" => return true,
            // Elsewhere it is what customers pay with.
            "wallet" => return dialect == Some(Dialect::Oracle),
            _ => {}
        }
        let single = part.strip_suffix('s').unwrap_or(part);
        WORDS
            .split_whitespace()
            .any(|word| word == part || word == single)
            || WITHIN.iter().any(|word| part.contains(word))
    };
    let all: Vec<&str> = parts.iter().chain(next).map(String::as_str).collect();
    parts.iter().any(|part| is_word(part))
        || all
            .windows(2)
            .any(|two| PAIRS.contains(&(two[0], two[1].strip_suffix('s').unwrap_or(two[1]))))
}

/// `postgres://user:x@host`
fn names_a_login(text: &str) -> bool {
    let is_end = |c: char| c.is_whitespace() || matches!(c, '/' | '\'' | '"');
    text.split("://").skip(1).any(|rest| {
        let login = rest.split(is_end).next().unwrap_or_default();
        login
            .rsplit_once('@')
            .is_some_and(|(login, _)| login.contains(':'))
    })
}

/// The letters without their accents, however they are written: `şifre` is `sifre`.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|char| !('\u{300}'..='\u{36f}').contains(char))
        .map(|char| match char {
            'ş' => 's',
            'Ş' => 'S',
            'ı' => 'i',
            'İ' => 'I',
            'ñ' => 'n',
            'Ñ' => 'N',
            _ => char,
        })
        .collect()
}

/// Letters that are written as `\x61`.
fn without_escapes(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("\\x") {
        let code = rest.get(at + 2..at + 4);
        let byte = code.and_then(|code| u8::from_str_radix(code, 16).ok());
        plain.push_str(&rest[..at]);
        match byte.filter(u8::is_ascii_graphic) {
            Some(byte) => {
                plain.push(char::from(byte));
                rest = &rest[at + 4..];
            }
            None => {
                plain.push_str("\\x");
                rest = &rest[at + 2..];
            }
        }
    }
    plain.push_str(rest);
    plain
}

#[cfg(test)]
mod tests {
    use querent_core::DatabaseKind::{Mysql, Oracle, Postgres, Redis, Sqlite};

    use super::*;

    #[test]
    fn a_word_for_a_secret_with_a_value_is_recognized() {
        for (kind, statements) in [
            (
                Postgres,
                &[
                    "create role app login password 'x'",
                    "ALTER USER app WITH ENCRYPTED PASSWORD 'x",
                    "alter role app password $$x$$",
                    "alter role x with password hunter2",
                    "alter user a password \"x\"",
                    "create user mapping for a server b options (user 'a', password 'x')",
                    "alter user mapping for a server s options (add pass 'x')",
                    "create server s foreign data wrapper w options (token 'x')",
                    "create server s foreign data wrapper w options (sslpassword 'x')",
                    "create server s foreign data wrapper w options (aws_secret_access_key 'y')",
                    "create subscription s connection 'host=a password=x' publication p",
                    "select dblink_connect('postgres://a:x@host/db')",
                    "select set_config('app.password', 'x', false)",
                    "set app.token = 'x'",
                    "do $$ begin execute format('alter role x password %L', 'x'); end $$",
                    "insert into users (id, pass) values (1,'x')",
                    "insert into users (id, pw) values (1,'x')",
                    "insert into users (id, apikey) values (1,'x')",
                    "insert into users (id, \"privateKey\") values (1,'x')",
                    "insert into settings values ('smtp_password', 'x')",
                    "update auth_user set password = 'x' where id = 1",
                    "select * from auth.users where encrypted_password = 'x'",
                    "update t set auth_token = 'x'",
                    "update t set auth_key = 'x'",
                    "update t set \"authKey\" = 'x'",
                    "update t set auth_string = 'x'",
                    "update t set auth_code = 'x'",
                    "update t set auth_secret = 'x'",
                    "update t set auth_password = 'x'",
                    "update wp_options set option_value = 'x' where option_name = 'auth_salt'",
                    "select * from users where token = 'x'",
                    "select * from used_tokens where value = 'x'",
                    "select * from calls where max_tokens > 1 and api_token = 'x'",
                    "select * from users where password_at_work = 'x'",
                    "update t set encryption_key = 'x'",
                    "update t set signing_key = 'x'",
                    "update t set \"masterKey\" = 'x'",
                    "update t set ssh_key = 'x'",
                    "update t set storage_key = 'x'",
                    "update t set consumer_key = 'x'",
                    "select 'DefaultEndpointsProtocol=https;AccountName=a;AccountKey=x'",
                    "update t set pswd = 'x'",
                    "update t set psw = 'x'",
                    "update t set adminpass = 'x'",
                    "update t set rootpw = 'x'",
                    "update t set userpwd = 'x'",
                    "update t set loginpw = 'x'",
                    "update t set passcode = 'x'",
                    "select * from t where pin = 1234",
                    "update t set otp = 'x'",
                    "update t set jwt = 'x'",
                    "update t set kennwort = 'x'",
                    "update t set benutzerkennwort = 'x'",
                    "update t set passwort = 'x'",
                    "update t set sifre = 'x'",
                    "update t set şifre = 'x'",
                    "update t set \"ŞİFRE\" = 'x'",
                    "update t set parola = 'x'",
                    "update t set contraseña = 'x'",
                    "update t set contrasen\u{303}a = 'x'",
                    "update t set contrasena = 'x'",
                    "update t set senha = 'x'",
                    "update t set mot_de_passe = 'x'",
                    "update t set motdepasse = 'x'",
                    "update t set basic_auth = 'user:x'",
                    "update t set http_auth = 'user:x'",
                    "update t set smtp_auth = 'user:x'",
                    "update t set auth = 'user:x'",
                    "update users set password = 12345",
                    "select * from users where 'x' = password",
                    "select * from users where lower(password) like 'x%'",
                    "select crypt('x', gen_salt('bf'))",
                    "select hmac('d', 'key', 'sha256')",
                    "select pgp_sym_decrypt_bytea(d, 'x')",
                    "copy t from program 'curl -u user:pass https://h/x'",
                    "copy t from program 'curl -H \"Authorization: Bearer abc\" https://h'",
                    "copy t to program 'PGPASSWORD=x psql'",
                    "select '-----BEGIN PRIVATE KEY----- MII'",
                    "-- password hunter2\nselect a from b",
                    "select 1 /* accessKey: x */",
                ][..],
            ),
            (
                Mysql,
                &[
                    "create user a@b identified by 'x'",
                    "create user a identified with p as '*AB' /* password */",
                    "/*!50000 create user a identified by 'x' */",
                    "set password = 'x'",
                    "set @pass='x'",
                    "change master to master_password='x'",
                    "update mysql.user set authentication_string='x'",
                    "select aes_encrypt('text', 'x')",
                ],
            ),
            (
                Oracle,
                &[
                    "create user a identified by x",
                    "alter table t modify (a encrypt using 'AES256' identified by x)",
                    "create user a identified /* so */ by x",
                    "declare v_pwd varchar2(9) := 'x'; begin null; end;",
                    "begin dbms_credential.update_credential('C','p','x'); end;",
                    "begin utl_http.set_wallet('file:/w','x'); end;",
                    "select utl_http.request('https://h', null, 'file:/wallet', 'x') from dual",
                    "begin utl_http.set_authentication(r,'u','x'); end;",
                    "begin execute immediate q'[alter user a identified by x]'; end;",
                ],
            ),
            (
                Sqlite,
                &[
                    "pragma key = 'x'",
                    "pragma main.key = 'x'",
                    "pragma \"key\" = 'x'",
                    "pragma main.rekey = 'x'",
                    "pragma hexkey='AB'",
                    "pragma textkey = 'x'",
                    "attach 'file:a?key=x' as b",
                    "explain attach 'a' as b key 'x'",
                ],
            ),
            (
                Redis,
                &[
                    "AUTH x",
                    "\"\\x61uth\" x",
                    "hello 3 auth app x",
                    "acl setuser app on >x",
                    "config set requirepass x",
                    "config set masterauth x",
                    "migrate h 6379 k 0 5000 auth x",
                    "migrate h 6379 k 0 5000 auth2 u x",
                    "sentinel config set sentinel-pass x",
                    "eval \"redis.call('auth','x')\" 0",
                    "eval \"return redis.call('acl','setuser','a','>x')\" 0",
                    "hset user:1 name a password x",
                    "set token:1 x",
                    "set backup postgres://a:x@host/db",
                ],
            ),
        ] {
            for statement in statements {
                assert!(holds_password(statement, kind), "{kind}: {statement}");
            }
        }
    }

    #[test]
    fn without_such_a_word_or_a_value_a_statement_is_kept() {
        for (kind, statement) in [
            (Postgres, "select 1"),
            (Postgres, "select * from passengers where author = 'a'"),
            (Postgres, "select 'compass', 'https://example.com/a:b@c', 1"),
            (Postgres, "select id, password from users"),
            (
                Postgres,
                "select password from users where password is null",
            ),
            (Postgres, "select * from users where password <> ''"),
            (Postgres, "alter role app password null"),
            (Postgres, "select key from settings where key = 'a'"),
            (Postgres, "select count(token), name from users"),
            // Tables and columns of well-known frameworks.
            (Postgres, "select * from auth_user where id = 5"),
            (
                Postgres,
                "select * from auth_group_permissions where id = 5",
            ),
            (Postgres, "select * from auth.users where email = 'a@b.c'"),
            (
                Postgres,
                "select * from t where user_id = auth.uid() and a = 'b'",
            ),
            (Postgres, "select * from \"auth\".\"users\" where id = 5"),
            (Postgres, "select auth.jwt() ->> 'email'"),
            (Postgres, "select * from pins where user_id = 5"),
            (Postgres, "select * from passes where user_id = 5"),
            (Mysql, "select * from auth_permission where codename = 'a'"),
            (Postgres, "select * from wallets where user_id = 5"),
            (Postgres, "select * from calls where tokens_used > 100"),
            (
                Postgres,
                "select sum(prompt_tokens) from calls where model = 'a'",
            ),
            (Postgres, "select * from calls where \"maxTokens\" > 100"),
            (
                Postgres,
                "select id from users where reset_password_sent_at > '2026-01-01'",
            ),
            (Oracle, "create user a identified externally"),
            (Mysql, "create user a"),
            (Sqlite, "pragma foreign_keys = on"),
            (Sqlite, "pragma foreign_key_list('t')"),
            (Redis, "get user:1:password"),
            (Redis, "config get requirepass"),
            (Redis, "hget user:1 password"),
            (Redis, "set author 1"),
            (Redis, ""),
        ] {
            assert!(!holds_password(statement, kind), "{kind}: {statement}");
        }
    }
}
