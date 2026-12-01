//! SHA-256 content digests, written as `sha256:<64 lowercase hex>`.

use std::fmt;
use std::str::FromStr;

const PREFIX: &str = "sha256:";

/// Returned when a digest string cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DigestError {
    /// The string does not start with `sha256:`.
    #[error("digest must start with \"sha256:\"")]
    MissingPrefix,
    /// The hex part is not exactly 64 characters.
    #[error("sha256 digest must have 64 hex characters, found {0}")]
    WrongLength(usize),
    /// The hex part contains a character outside `0-9a-f`.
    #[error("sha256 digest contains a non-lowercase-hex character")]
    InvalidHex,
}

/// A SHA-256 digest of content, as used for blobs (whitepaper section 4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    /// Wraps raw digest bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the raw digest bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

impl FromStr for Sha256Digest {
    type Err = DigestError;

    fn from_str(s: &str) -> Result<Self, DigestError> {
        let hex = s.strip_prefix(PREFIX).ok_or(DigestError::MissingPrefix)?;
        if hex.len() != 64 {
            return Err(DigestError::WrongLength(hex.len()));
        }
        let mut out = [0u8; 32];
        for (i, pair) in hex.as_bytes().chunks(2).enumerate() {
            let hi = nibble(pair[0]).ok_or(DigestError::InvalidHex)?;
            let lo = nibble(pair[1]).ok_or(DigestError::InvalidHex)?;
            out[i] = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(PREFIX)?;
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn parses_valid_digest_and_round_trips() {
        let s = format!("sha256:{HEX}");
        let d: Sha256Digest = s.parse().unwrap();
        assert_eq!(d.to_string(), s);
        assert_eq!(d.as_bytes()[0], 0xe3);
    }

    #[test]
    fn rejects_wrong_length() {
        assert_eq!(
            "sha256:abcd".parse::<Sha256Digest>(),
            Err(DigestError::WrongLength(4))
        );
    }

    #[test]
    fn rejects_wrong_prefix() {
        let s = format!("sha512:{HEX}");
        assert_eq!(s.parse::<Sha256Digest>(), Err(DigestError::MissingPrefix));
    }

    #[test]
    fn rejects_uppercase_hex() {
        let s = format!("sha256:{}", HEX.to_uppercase());
        assert_eq!(s.parse::<Sha256Digest>(), Err(DigestError::InvalidHex));
    }
}
