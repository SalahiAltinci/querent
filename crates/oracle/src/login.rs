//! Signing in with a password, which never travels itself.
//!
//! The server sends one half of a key, encrypted with what it has stored of the password. Both
//! halves together encrypt the password for the way to the server. So a server has to know the
//! password already before it can read it. For passwords that were set before version 12, Oracle
//! uses SHA-1 and MD5 here, and there is nothing else to agree on.

use std::collections::HashMap;

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::NoPadding};
use md5::{Digest, Md5};
use querent_core::{Error, ErrorKind, Secret};
use ring::{
    digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA512, digest},
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
};

use crate::{
    buffer::{Read, Reader, Writer},
    call,
    capabilities::UTF8,
};

const PHASE_ONE: u8 = 118;
const PHASE_TWO: u8 = 115;
const LOGON: u64 = 0x001;
const WITH_PASSWORD: u64 = 0x100;

/// What the server has stored of the password.
const VERIFIER_11: [u32; 2] = [0xb152, 0x1b25];
const VERIFIER_12: u32 = 0x4815;

/// Oracle uses 4,096 for the first and 3 for the second. More would only keep the engine busy.
const MOST_ROUNDS: u32 = 100_000;

pub struct Login<'a> {
    pub user: &'a str,
    pub password: Option<&'a Secret>,
    /// How the session shows up in `v$session`.
    pub program: &'static str,
}

/// What the server says about itself and the session.
#[derive(Default)]
pub struct Answer {
    values: HashMap<String, String>,
    verifier: u32,
}

impl Answer {
    fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }

    /// Reads the message with the answer to one of the two requests.
    pub fn read(reader: &mut Reader<'_>) -> Read<Self> {
        let mut answer = Self::default();
        for _ in 0..reader.number16()? {
            let name = reader.counted_text()?;
            let value = reader.counted_text()?;
            let kind = reader.number32()?;
            if name == "AUTH_VFR_DATA" {
                answer.verifier = kind;
            }
            answer.values.insert(name, value);
        }
        Ok(answer)
    }

    /// Such as `[23, 26, 4, 0, 0]`.
    pub fn version(&self) -> [u32; 5] {
        let number: u32 = self.get("AUTH_VERSION_NO").parse().unwrap_or(0);
        // The digits were divided in another way before version 18.
        if number >> 24 >= 18 {
            [
                number >> 24,
                number >> 16 & 0xff,
                number >> 12 & 0x0f,
                number >> 4 & 0xff,
                number & 0x0f,
            ]
        } else {
            [
                number >> 24,
                number >> 20 & 0x0f,
                number >> 12 & 0x0f,
                number >> 8 & 0x0f,
                number & 0x0f,
            ]
        }
    }
}

fn pair(request: &mut Writer, name: &str, value: &str, flags: u64) {
    request
        .counted_bytes(name.as_bytes())
        .counted_bytes(value.as_bytes())
        .number(flags);
}

fn request(fields: u8, phase: u8, mode: u64, user: &str, pairs: usize) -> Writer {
    let mut request = call::function(fields, phase);
    request
        .u8(u8::from(!user.is_empty()))
        .length(user.len())
        .number(mode)
        .u8(1)
        .length(pairs)
        .u8(1)
        .u8(1);
    if !user.is_empty() {
        request.bytes(user.as_bytes());
    }
    request
}

pub fn phase_one(fields: u8, login: &Login<'_>) -> Vec<u8> {
    let process = std::process::id().to_string();
    let pairs = [
        ("AUTH_TERMINAL", "unknown"),
        ("AUTH_PROGRAM_NM", login.program),
        // The name of the computer and its user would be personal, and nobody has asked for them.
        ("AUTH_MACHINE", "unknown"),
        ("AUTH_PID", &process),
        ("AUTH_SID", "unknown"),
    ];
    let mut request = request(fields, PHASE_ONE, LOGON, login.user, pairs.len());
    for (name, value) in pairs {
        pair(&mut request, name, value, 0);
    }
    request.bytes
}

