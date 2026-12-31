//! The columns of a result: what the server says about them.

/// The number of a type of data on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Travel(pub u8);

impl Travel {
    pub const VARCHAR: Self = Self(1);
    pub const NUMBER: Self = Self(2);
    pub const INTEGER: Self = Self(3);
    pub const LONG: Self = Self(8);
    pub const ROW_ID: Self = Self(11);
    pub const DATE: Self = Self(12);
    pub const RAW: Self = Self(23);
    pub const LONG_RAW: Self = Self(24);
    pub const CHAR: Self = Self(96);
    pub const FLOAT: Self = Self(100);
    pub const DOUBLE: Self = Self(101);
    pub const CURSOR: Self = Self(102);
    pub const OBJECT: Self = Self(109);
    pub const CLOB: Self = Self(112);
    pub const BLOB: Self = Self(113);
    pub const BFILE: Self = Self(114);
    pub const JSON: Self = Self(119);
    pub const VECTOR: Self = Self(127);
    pub const TIMESTAMP: Self = Self(180);
    pub const TIMESTAMP_TZ: Self = Self(181);
    pub const REF: Self = Self(111);
    pub const INTERVAL_YM: Self = Self(182);
    pub const INTERVAL_DS: Self = Self(183);
    pub const LOGICAL_ROW_ID: Self = Self(208);
    pub const TIMESTAMP_LTZ: Self = Self(231);
    pub const BOOLEAN: Self = Self(252);

    pub fn is_lob(self) -> bool {
        matches!(self, Self::CLOB | Self::BLOB)
    }

    pub fn size(self) -> u32 {
        match self {
            Self::CLOB | Self::BLOB => 112,
            Self::BFILE => 4000,
            Self::JSON => 32 * 1024 * 1024,
            Self::VECTOR => 1024 * 1024,
            Self::VARCHAR | Self::CHAR | Self::RAW => 32_767,
            _ => 32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub travel: Travel,
    pub described: Travel,
    pub form: u8,
    pub precision: u8,
    pub scale: i8,
    pub buffer: u32,
    pub characters: u32,
    pub type_schema: String,
    pub type_name: String,
    pub vector: (u32, u8, u8),
}
