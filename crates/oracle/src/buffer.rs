//! Reading and writing the numbers and texts of Oracle's protocol.
//!
//! Integers are a byte with the count of digits, then the digits in base 256. Texts are a byte
//! with the length, or 254 and then pieces with a length each. Everything here comes from the
//! server, so nothing may panic, and no length is believed before the bytes are there.

use std::borrow::Cow;

/// Why something can't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bad {
    /// It goes on in a packet that isn't here yet.
    Short,
    /// The server sent something that this driver doesn't know.
    Unknown(&'static str),
}

pub type Read<T> = Result<T, Bad>;

const LONG: u8 = 254;
const NULL: u8 = 255;
const LONGEST_SHORT: usize = 252;
const PIECE: usize = 32_767;

#[derive(Clone)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    pub fn position(&self) -> usize {
        self.position
    }

    pub fn is_empty(&self) -> bool {
        self.position >= self.bytes.len()
    }

    pub fn take(&mut self, count: usize) -> Read<&'a [u8]> {
        let end = self.position.checked_add(count).ok_or(Bad::Short)?;
        let taken = self.bytes.get(self.position..end).ok_or(Bad::Short)?;
        self.position = end;
        Ok(taken)
    }

    pub fn skip(&mut self, count: usize) -> Read<()> {
        self.take(count).map(|_| ())
    }

    fn array<const N: usize>(&mut self) -> Read<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    pub fn u8(&mut self) -> Read<u8> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Read<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub fn u16_little(&mut self) -> Read<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Read<u32> {
        self.array().map(u32::from_be_bytes)
    }

    /// An integer with its count of digits, and whether it is negative.
    fn signed(&mut self) -> Read<(u64, bool)> {
        let count = self.u8()?;
        let digits = self.take(usize::from(count & 0x7f))?;
        if digits.len() > 8 {
            return Err(Bad::Unknown("a number with too many digits"));
        }
        let number = digits
            .iter()
            .fold(0, |number, digit| number << 8 | u64::from(*digit));
        Ok((number, count & 0x80 != 0))
    }

    pub fn number(&mut self) -> Read<u64> {
        match self.signed()? {
            (number, false) => Ok(number),
            (_, true) => Err(Bad::Unknown("a negative number")),
        }
    }

    pub fn number32(&mut self) -> Read<u32> {
        u32::try_from(self.number()?).map_err(|_| Bad::Unknown("a number that is too large"))
    }

    pub fn number16(&mut self) -> Read<u16> {
        u16::try_from(self.number()?).map_err(|_| Bad::Unknown("a number that is too large"))
    }

    /// For numbers that don't matter here and can be negative.
    pub fn skip_number(&mut self) -> Read<()> {
        self.signed().map(|_| ())
    }

    pub fn skip_numbers(&mut self, count: usize) -> Read<()> {
        (0..count).try_for_each(|_| self.skip_number())
    }

    /// Empty for null, which Oracle doesn't tell from an empty text.
    pub fn bytes(&mut self) -> Read<Cow<'a, [u8]>> {
        match self.u8()? {
            NULL => Ok(Cow::Borrowed(&[])),
            LONG => {
                let mut whole = Vec::new();
                loop {
                    let count = self.number32()? as usize;
                    if count == 0 {
                        return Ok(Cow::Owned(whole));
                    }
                    whole.extend_from_slice(self.take(count)?);
                }
            }
            count => self.take(usize::from(count)).map(Cow::Borrowed),
        }
    }

    /// Bytes behind a number that says whether there are any.
    pub fn counted_bytes(&mut self) -> Read<Cow<'a, [u8]>> {
        match self.number32()? {
            0 => Ok(Cow::Borrowed(&[])),
            _ => self.bytes(),
        }
    }

    pub fn counted_text(&mut self) -> Read<String> {
        Ok(String::from_utf8_lossy(&self.counted_bytes()?).into_owned())
    }
}

#[derive(Default)]
pub struct Writer {
    pub bytes: Vec<u8>,
}

impl Writer {
    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.bytes.push(value);
        self
    }

    pub fn u16(&mut self, value: u16) -> &mut Self {
        self.raw(&value.to_be_bytes())
    }

    pub fn u16_little(&mut self, value: u16) -> &mut Self {
        self.raw(&value.to_le_bytes())
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.raw(&value.to_be_bytes())
    }

    pub fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(bytes);
        self
    }

    /// The server only accepts 0, 1, 2, 4 or 8 digits.
    pub fn number(&mut self, value: u64) -> &mut Self {
        let digits = value.to_be_bytes();
        let count = match value {
            0 => 0,
            1..=0xff => 1,
            0x100..=0xffff => 2,
            0x1_0000..=0xffff_ffff => 4,
            _ => 8,
        };
        self.u8(count).raw(&digits[8 - usize::from(count)..])
    }

    pub fn length(&mut self, value: usize) -> &mut Self {
        self.number(value as u64)
    }

    pub fn zeros(&mut self, count: usize) -> &mut Self {
        self.bytes.resize(self.bytes.len() + count, 0);
        self
    }

    pub fn bytes(&mut self, value: &[u8]) -> &mut Self {
        if let Ok(length) = u8::try_from(value.len())
            && value.len() <= LONGEST_SHORT
        {
            return self.u8(length).raw(value);
        }
        self.u8(LONG);
        for piece in value.chunks(PIECE) {
            self.length(piece.len()).raw(piece);
        }
        self.u8(0)
    }

    pub fn counted_bytes(&mut self, value: &[u8]) -> &mut Self {
        self.length(value.len());
        if !value.is_empty() {
            self.bytes(value);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_texts_survive_the_way_there_and_back() {
        let long = vec![7; 100_000];
        let mut writer = Writer::default();
        let numbers = [
            0,
            1,
            254,
            255,
            256,
            65_535,
            65_536,
            u64::from(u32::MAX),
            u64::MAX,
        ];
        for number in numbers {
            writer.number(number);
        }
        writer
            .bytes(b"short")
            .bytes(&long)
            .counted_bytes(b"")
            .counted_bytes(b"x");
        let mut reader = Reader::new(&writer.bytes);
        for number in numbers {
            assert_eq!(reader.number(), Ok(number));
        }
        assert_eq!(&*reader.bytes().unwrap(), b"short");
        assert_eq!(&*reader.bytes().unwrap(), &long);
        assert_eq!(&*reader.counted_bytes().unwrap(), b"");
        assert_eq!(&*reader.counted_bytes().unwrap(), b"x");
        assert!(reader.is_empty());
        assert_eq!(reader.u8(), Err(Bad::Short));
    }

    #[test]
    fn a_length_without_its_bytes_is_only_short() {
        assert_eq!(Reader::new(&[5, 1]).bytes(), Err(Bad::Short));
        assert_eq!(
            Reader::new(&[254, 4, 255, 255, 255, 255, 1]).bytes(),
            Err(Bad::Short)
        );
        assert!(matches!(
            Reader::new(&[9; 10]).number(),
            Err(Bad::Unknown(_))
        ));
        assert!(matches!(
            Reader::new(&[0x81, 1]).number(),
            Err(Bad::Unknown(_))
        ));
        assert_eq!(Reader::new(&[1, 2]).take(usize::MAX), Err(Bad::Short));
    }
}
