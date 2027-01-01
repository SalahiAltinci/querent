//! A file as text, piece by piece, whatever encoding it has.

use std::{
    fs::File,
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};

use encoding_rs::{
    Decoder, DecoderResult, Encoding, MACINTOSH, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1250,
    WINDOWS_1251, WINDOWS_1252, WINDOWS_1253, WINDOWS_1254,
};

use crate::{
    Failure,
    terminal::{printable, quoted},
};

/// To read at once. More when a single row needs it.
const PIECE: usize = 256 * 1024;
/// Of one row. More than that is a quote without an end.
const MOST: usize = 64 * 1024 * 1024;
/// What files that aren't Unicode usually have, for Western Europe, Turkish, Central Europe, old
/// programs for the Mac, Cyrillic and Greek.
const LIKELY: [&Encoding; 6] = [
    WINDOWS_1252,
    WINDOWS_1254,
    WINDOWS_1250,
    MACINTOSH,
    WINDOWS_1251,
    WINDOWS_1253,
];
/// How far to look for a line that tells them apart.
const LOOK_AT: u64 = 1024 * 1024;

pub struct Text {
    file: File,
    path: PathBuf,
    encoding: &'static Encoding,
    decoder: Decoder,
    /// Decoded, and from `at` on nobody has used it yet.
    text: String,
    at: usize,
    /// Of the first character that nobody has used yet, counted from 1.
    pub line: u64,
    is_over: bool,
    pub bytes: u64,
    pub length: u64,
    /// Of all bytes that were read, to notice when the file changes between two times.
    mark: u64,
}

impl Text {
    pub fn open(path: &Path, encoding: Option<&'static Encoding>) -> Result<Self, Failure> {
        let shown = quoted(&path.display().to_string());
        let wrong = |error: io::Error| format!("{shown} can't be read: {error}");
        let known = std::fs::metadata(path).map_err(wrong)?;
        // Anything else can be read only once, and an import reads its file first to check it.
        if !known.is_file() {
            return Err(format!("{shown} is no file. An import reads its file twice").into());
        }
        let mut file = File::open(path).map_err(wrong)?;
        let mut start = [0; 4096];
        let mut length = 0;
        while length < start.len() {
            match file.read(&mut start[length..]).map_err(wrong)? {
                0 => break,
                more => length += more,
            }
        }
        let start = &start[..length];
        let marked = Encoding::for_bom(start).map(|(encoding, _)| encoding);
        let kind = |what: &str, help: &str| {
            Err::<Self, Failure>(format!("{shown} is {what}, not text. {help}").into())
        };
        if start.starts_with(b"PK\x03\x04") {
            return kind(
                "an Excel file or an archive",
                "Save the sheet as \"CSV UTF-8\" and import that",
            );
        } else if start.starts_with(&[0x1f, 0x8b]) {
            return kind("compressed", "Unpack it with gunzip first");
        }
        let encoding = match (marked, encoding) {
            (Some(marked), Some(wanted)) if marked != wanted => {
                return Err(format!(
                    "{shown} says at its beginning that it is {}. Leave out --encoding",
                    marked.name()
                )
                .into());
            }
            (Some(encoding), _) | (None, Some(encoding)) => encoding,
            (None, None) if start.contains(&0) => {
                // Letters of English have a zero as their other byte.
                let is_little = start.iter().skip(1).step_by(2).filter(|b| **b == 0).count()
                    >= start.iter().step_by(2).filter(|b| **b == 0).count();
                let name = if is_little { UTF_16LE } else { UTF_16BE };
                return Err(format!(
                    "{shown} has zeros between its letters, so it isn't UTF-8. It looks like \
                     --encoding {}",
                    name.name().to_lowercase()
                )
                .into());
            }
            (None, None) => UTF_8,
        };
        let mut text = Self {
            file,
            path: path.to_owned(),
            encoding,
            decoder: encoding.new_decoder_with_bom_removal(),
            text: String::new(),
            at: 0,
            line: 1,
            is_over: false,
            bytes: 0,
            length: known.len(),
            mark: 0,
        };
        text.again()?;
        Ok(text)
    }

