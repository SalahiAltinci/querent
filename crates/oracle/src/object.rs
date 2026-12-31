//! Objects, lists and XML inside of a row. The server sends their attributes without saying of
//! which type each one is, so the driver has to look up the types first.

use std::{collections::HashMap, sync::Arc};

use querent_core::Cell;

use crate::{
    buffer::{Bad, Read, Reader},
    column::Travel,
    value::{Large, Value, scalar},
};

/// Schema and name.
pub type TypeName = (String, String);
/// How the server calls a type in a value.
pub type TypeId = [u8; 16];

/// What the server has said about types. Nothing for those that it doesn't show.
#[derive(Default)]
pub struct Types {
    pub shapes: HashMap<TypeName, Option<Arc<Shape>>>,
    pub names: HashMap<TypeId, Option<TypeName>>,
}

/// What an object of some type consists of. The names of the attributes aren't shown, and
/// neither does `sqlplus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    Xml,
    Object {
        parts: Vec<Part>,
        /// Nothing can be under this type. Otherwise a value can be of another type than its
        /// column, and have more attributes.
        is_final: bool,
    },
    List(Part),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// With whether it is in the national character set.
    Simple(Travel, bool),
    Object(TypeName),
}

impl Part {
    /// For a type as `all_type_attrs` names it.
    pub fn new(owner: Option<String>, name: &str) -> Self {
        if let Some(owner) = owner {
            return Self::Object((owner, name.to_owned()));
        }
        let national = matches!(name, "NCHAR" | "NVARCHAR2" | "NCLOB" | "NCHAR VARYING");
        let travel = match name {
            "CHAR" | "NCHAR" => Travel::CHAR,
            "RAW" => Travel::RAW,
            "BINARY_FLOAT" => Travel::FLOAT,
            "BINARY_DOUBLE" => Travel::DOUBLE,
            "BOOLEAN" => Travel::BOOLEAN,
            "PL/SQL PLS INTEGER" | "PL/SQL BINARY INTEGER" => Travel::INTEGER,
            "DATE" => Travel::DATE,
            "CLOB" | "NCLOB" => Travel::CLOB,
            "BLOB" => Travel::BLOB,
            "BFILE" => Travel::BFILE,
            "NUMBER" | "INTEGER" | "FLOAT" | "DECIMAL" | "REAL" | "SMALLINT"
            | "DOUBLE PRECISION" => Travel::NUMBER,
            _ if name.starts_with("INTERVAL YEAR") => Travel::INTERVAL_YM,
            _ if name.starts_with("INTERVAL DAY") => Travel::INTERVAL_DS,
            _ if name.starts_with("TIMESTAMP") && name.ends_with("LOCAL TZ") => {
                Travel::TIMESTAMP_LTZ
            }
            _ if name.starts_with("TIMESTAMP") && name.ends_with("TZ") => Travel::TIMESTAMP_TZ,
            _ if name.starts_with("TIMESTAMP") => Travel::TIMESTAMP,
            _ => Travel::VARCHAR,
        };
        Self::Simple(travel, national)
    }
}

/// Instead of a value that is null.
const NULL: [u8; 2] = [0xfd, 0xff];
/// A length that needs four bytes more.
const LONG: u8 = 0xfe;
/// Objects can be nested, but nobody does it this deep.
const MOST_NESTED: usize = 32;

#[derive(Debug, PartialEq, Eq)]
pub enum Text {
    /// Such as `ADDRESS('Main Street', 5)`, or XML that is stored elsewhere.
    Known(Value),
    /// The value is of this type, and nobody has asked for its name yet.
    Needs(TypeId),
    /// The attributes can't be read.
    Unknown,
}

pub fn text(image: &[u8], name: &TypeName, types: &Types, limit: usize) -> Text {
    if types.shapes.get(name).and_then(Option::as_deref) == Some(&Shape::Xml) {
        return xml(image, limit).map_or(Text::Unknown, Text::Known);
    }
    let mut printer = Printer {
        types,
        text: String::new(),
        depth: 0,
        needs: None,
    };
    let read = printer.image(&mut Reader::new(image), name);
    match (read, printer.needs) {
        (Ok(()), _) => Text::Known(Value::Cell(Cell::text(&printer.text, limit))),
        (Err(_), Some(id)) => Text::Needs(id),
        (Err(_), None) => Text::Unknown,
    }
}

fn length(reader: &mut Reader<'_>) -> Read<usize> {
    match reader.u8()? {
        LONG => Ok(reader.u32()? as usize),
        length => Ok(usize::from(length)),
    }
}

