//! What is inside a connection file: a profile, its name and the keys that may read it, as TOML.
//!
//! Errors name the line and the key. They never pass on a text of the `toml` crate, which
//! quotes lines and values, and those can be passwords.

use std::ops::Range;

use querent_core::{ExposedProfile, Profile};
use serde::{Deserialize, Serialize};
use toml::de::{DeTable, DeValue};
use zeroize::Zeroizing;

pub struct Document {
    /// Missing in a file that somebody made by hand.
    pub name: Option<String>,
    pub profile: Profile,
    /// Public keys the way they are written. Empty in a file that somebody made by hand and
    /// that doesn't name them.
    pub readers: Vec<String>,
}

const NAME: &str = "name";
const READERS: &str = "readers";

impl Document {
    pub fn parse(content: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(content).map_err(|error| {
            let line = line_of(content, error.valid_up_to());
            format!("line {line}: this is not UTF-8 text")
        })?;
        let mut table = DeTable::parse(text).map_err(|error| not_toml(text, error.span()))?;
        let name = match table.get_mut().remove(NAME) {
            None => None,
            Some(value) => {
                let line = line_of(content, value.span().start);
                let name = value.get_ref().as_str().map(ToOwned::to_owned);
                Some(name.ok_or_else(|| format!("line {line}: `{NAME}` must be a text in quotes"))?)
            }
        };
        let readers = match table.get_mut().remove(READERS) {
            None => Vec::new(),
            Some(value) => {
                let line = line_of(content, value.span().start);
                read_readers(value.get_ref()).ok_or_else(|| {
                    format!("line {line}: `{READERS}` must be a list of public keys in quotes")
                })?
            }
        };
        let profile = Profile::deserialize(toml::Deserializer::from(table))
            .map_err(|error| not_a_profile(text, error.span()))?;
        Ok(Self {
            name,
            profile,
            readers,
        })
    }

    pub fn write(
        name: &str,
        profile: &Profile,
        readers: &[String],
    ) -> Result<Zeroizing<String>, String> {
        #[derive(Serialize)]
        struct File<'a> {
            name: &'a str,
            readers: &'a [String],
            #[serde(flatten)]
            profile: ExposedProfile<'a>,
        }
        let profile = profile.expose();
        toml::to_string(&File {
            name,
            readers,
            profile,
        })
        .map(Zeroizing::new)
        // Can't happen with the types above. The error could quote a value.
        .map_err(|_| "cannot write this connection as TOML".to_owned())
    }
}

fn read_readers(value: &DeValue<'_>) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|reader| reader.get_ref().as_str().map(ToOwned::to_owned))
        .collect()
}

fn line_of(text: &[u8], at: usize) -> usize {
    let before = text.get(..at).unwrap_or(text);
    before.iter().filter(|byte| **byte == b'\n').count() + 1
}

fn not_toml(text: &str, at: Option<Range<usize>>) -> String {
    // Without a place, it is the end that is missing.
    let at = at.map_or(text.len(), |at| at.start).min(text.len());
    let line = line_of(text.as_bytes(), at);
    // The line may be the middle of a password, so only a word that is a known key is shown.
    let key = text
        .lines()
        .nth(line - 1)
        .and_then(|line| line.split('=').next())
        .map(str::trim)
        .filter(|key| [NAME, READERS].contains(key) || expected(key).is_some());
    let key = key.map(|key| format!(" (`{key}`)")).unwrap_or_default();
    format!(
        "line {line}{key}: this is not valid TOML. A text needs quotes around it. Use single \
         quotes if it contains a backslash or a double quote"
    )
}

fn not_a_profile(text: &str, at: Option<Range<usize>>) -> String {
    let Ok(table) = DeTable::parse(text) else {
        return not_toml(text, at);
    };
    let table = table.get_ref();
    if !table.contains_key("kind") {
        return format!("the key `kind` is missing. {}", explain("kind"));
    }
    let Some(at) = at else {
        return "a value is not valid".to_owned();
    };
    let line = line_of(text.as_bytes(), at.start);
    let Some(path) = find(table, at.start) else {
        return format!("line {line}: a value is not valid");
    };
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    // A strange or long key could be something else that ended up in the wrong place.
    let shown = if path.len() <= 60 && path.chars().all(is_plain) {
        format!("`{path}`")
    } else {
        "this key".to_owned()
    };
    if path.starts_with("options.") {
        format!("line {line}: {shown} must be a text in quotes")
    } else if expected(&path).is_none() {
        format!(
            "line {line}: a connection has no key {shown}. The spelling may be wrong, or a newer Querent has written \
             it: `querent stop` ends an engine that is older"
        )
    } else {
        format!(
            "line {line}: the value of {shown} is not valid. {}",
            explain(&path)
        )
    }
}

