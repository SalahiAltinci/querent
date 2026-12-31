//! A statement is one command on a line, written as in `redis-cli`.

use querent_core::{Error, ErrorKind};

/// The arguments of the one command in the text. Lines that begin with `#` are comments.
pub fn parse(statement: &str) -> Result<Vec<Vec<u8>>, Error> {
    let mut lines = statement
        .split(['\n', '\r'])
        .filter(|line| !line.trim_start().starts_with('#') && !line.trim().is_empty());
    let Some(line) = lines.next() else {
        return Ok(Vec::new());
    };
    if lines.next().is_some() {
        return Err(Error::new(
            ErrorKind::SeveralStatements,
            "the text holds more than one command. Run one at a time",
        ));
    }
    arguments(line).map_err(|message| Error::new(ErrorKind::Statement, message))
}

/// The same rules as `redis-cli` has: blanks between arguments, `"..."` with escapes, `'...'`
/// where only `\'` is one.
fn arguments(line: &str) -> Result<Vec<Vec<u8>>, &'static str> {
    const OPEN: &str = "a quote isn't closed";
    let bytes = line.as_bytes();
    let blank = |byte: u8| byte.is_ascii_whitespace() || byte == 0x0b;
    let mut at = 0;
    let mut found = Vec::new();
    loop {
        while at < bytes.len() && blank(bytes[at]) {
            at += 1;
        }
        if at >= bytes.len() {
            return Ok(found);
        }
        let mut argument = Vec::new();
        let mut quote = None;
        loop {
            let Some(&byte) = bytes.get(at) else {
                if quote.is_some() {
                    return Err(OPEN);
                }
                break;
            };
            match quote {
                None if blank(byte) => break,
                None if byte == b'"' || byte == b'\'' => quote = Some(byte),
                None => argument.push(byte),
                Some(open) if byte == open => {
                    if bytes.get(at + 1).is_some_and(|&next| !blank(next)) {
                        return Err("a closing quote is followed by more than a blank");
                    }
                    at += 1;
                    break;
                }
                Some(b'"') if byte == b'\\' => {
                    at += 1;
                    let next = *bytes.get(at).ok_or(OPEN)?;
                    let hex = bytes.get(at + 1..at + 3).and_then(|digits| {
                        let digits = std::str::from_utf8(digits).ok()?;
                        digits
                            .bytes()
                            .all(|d| d.is_ascii_hexdigit())
                            .then(|| u8::from_str_radix(digits, 16).ok())?
                    });
                    match (next, hex) {
                        (b'x', Some(value)) => {
                            argument.push(value);
                            at += 2;
                        }
                        (b'n', _) => argument.push(b'\n'),
                        (b'r', _) => argument.push(b'\r'),
                        (b't', _) => argument.push(b'\t'),
                        (b'b', _) => argument.push(0x08),
                        (b'a', _) => argument.push(0x07),
                        _ => argument.push(next),
                    }
                }
                Some(_) if byte == b'\\' && bytes.get(at + 1) == Some(&b'\'') => {
                    argument.push(b'\'');
                    at += 1;
                }
                Some(_) => argument.push(byte),
            }
            at += 1;
        }
        found.push(argument);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Vec<String> {
        let arguments = parse(text).unwrap();
        arguments
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    }

    #[test]
    fn arguments_are_read_as_redis_cli_reads_them() {
        assert_eq!(
            parsed("set  \"a b\\n\\x41\\\"\" 'c\\'d\\n' e\"f g\" \"\""),
            ["set", "a b\nA\"", "c'd\\n", "ef g", ""]
        );
        assert_eq!(parsed("# a comment\n\n  get k;\n# more"), ["get", "k;"]);
        assert!(parsed("\n# nothing\n").is_empty());
    }

    #[test]
    fn a_second_command_or_an_open_quote_is_refused() {
        for text in ["get a\nflushall", "get a\r\nflushall", "get a\rflushall"] {
            let error = parse(text).unwrap_err();
            assert_eq!(error.kind, ErrorKind::SeveralStatements, "{text:?}");
        }
        for text in ["get \"a", "get 'a", "get \"a\"b", "get \"a\\"] {
            assert_eq!(
                parse(text).unwrap_err().kind,
                ErrorKind::Statement,
                "{text}"
            );
        }
    }
}