/// Goes to where the contents begin. Tells the type if the value says of which one it is, as
/// values of a type under that of their column do.
fn head(reader: &mut Reader<'_>) -> Read<Option<TypeId>> {
    const ELSEWHERE: u8 = 0x10;
    const NO_PREFIX: u8 = 0x04;
    let flags = reader.u8()?;
    reader.u8()?;
    length(reader)?;
    if flags & ELSEWHERE != 0 {
        return Err(Bad::Unknown("an object outside of the row"));
    }
    if flags & NO_PREFIX != 0 {
        return Ok(None);
    }
    let prefix = length(reader)?;
    match reader.take(prefix)? {
        [_, id @ ..] => Ok(id.try_into().ok()),
        [] => Ok(None),
    }
}

fn xml(image: &[u8], limit: usize) -> Read<Value> {
    const IN_LOB: u32 = 0x01;
    const IS_TEXT: u32 = 0x04;
    const FOUR_MORE: u32 = 0x10_0000;
    let mut reader = Reader::new(image);
    head(&mut reader)?;
    reader.u8()?;
    let flags = reader.u32()?;
    if flags & FOUR_MORE != 0 {
        reader.skip(4)?;
    }
    let rest = &image[reader.position().min(image.len())..];
    if flags & IS_TEXT != 0 {
        Ok(Value::characters(rest, limit))
    } else if flags & IN_LOB != 0 {
        Ok(Value::Large(Large {
            locator: rest.to_vec(),
            is_text: true,
            is_national: false,
            start: Vec::new(),
            length: None,
        }))
    } else {
        Err(Bad::Unknown("XML in another form"))
    }
}

struct Printer<'a> {
    types: &'a Types,
    text: String,
    depth: usize,
    needs: Option<TypeId>,
}

const UNKNOWN: Bad = Bad::Unknown("an object of an unknown type");