/// The key at this place, such as `ssh.port`.
fn find(table: &DeTable<'_>, at: usize) -> Option<String> {
    for (key, value) in table {
        if let Some(inner) = value.get_ref().as_table()
            && let Some(found) = find(inner, at)
        {
            return Some(format!("{}.{found}", key.get_ref()));
        }
        // The end counts too: an empty value has no other place.
        if key.span().contains(&at) || (value.span().start..=value.span().end).contains(&at) {
            return Some(key.get_ref().to_string());
        }
    }
    None
}

fn explain(key: &str) -> String {
    let expected = expected(key).unwrap_or("another value");
    format!("It must be {expected}")
}

/// What belongs to a key. `None` for a key that doesn't exist.
fn expected(key: &str) -> Option<&'static str> {
    Some(match key {
        "kind" => "\"postgres\", \"oracle\", \"mysql\", \"sqlite\", \"redis\" or \"demo\"",
        "tls" => "\"disable\", \"prefer\", \"require\", \"verify-ca\" or \"verify-full\"",
        "access" => "\"read-write\" or \"read-only\"",
        "agents" => "\"none\", \"schema\" or \"rows\"",
        "agent-changes" => "\"never\" or \"ask\"",
        "production" => "true or false",
        "port" | "ssh.port" => "a number from 0 to 65535, without quotes",
        "host"
        | "database"
        | "user"
        | "password"
        | "ca-file"
        | "agent-login.user"
        | "agent-login.password"
        | "ssh.host"
        | "ssh.user" => "a text in quotes",
        "agent-login" => "a table with `user` and, if there is one, `password`",
        "ssh" => "a table with `host` and, if they are needed, `port` and `user`",
        "options" => "a table of texts",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> String {
        Document::parse(text.as_bytes())
            .err()
            .unwrap_or_else(|| panic!("no error in `{text}`"))
    }

    #[test]
    fn a_mistake_is_reported_with_its_line_and_key() {
        for (text, expected) in [
            (
                "host = \"x\"",
                "the key `kind` is missing. It must be \"post",
            ),
            ("", "the key `kind` is missing."),
            (
                "\nkind = \"postgresql\"",
                "line 2: the value of `kind` is not valid. It must be \"p",
            ),
            (
                "kind = \"demo\"\nport = 70000",
                "line 2: the value of `port` is not",
            ),
            (
                "kind = \"demo\"\nport = \"\"",
                "line 2: the value of `port` is not",
            ),
            (
                "kind = \"demo\"\nproducton = true",
                "line 2: a connection has no key `producton`",
            ),
            (
                "kind = \"demo\"\n[agent-login]\nuser = \"x\"\npasword = \"x\"",
                "line 4: a connection has no key `agent-login.pasword`",
            ),
            (
                "kind = \"demo\"\n[agent-login]\npassword = \"x\"",
                "line 2: the value of `agent-login` is not valid. It must be a table",
            ),
            (
                "kind = \"demo\"\nssh.host = 1",
                "line 2: the value of `ssh.host` is not",
            ),
            (
                "kind = \"demo\"\n[options]\nx = 1",
                "line 3: `options.x` must be a text",
            ),
            ("kind = \"demo\"\nname = 1", "line 2: `name` must be a text"),
            (
                "kind = \"demo\"\nreaders = \"x\"",
                "line 2: `readers` must be a list",
            ),
            (
                "kind = \"demo\"\nreaders = [1]",
                "line 2: `readers` must be a list",
            ),
            (
                "kind = \"demo\"\nhost = localhost",
                "line 2 (`host`): this is not valid TOML",
            ),
        ] {
            let error = error(text);
            assert!(error.starts_with(expected), "{text}\n{error}");
        }
    }

    #[test]
    fn a_mistake_never_quotes_the_password() {
        for text in [
            "kind = \"demo\"\npassword = hunter2",
            "kind = \"demo\"\npassword = \"hunter2",
            "kind = \"demo\"\npassword = \"\\hunter2\"",
            "kind = \"demo\"\npassword \"hunter2\"",
            "kind = \"demo\"\npassword = \"\"\"\nhunter2 = \\q\"\"\"",
            "kind = \"demo\"\npassword = [\"hunter2\"]",
            "kind = \"hunter2\"",
            "kind = \"demo\"\nproduction = \"hunter2\"",
            "kind = \"demo\"\nport = \"hunter2\"",
            "kind = \"demo\"\n\"hunter2 $\" = 1",
            "kind = \"demo\"\npassword = \"a\"\npassword = \"hunter2\"",
            "hunter2",
        ] {
            let error = error(text);
            assert!(!error.contains("hunter"), "{text}\n{error}");
        }
        // Nesting without end must not end the engine.
        assert!(error(&format!("x = {}", "[".repeat(500_000))).starts_with("line 1"));
        let mut latin = b"kind = \"demo\"\npassword = \"hunter2".to_vec();
        latin.extend(b"\xe4\"");
        let error = Document::parse(&latin).err().unwrap();
        assert_eq!(error, "line 2: this is not UTF-8 text");
    }
}
