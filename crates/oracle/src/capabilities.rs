//! What both sides tell each other about themselves before anybody signs in: which parts of the
//! protocol they know, and how each type of data travels.
//!
//! The numbers come from `oracledb`, see `THIRD_PARTY.md`. A server uses the newest form of the
//! messages that both know, so whoever changes a number here also has to change what
//! `call.rs` reads and writes.

use crate::buffer::{Bad, Read, Reader, Writer};

/// Fields that only some versions of the protocol have. The names are those of the servers.
pub const FIELDS_12_2: u8 = 8;
pub const FIELDS_12_2_1: u8 = 9;
pub const FIELDS_20: u8 = 14;
pub const FIELDS_23: u8 = 17;
pub const FIELDS_23_1: u8 = 18;
pub const FIELDS_23_3: u8 = 20;
pub const FIELDS_23_4: u8 = 24;

const MESSAGE_PROTOCOL: u8 = 1;
const MESSAGE_TYPES: u8 = 2;

pub const UTF8: u16 = 873;
/// Several bytes for one character, and the server converts lengths.
const ENCODING: u8 = 1 | 2;

/// Where in the list the newest known form of the messages is.
const FIELDS: usize = 7;
const ANSWERS: usize = 40;
/// The server marks the end of each answer.
const MARKS_END: u8 = 0x20;

/// Place and value. Everything else is zero.
const CLIENT: [(usize, u8); 22] = [
    (0, 6),
    // How to sign in: with the password exchange O5LOGON, and long names and passwords.
    (4, 8 | 2 | 32 | 64 | 0x80),
    (5, 0x08),
    (FIELDS, FIELDS_23_4),
    (8, 1),
    (9, 1),
    // Rows leave out what is the same as in the row before.
    (15, 0x20 | 0x01 | 0x08),
    (16, 0x10 | 0x80),
    (17, 3),
    (18, 7),
    (19, 3),
    (21, 1),
    // Large values: 64-bit sizes, and the beginning of the value comes along with a row.
    (23, 0x01 | 0x02 | 0x40 | 0x08 | 0x80 | 0x04),
    (26, 0x04),
    (27, 1),
    (31, 0x10),
    (34, 12),
    // Long texts in large pieces.
    (37, 0x10 | 0x20 | 0x80 | 0x08),
    (39, FIELDS_12_2),
    (ANSWERS, 0x04 | 0x40 | 0x02),
    (42, 0x01 | 0x04),
    (44, 0x08 | 0x02),
];
const CLIENT_VECTORS: (usize, u8) = (52, 0x01 | 0x02);
const CLIENT_SIZE: usize = 53;

const RUNTIME: [u8; 11] = [2, 1, 0, 0, 0, 0, 0x01 | 0x04, 0, 0, 0, 0];

/// Types of data that both sides know by the same number, from the first to the last.
const TYPES: [(u16, u16); 59] = [
    (1, 1),
    (8, 8),
    (10, 11),
    (23, 26),
    (28, 33),
    (39, 41),
    (96, 96),
    (100, 102),
    (106, 106),
    (109, 109),
    (111, 115),
    (117, 117),
    (119, 120),
    (127, 127),
    (146, 146),
    (178, 183),
    (185, 190),
    (198, 198),
    (208, 208),
    (231, 231),
    (233, 233),
    (252, 252),
    (290, 294),
    (298, 313),
    (315, 323),
    (327, 329),
    (331, 331),
    (333, 346),
    (348, 349),
    (354, 355),
    (359, 359),
    (363, 363),
    (380, 391),
    (393, 401),
    (404, 407),
    (413, 427),
    (429, 433),
    (449, 450),
    (454, 463),
    (466, 486),
    (490, 496),
    (498, 502),
    (509, 510),
    (513, 514),
    (516, 543),
    (560, 560),
    (563, 565),
    (572, 576),
    (578, 585),
    (590, 605),
    (611, 616),
    (622, 632),
    (636, 640),
    (646, 647),
    (652, 652),
    (660, 661),
    (663, 663),
    (665, 665),
    (669, 670),
];
/// In the form that every computer reads the same way, or in Oracle's own.
const UNIVERSAL: u16 = 1;
const NATIVE: u16 = 10;
/// Types that travel as another one.
const CONVERTED: [(u16, u16, u16); 31] = [
    (2, 2, NATIVE),
    (3, 2, NATIVE),
    (4, 2, NATIVE),
    (5, 1, UNIVERSAL),
    (6, 2, NATIVE),
    (7, 2, NATIVE),
    (9, 1, UNIVERSAL),
    (12, 12, NATIVE),
    (15, 1, UNIVERSAL),
    (27, 27, NATIVE),
    (68, 2, NATIVE),
    (91, 2, NATIVE),
    (94, 1, UNIVERSAL),
    (95, 23, UNIVERSAL),
    (97, 96, UNIVERSAL),
    (104, 11, UNIVERSAL),
    (108, 109, UNIVERSAL),
    (110, 111, UNIVERSAL),
    (116, 102, UNIVERSAL),
    (152, 2, NATIVE),
    (153, 2, NATIVE),
    (154, 2, NATIVE),
    (155, 1, UNIVERSAL),
    (156, 12, NATIVE),
    (172, 2, NATIVE),
    (184, 12, NATIVE),
    (195, 112, UNIVERSAL),
    (196, 113, UNIVERSAL),
    (197, 114, UNIVERSAL),
    (232, 231, UNIVERSAL),
    (241, 109, UNIVERSAL),
];