/// The second request, and what is needed to check the answer to it.
pub fn phase_two(
    fields: u8,
    login: &Login<'_>,
    answer: &Answer,
    time_zone: &str,
) -> Result<(Vec<u8>, SessionKey), Error> {
    let password = login.password.ok_or_else(|| {
        Error::new(
            ErrorKind::Profile,
            format!(
                "the server asks for a password of {}, but the connection has none",
                login.user
            ),
        )
    })?;
    let mut fresh = Fresh::default();
    SystemRandom::new()
        .fill(&mut fresh.0)
        .map_err(|_| Error::new(ErrorKind::Internal, "this system has no random numbers"))?;
    let proof = prove(password.expose().as_bytes(), answer, &fresh)?;

    let session = format!("ALTER SESSION SET TIME_ZONE='{time_zone}'\0");
    let charset = UTF8.to_string();
    let mut pairs = vec![("AUTH_SESSKEY", proof.half.as_str(), 1)];
    if let Some(speedy) = &proof.speedy {
        pairs.push(("AUTH_PBKDF2_SPEEDY_KEY", speedy, 0));
    }
    pairs.extend([
        ("AUTH_PASSWORD", proof.password.as_str(), 0),
        ("SESSION_CLIENT_CHARSET", &charset, 0),
        ("SESSION_CLIENT_DRIVER_NAME", "querent", 0),
        ("SESSION_CLIENT_VERSION", "1048576", 0),
        ("AUTH_ALTER_SESSION", &session, 1),
    ]);
    let mode = LOGON | WITH_PASSWORD;
    let mut request = request(fields, PHASE_TWO, mode, login.user, pairs.len());
    for (name, value, flags) in pairs {
        pair(&mut request, name, value, flags);
    }
    Ok((request.bytes, proof.key))
}

/// Encrypts what the two sides tell each other while signing in.
pub struct SessionKey(Vec<u8>);

impl SessionKey {
    /// Whether the answer to the second request comes from somebody who knows the password.
    pub fn is_server(&self, answer: &Answer) -> bool {
        unhex(answer.get("AUTH_SVR_RESPONSE"))
            .and_then(|proof| decrypt(&self.0, &proof))
            .is_some_and(|proof| proof.get(16..32) == Some(b"SERVER_TO_CLIENT"))
    }
}

/// Random bytes for one login. The last 16 each go in front of a text that is encrypted.
struct Fresh([u8; 80]);

impl Default for Fresh {
    fn default() -> Self {
        Self([0; 80])
    }
}

struct Proof {
    /// Our half of the key.
    half: String,
    password: String,
    /// Spares a server of version 12 and later the slow part of the work.
    speedy: Option<String>,
    key: SessionKey,
}