impl Printer<'_> {
    fn image(&mut self, reader: &mut Reader<'_>, name: &TypeName) -> Read<()> {
        let types = self.types;
        let name = match head(reader)? {
            None => name,
            Some(id) => match types.names.get(&id) {
                Some(Some(name)) => name,
                Some(None) => return Err(UNKNOWN),
                None => {
                    self.needs = Some(id);
                    return Err(UNKNOWN);
                }
            },
        };
        self.contents(reader, name)
    }

    fn contents(&mut self, reader: &mut Reader<'_>, name: &TypeName) -> Read<()> {
        self.depth += 1;
        if self.depth > MOST_NESTED {
            return Err(UNKNOWN);
        }
        let types = self.types;
        let shape = types
            .shapes
            .get(name)
            .and_then(Option::as_deref)
            .ok_or(UNKNOWN)?;
        self.text.push_str(&name.1);
        self.text.push('(');
        match shape {
            Shape::Object { parts, .. } => {
                for (index, part) in parts.iter().enumerate() {
                    if index > 0 {
                        self.text.push_str(", ");
                    }
                    self.part(reader, part, false)?;
                }
            }
            Shape::List(part) => {
                reader.u8()?;
                for index in 0..length(reader)? {
                    if index > 0 {
                        self.text.push_str(", ");
                    }
                    self.part(reader, part, true)?;
                }
            }
            Shape::Xml => return Err(UNKNOWN),
        }
        self.text.push(')');
        self.depth -= 1;
        Ok(())
    }

    fn part(&mut self, reader: &mut Reader<'_>, part: &Part, in_list: bool) -> Read<()> {
        let mut peek = reader.clone();
        let first = peek.u8()?;
        match part {
            Part::Simple(..) if first == 0 || first == 0xff => {
                reader.u8()?;
                self.text.push_str("NULL");
            }
            Part::Simple(travel, national) => {
                let length = length(reader)?;
                let bytes = reader.take(length)?;
                self.simple(bytes, *travel, *national)?;
            }
            Part::Object(_) if NULL.contains(&first) => {
                reader.u8()?;
                self.text.push_str("NULL");
            }
            Part::Object(name) => {
                let shape = self.types.shapes.get(name).and_then(Option::as_deref);
                match shape {
                    Some(Shape::Xml) => {
                        let length = length(reader)?;
                        let xml = xml(reader.take(length)?, usize::MAX)?;
                        self.push(xml, true, "XMLTYPE");
                    }
                    // These go on without a length.
                    Some(Shape::Object { is_final: true, .. }) if !in_list => {
                        self.contents(reader, name)?
                    }
                    _ => {
                        let length = length(reader)?;
                        let image = reader.take(length)?;
                        self.image(&mut Reader::new(image), name)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn simple(&mut self, bytes: &[u8], travel: Travel, national: bool) -> Read<()> {
        let name = match travel {
            Travel::CLOB => "CLOB",
            Travel::BLOB => "BLOB",
            Travel::BFILE => "BFILE",
            _ => {
                let quoted = matches!(travel, Travel::VARCHAR | Travel::CHAR);
                let value = scalar(bytes, travel, u8::from(national) + 1, None, usize::MAX)?;
                self.push(value, quoted, "TIMESTAMP WITH LOCAL TIME ZONE");
                return Ok(());
            }
        };
        self.text.push_str(&format!("({name})"));
        Ok(())
    }

    /// `name` stands for values that need another question to the server.
    fn push(&mut self, value: Value, quoted: bool, name: &str) {
        match value {
            Value::Cell(Cell::Null) => self.text.push_str("NULL"),
            Value::Cell(Cell::Text(text)) if quoted => {
                self.text.push('\'');
                self.text.push_str(&text.replace('\'', "''"));
                self.text.push('\'');
            }
            Value::Cell(Cell::Text(text)) => self.text.push_str(&text),
            Value::Zoned(zoned) if zoned.region.is_some() => {
                self.text.push_str(&zoned.time.with_offset(0, None));
            }
            _ => self.text.push_str(&format!("({name})")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(name: &str) -> TypeName {
        ("A".to_owned(), name.to_owned())
    }

    fn types() -> Types {
        let number = Part::Simple(Travel::NUMBER, false);
        let text = Part::Simple(Travel::VARCHAR, false);
        let shapes = [
            ("NUMBERS", Shape::List(number.clone())),
            ("POINT", object(vec![number, text])),
            ("LOOP", object(vec![Part::Object(name("LOOP"))])),
            ("XML", Shape::Xml),
        ];
        let known = |(key, shape)| (name(key), Some(Arc::new(shape)));
        Types {
            shapes: shapes.into_iter().map(known).collect(),
            names: HashMap::from([([7; 16], Some(name("POINT"))), ([8; 16], None)]),
        }
    }

    fn object(parts: Vec<Part>) -> Shape {
        Shape::Object {
            parts,
            is_final: true,
        }
    }

    fn shown(image: &[u8], key: &str) -> Text {
        text(image, &name(key), &types(), 100)
    }

    fn cell(text: &str) -> Text {
        Text::Known(Value::Cell(Cell::Text(text.to_owned())))
    }

    #[test]
    fn a_value_can_be_of_another_type_than_its_column() {
        let image = |id: u8| [&[0x80, 1, 25, 17, 5][..], &[id; 16], &[2, 193, 2, 0xff]].concat();
        assert_eq!(shown(&image(7), "NUMBERS"), cell("POINT(1, NULL)"));
        assert_eq!(shown(&image(8), "NUMBERS"), Text::Unknown);
        assert_eq!(shown(&image(9), "NUMBERS"), Text::Needs([9; 16]));
    }

    #[test]
    fn lists_and_objects_look_like_their_constructors() {
        let numbers = [136, 1, 13, 1, 1, 0, 2, 2, 193, 2, 2, 193, 3];
        assert_eq!(shown(&numbers, "NUMBERS"), cell("NUMBERS(1, 2)"));
        let point = [0x84, 1, 9, 2, 193, 2, 2, b'\'', b'a'];
        assert_eq!(shown(&point, "POINT"), cell("POINT(1, '''a')"));
        let nulls = [0x84, 1, 5, 0xff, 0xff];
        assert_eq!(shown(&nulls, "POINT"), cell("POINT(NULL, NULL)"));
    }

    #[test]
    fn xml_is_its_text() {
        let image = [133, 1, 16, 1, 0, 0, 0, 20, 60, 97, 47, 62];
        assert_eq!(shown(&image, "XML"), cell("<a/>"));
    }

    #[test]
    fn images_that_make_no_sense_are_no_text() {
        assert_eq!(shown(&[0x84, 1, 5, 200, 1], "POINT"), Text::Unknown);
        assert_eq!(shown(&[], "POINT"), Text::Unknown);
        assert_eq!(shown(&[0x84, 1, 5], "NOBODY"), Text::Unknown);
        let endless = [0x84; 100];
        assert_eq!(shown(&endless, "LOOP"), Text::Unknown);
        // A list that claims four billion parts.
        let long = [0x84, 1, 5, 0, 0xfe, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(shown(&long, "NUMBERS"), Text::Unknown);
    }
}