    pub fn encoding(&self) -> &'static str {
        self.encoding.name()
    }

    /// Back to the beginning.
    pub fn again(&mut self) -> io::Result<()> {
        self.file.rewind()?;
        self.decoder = self.encoding.new_decoder_with_bom_removal();
        self.text.clear();
        self.at = 0;
        self.line = 1;
        self.is_over = false;
        self.bytes = 0;
        self.mark = 0xcbf2_9ce4_8422_2325;
        Ok(())
    }

    /// Of everything that was read. Two equal ones at the end mean that the file was the same.
    pub fn mark(&self) -> (u64, u64) {
        (self.bytes, self.mark)
    }

    /// What is there and nobody has used yet.
    pub fn rest(&self) -> &str {
        &self.text[self.at..]
    }

    pub fn is_over(&self) -> bool {
        self.is_over
    }

    /// Goes on behind these bytes of the rest.
    pub fn used(&mut self, length: usize) {
        let used = &self.text[self.at..self.at + length];
        self.line += lines(used);
        self.at += length;
    }

    /// Reads on. Does nothing at the end of the file.
    pub fn more(&mut self) -> Result<(), Failure> {
        if self.is_over {
            return Ok(());
        }
        self.text.drain(..self.at);
        self.at = 0;
        if self.text.len() > MOST {
            return Err(format!(
                "the row that begins in line {} has more than {} MB. A quote may lack its end there",
                self.line,
                MOST / 1024 / 1024
            )
            .into());
        }
        // Twice as much each time, because whoever needs more begins again with the row.
        let mut raw = vec![0; PIECE.max(self.text.len())];
        let mut length = 0;
        while length < raw.len() {
            match self.file.read(&mut raw[length..])? {
                0 => {
                    self.is_over = true;
                    break;
                }
                more => length += more,
            }
        }
        let raw = &raw[..length];
        self.bytes += raw.len() as u64;
        for byte in raw {
            self.mark = (self.mark ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
        self.decode(raw)
    }

    fn decode(&mut self, mut raw: &[u8]) -> Result<(), Failure> {
        let before = self.text.len();
        loop {
            let room = self
                .decoder
                .max_utf8_buffer_length_without_replacement(raw.len());
            self.text.reserve(room.unwrap_or(raw.len() * 3 + 16));
            let (result, read) = self.decoder.decode_to_string_without_replacement(
                raw,
                &mut self.text,
                self.is_over,
            );
            raw = &raw[read..];
            match result {
                DecoderResult::InputEmpty => break,
                DecoderResult::OutputFull => {}
                DecoderResult::Malformed(..) => {
                    return Err(self.not_in_encoding(self.text.len()));
                }
            }
        }
        let is_unicode = [UTF_8, UTF_16LE, UTF_16BE].contains(&self.encoding);
        if !is_unicode && let Some(at) = self.text[before..].find(is_odd) {
            return Err(self.not_in_encoding(before + at));
        }
        Ok(())
    }

    fn not_in_encoding(&self, at: usize) -> Failure {
        let line = self.line + lines(&self.text[..at]);
        let name = self.encoding.name();
        let wrong = format!("line {line} has a character that isn't {name}");
        // A file that can't be read a second time has said so before.
        let likely = File::open(&self.path)
            .ok()
            .and_then(|file| in_each_encoding(file, self.encoding));
        let Some((shown, texts)) = likely else {
            return format!("{wrong}. --encoding says what it is").into();
        };
        let line = if shown == line {
            "it".to_owned()
        } else {
            format!("line {shown}")
        };
        let mut message = format!("{wrong}. Which of these is {line} as it should be?");
        for (encodings, text) in texts {
            message += &format!("\n  --encoding {:<14}{text}", encodings[0]);
            if encodings.len() > 1 {
                message += &format!("   (also {})", encodings[1..].join(", "));
            }
        }
        message.into()
    }
}

/// The names of encodings in which a line is the same, and the line.
type Look = (Vec<String>, String);

/// One line of the file in each of the likely encodings: the first one in which they differ most.
/// Its number comes with it.
fn in_each_encoding(file: File, wrong: &'static Encoding) -> Option<(u64, Vec<Look>)> {
    let mut start = Vec::new();
    file.take(LOOK_AT).read_to_end(&mut start).ok()?;
    let mut best: Option<(u64, Vec<Look>)> = None;
    let mut rest = &start[..];
    let mut line = 1;
    while !rest.is_empty() {
        let end = rest.iter().position(|byte| matches!(byte, b'\n' | b'\r'));
        let row = &rest[..end.unwrap_or(rest.len())];
        if std::str::from_utf8(row).is_err() || (wrong != UTF_8 && !row.is_ascii()) {
            let looks = looks(row, wrong);
            if looks.len() > best.as_ref().map_or(0, |(_, looks)| looks.len()) {
                best = Some((line, looks));
            }
        }
        let Some(end) = end else { break };
        let length = if rest[end..].starts_with(b"\r\n") {
            2
        } else {
            1
        };
        rest = &rest[end + length..];
        line += 1;
    }
    best
}

fn looks(row: &[u8], wrong: &'static Encoding) -> Vec<Look> {
    // A few characters around the first that isn't plain.
    let odd = row.iter().position(|byte| !byte.is_ascii()).unwrap_or(0);
    let start = odd.saturating_sub(12);
    let piece = &row[start..row.len().min(start + 40)];
    let mut looks: Vec<Look> = Vec::new();
    for encoding in LIKELY.into_iter().filter(|encoding| *encoding != wrong) {
        let Some(text) = encoding.decode_without_bom_handling_and_without_replacement(piece) else {
            continue;
        };
        if text.contains(is_odd) {
            continue;
        }
        let name = encoding.name().to_lowercase();
        let text = printable(&text);
        match looks.iter_mut().find(|(_, known)| *known == text) {
            Some((names, _)) => names.push(name),
            None => looks.push((vec![name], text)),
        }
    }
    looks
}

/// The old encodings of Windows have a few bytes that mean nothing, and these come out.
fn is_odd(c: char) -> bool {
    ('\u{80}'..='\u{9f}').contains(&c)
}

/// Line breaks of all three kinds: `\n`, `\r\n` and `\r`.
fn lines(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut count = 0;
    for (at, byte) in bytes.iter().enumerate() {
        match byte {
            b'\n' => count += 1,
            b'\r' if bytes.get(at + 1) != Some(&b'\n') => count += 1,
            _ => {}
        }
    }
    count
}