fn prove(password: &[u8], answer: &Answer, fresh: &Fresh) -> Result<Proof, Error> {
    let unusable = || {
        Error::new(
            ErrorKind::Unreachable,
            "the server began the password exchange in a way that makes no sense",
        )
    };
    let bytes = |name: &str| unhex(answer.get(name)).ok_or_else(unusable);
    let salt = bytes("AUTH_VFR_DATA")?;
    let is_12 = answer.verifier == VERIFIER_12;
    let mut stretched = [0; 64];
    let stored = if is_12 {
        let mut salt_for_password = salt.clone();
        salt_for_password.extend(b"AUTH_PBKDF2_SPEEDY_KEY");
        let rounds = rounds(answer, "AUTH_PBKDF2_VGEN_COUNT")?;
        stretch(password, &salt_for_password, rounds, &mut stretched);
        let whole = digest(&SHA512, &[&stretched[..], &salt].concat());
        whole.as_ref()[..32].to_vec()
    } else if VERIFIER_11.contains(&answer.verifier) {
        let whole = digest(&SHA1_FOR_LEGACY_USE_ONLY, &[password, &salt].concat());
        let mut stored = whole.as_ref().to_vec();
        stored.resize(24, 0);
        stored
    } else {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "the server has stored the password in a way that Querent doesn't know \
                 (0x{:x}). Setting the password again helps, if the server is of version 12 or \
                 later",
                answer.verifier
            ),
        ));
    };
    let key_size = if is_12 { 32 } else { 24 };

    let theirs = decrypt(&stored, &bytes("AUTH_SESSKEY")?).ok_or_else(unusable)?;
    let ours = fresh.0.get(..theirs.len()).ok_or_else(unusable)?;
    let key = if theirs.len() == 48 {
        let mixed: Vec<u8> = (16..40).map(|at| theirs[at] ^ ours[at]).collect();
        let mut key = Md5::digest(&mixed[..16]).to_vec();
        key.extend(Md5::digest(&mixed[16..]));
        key.truncate(24);
        key
    } else {
        let (Some(ours), Some(theirs)) = (ours.get(..key_size), theirs.get(..key_size)) else {
            return Err(unusable());
        };
        let both = hex(&[ours, theirs].concat());
        let salt = bytes("AUTH_PBKDF2_CSK_SALT")?;
        let rounds = rounds(answer, "AUTH_PBKDF2_SDER_COUNT")?;
        let mut key = vec![0; 32];
        stretch(both.as_bytes(), &salt, rounds, &mut key);
        key.truncate(key_size);
        key
    };

    let prefix = &fresh.0[64..];
    // Filled up to whole blocks. Each byte of the filling says how long it is.
    let filling = 16 - password.len() % 16;
    let mut padded = [prefix, password].concat();
    padded.resize(padded.len() + filling, filling as u8);
    let encrypted = |key: &[u8], text: &[u8]| Some(hex(&encrypt(key, text)?));
    Ok(Proof {
        half: encrypted(&stored, ours).ok_or_else(unusable)?,
        password: encrypted(&key, &padded).ok_or_else(unusable)?,
        speedy: if is_12 {
            let speedy = [prefix, &stretched[..]].concat();
            Some(encrypted(&key, &speedy).ok_or_else(unusable)?)
        } else {
            None
        },
        key: SessionKey(key),
    })
}

fn rounds(answer: &Answer, name: &str) -> Result<std::num::NonZeroU32, Error> {
    let rounds: u32 = answer.get(name).parse().unwrap_or(0);
    std::num::NonZeroU32::new(rounds)
        .filter(|_| rounds <= MOST_ROUNDS)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                format!(
                    "the server asks for {rounds} rounds of hashing for the password. Querent \
                     does 1 to {MOST_ROUNDS}"
                ),
            )
        })
}

fn stretch(secret: &[u8], salt: &[u8], rounds: std::num::NonZeroU32, key: &mut [u8]) {
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA512, rounds, salt, secret, key);
}

/// Nothing when the length of the text or the key is impossible.
fn encrypt(key: &[u8], text: &[u8]) -> Option<Vec<u8>> {
    let iv = [0; 16];
    let mut output = vec![0; text.len()];
    match key.len() {
        24 => cbc::Encryptor::<aes::Aes192>::new_from_slices(key, &iv)
            .ok()?
            .encrypt_padded_b2b::<NoPadding>(text, &mut output)
            .ok()?,
        32 => cbc::Encryptor::<aes::Aes256>::new_from_slices(key, &iv)
            .ok()?
            .encrypt_padded_b2b::<NoPadding>(text, &mut output)
            .ok()?,
        _ => return None,
    };
    Some(output)
}

fn decrypt(key: &[u8], text: &[u8]) -> Option<Vec<u8>> {
    let iv = [0; 16];
    let mut output = vec![0; text.len()];
    match key.len() {
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(key, &iv)
            .ok()?
            .decrypt_padded_b2b::<NoPadding>(text, &mut output)
            .ok()?,
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &iv)
            .ok()?
            .decrypt_padded_b2b::<NoPadding>(text, &mut output)
            .ok()?,
        _ => return None,
    };
    Some(output)
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let digit = |value: u8| char::from(DIGITS[usize::from(value & 0xf)]);
    bytes
        .iter()
        .flat_map(|byte| [digit(byte >> 4), digit(*byte)])
        .collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    text.as_bytes()
        .chunks(2)
        .map(|pair| match pair {
            [high, low] => u8::try_from(digit(*high)? << 4 | digit(*low)?).ok(),
            _ => None,
        })
        .collect()
}
