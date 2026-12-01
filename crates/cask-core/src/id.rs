//! Typed identifiers. Each is 128 random bits, written as 32 lowercase hex characters.

use std::fmt;
use std::str::FromStr;

/// Returned when an identifier string is not 32 lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid id {input:?}: expected 32 lowercase hex characters")]
pub struct IdError {
    input: String,
}

/// Parses a 32-character lowercase hex string.
fn parse_hex32(input: &str) -> Result<String, IdError> {
    let ok = input.len() == 32
        && input
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if ok {
        Ok(input.to_owned())
    } else {
        Err(IdError {
            input: input.to_owned(),
        })
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

macro_rules! define_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(s: String) -> Result<Self, IdError> {
                parse_hex32(&s).map(Self)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl $name {
            /// Generates a new random identifier from the operating system's entropy source.
            pub fn new_random() -> Result<Self, getrandom::Error> {
                let mut bytes = [0u8; 16];
                getrandom::fill(&mut bytes)?;
                Ok(Self(to_hex(&bytes)))
            }

            /// Returns the identifier as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = IdError;
            fn from_str(s: &str) -> Result<Self, IdError> {
                parse_hex32(s).map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

define_id!(
    /// Identifies a container.
    ContainerId
);
define_id!(
    /// Identifies an image in the content store.
    ImageId
);
define_id!(
    /// Identifies a network.
    NetworkId
);
define_id!(
    /// Identifies a named volume.
    VolumeId
);
define_id!(
    /// Identifies one client operation as it crosses process boundaries (whitepaper section 4.10).
    RequestId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_ids_are_32_lowercase_hex() {
        let id = ContainerId::new_random().unwrap();
        assert_eq!(id.as_str().len(), 32);
        assert!(
            id.as_str()
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
    }

    #[test]
    fn random_ids_differ() {
        let a = RequestId::new_random().unwrap();
        let b = RequestId::new_random().unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn serde_round_trips_and_rejects_invalid() {
        let id: ImageId = "0123456789abcdef0123456789abcdef".parse().unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"0123456789abcdef0123456789abcdef\"");
        let back: ImageId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
        assert!(serde_json::from_str::<ImageId>("\"not-an-id\"").is_err());
    }

    #[test]
    fn parse_accepts_valid_and_rejects_bad_input() {
        let good = "0123456789abcdef0123456789abcdef";
        assert_eq!(good.parse::<ImageId>().unwrap().to_string(), good);
        assert!(
            "0123456789ABCDEF0123456789ABCDEF"
                .parse::<ImageId>()
                .is_err()
        );
        assert!("abc".parse::<ImageId>().is_err());
        assert!(
            "g123456789abcdef0123456789abcdef"
                .parse::<ImageId>()
                .is_err()
        );
    }
}