/// What the server says about itself.
#[derive(Debug, Default)]
pub struct Server {
    fields: Option<u8>,
    /// Of the database, such as [`UTF8`].
    pub charset: u16,
}

pub fn hello() -> Vec<u8> {
    let mut request = Writer::default();
    request
        .u8(MESSAGE_PROTOCOL)
        // The version of this message, in a list that ends with a zero.
        .raw(&[6, 0])
        .raw(b"querent\0");
    request.bytes
}

pub fn read_hello(reader: &mut Reader<'_>) -> Read<Server> {
    if reader.u8()? != MESSAGE_PROTOCOL {
        return Err(Bad::Unknown("no list of what it knows"));
    }
    // Versions of this message, and the name of the server.
    for _ in 0..2 {
        while reader.u8()? != 0 {}
    }
    let charset = reader.u16_little()?;
    let _flags = reader.u8()?;
    let graph = usize::from(reader.u16_little()?);
    reader.skip(graph * 5)?;
    let formats = usize::from(reader.u16()?);
    reader.skip(formats)?;
    let compiled = reader.bytes()?;
    let _runtime = reader.bytes()?;
    Ok(Server {
        charset,
        fields: compiled.get(FIELDS).copied(),
    })
}

/// The newest form of the messages that both sides know.
pub fn agree(server: &Server) -> u8 {
    server.fields.unwrap_or(FIELDS_23_4).min(FIELDS_23_4)
}

pub fn types(fields: u8, marks_end: bool) -> Vec<u8> {
    let mut client = [0; CLIENT_SIZE];
    for (place, value) in CLIENT.into_iter().chain([CLIENT_VECTORS]) {
        client[place] = value;
    }
    client[FIELDS] = fields;
    if marks_end {
        client[ANSWERS] |= MARKS_END;
    }
    let mut request = Writer::default();
    request
        .u8(MESSAGE_TYPES)
        .u16_little(UTF8)
        .u16_little(UTF8)
        .u8(ENCODING)
        .bytes(&client)
        .bytes(&RUNTIME)
        // An offset of zero from UTC, as an interval.
        .raw(&[0x80, 0, 0, 0, 60, 60, 60, 0x80, 0, 0, 0]);
    for (first, last) in TYPES {
        for kind in first..=last {
            request.u16(kind).u16(kind).u16(UNIVERSAL).u16(0);
        }
    }
    for (kind, travels_as, form) in CONVERTED {
        request.u16(kind).u16(travels_as).u16(form).u16(0);
    }
    request.u16(0);
    request.bytes
}

/// Returns the time zone of the database, in seconds east of UTC. Values of the type
/// `timestamp with local time zone` arrive in it.
pub fn read_types(reader: &mut Reader<'_>) -> Read<i32> {
    if reader.u8()? != MESSAGE_TYPES {
        return Err(Bad::Unknown("no list of its types"));
    }
    let offset = reader.take(11)?;
    let part = |index: usize| i32::from(offset[index]) - 60;
    while reader.u16()? != 0 {
        if reader.u16()? != 0 {
            reader.skip(4)?;
        }
    }
    Ok(part(4) * 3600 + part(5) * 60 + part(6))
}
