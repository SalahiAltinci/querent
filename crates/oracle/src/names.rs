//! How names and types are written, in the catalog and in definitions.

/// Knows in which schema names need no schema in front.
pub struct Names<'a> {
    pub schema: &'a str,
}

/// A type as the `all_*` views describe it.
pub struct Spelled {
    pub name: String,
    pub owner: Option<String>,
    /// In the unit that somebody has declared it with.
    pub length: Option<String>,
    pub precision: Option<String>,
    pub scale: Option<String>,
    /// `C` when the length counts characters.
    pub unit: Option<String>,
}

impl Names<'_> {
    /// Nobody writes the schema in front of a type of the server or of the current schema.
    pub fn with_owner(&self, owner: Option<String>, name: String) -> String {
        match owner {
            Some(owner) if owner != self.schema && owner != "SYS" && owner != "PUBLIC" => {
                format!("{owner}.{name}")
            }
            _ => name,
        }
    }

    pub fn spelled(&self, spelled: Spelled) -> String {
        let Spelled {
            name,
            owner,
            length,
            precision,
            scale,
            unit,
        } = spelled;
        let length = length.filter(|length| length != "0");
        match (name.as_str(), length, precision, scale) {
            ("VARCHAR2" | "CHAR", Some(length), ..) if unit.as_deref() == Some("C") => {
                format!("{name}({length} CHAR)")
            }
            ("VARCHAR2" | "CHAR" | "NVARCHAR2" | "NCHAR" | "RAW" | "UROWID", Some(length), ..) => {
                format!("{name}({length})")
            }
            ("NUMBER", _, None, Some(scale)) => format!("NUMBER(*,{scale})"),
            ("NUMBER", _, Some(precision), Some(scale)) if scale != "0" => {
                format!("NUMBER({precision},{scale})")
            }
            ("NUMBER" | "FLOAT", _, Some(precision), _) => format!("{name}({precision})"),
            _ => self.with_owner(owner, name),
        }
    }
}

/// Always in quotes, so that no name needs a second thought.
pub fn quoted(name: &str) -> String {
    // The server allows no quotes in names, but this must never end one early.
    format!("\"{}\"", name.replace('"', ""))
}

/// A text for SQL.
pub fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// `NAME` out of `"NAME"`.
pub fn just_a_name(expression: &str) -> Option<&str> {
    let name = expression.strip_prefix('"')?.strip_suffix('"')?;
    (!name.contains('"')).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_are_spelled_as_in_create_table() {
        let names = Names { schema: "APP" };
        let spell = |name: &str, owner: Option<&str>, numbers: [Option<&str>; 3], unit: &str| {
            let [length, precision, scale] = numbers.map(|text| text.map(str::to_owned));
            names.spelled(Spelled {
                name: name.to_owned(),
                owner: owner.map(str::to_owned),
                length,
                precision,
                scale,
                unit: Some(unit.to_owned()),
            })
        };
        let bytes = Some("22");
        for (numbers, expected) in [
            ([bytes, None, None], "NUMBER"),
            ([bytes, None, Some("0")], "NUMBER(*,0)"),
            ([bytes, Some("10"), Some("0")], "NUMBER(10)"),
            ([bytes, Some("10"), None], "NUMBER(10)"),
            ([bytes, Some("10"), Some("-2")], "NUMBER(10,-2)"),
        ] {
            assert_eq!(spell("NUMBER", None, numbers, ""), expected);
        }
        let length = [Some("20"), None, None];
        assert_eq!(spell("VARCHAR2", None, length, "B"), "VARCHAR2(20)");
        assert_eq!(spell("VARCHAR2", None, length, "C"), "VARCHAR2(20 CHAR)");
        assert_eq!(spell("NVARCHAR2", None, length, "C"), "NVARCHAR2(20)");
        assert_eq!(spell("CLOB", None, length, ""), "CLOB");
        assert_eq!(spell("T", Some("APP"), [None; 3], ""), "T");
        assert_eq!(spell("T", Some("HR"), [None; 3], ""), "HR.T");
        assert_eq!(spell("XMLTYPE", Some("SYS"), [None; 3], ""), "XMLTYPE");
    }

    #[test]
    fn names_and_texts_end_where_they_should() {
        assert_eq!(quoted("a\"b"), "\"ab\"");
        assert_eq!(literal("it's"), "'it''s'");
        assert_eq!(just_a_name("\"A\" || \"B\""), None);
    }
}
