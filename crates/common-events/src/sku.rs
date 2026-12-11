//! The product identifier used everywhere: an ASIN-style code such as `B0CHX1W1XY`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A product's identifier: 10 characters, digits and upper-case letters (Amazon's ASIN format,
/// `B0` followed by eight more for anything that isn't a book).
///
/// Stored inline (`Copy`, no allocation) because it is a key in nearly every map, index and
/// document in the warehouse. Serialised as a plain string, in JSON and in MongoDB alike.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sku([u8; Sku::LEN]);

impl Sku {
    pub const LEN: usize = 10;

    /// A made-up SKU for tests and examples: `B0` and the number, zero-padded to eight digits.
    pub fn example(n: u32) -> Self {
        format!("B0{:08}", n % 100_000_000)
            .parse()
            .expect("always ten digits or letters")
    }

    pub fn as_str(&self) -> &str {
        // Only ASCII digits and letters ever get in (see `from_str`).
        std::str::from_utf8(&self.0).expect("a SKU is ASCII")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSku(String);

impl fmt::Display for InvalidSku {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a SKU (expected 10 digits or upper-case letters, like B0CHX1W1XY)",
            self.0
        )
    }
}

impl std::error::Error for InvalidSku {}

impl FromStr for Sku {
    type Err = InvalidSku;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        if bytes.len() != Self::LEN
            || !bytes
                .iter()
                .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        {
            return Err(InvalidSku(s.to_owned()));
        }
        let mut out = [0; Self::LEN];
        out.copy_from_slice(bytes);
        Ok(Self(out))
    }
}

impl TryFrom<&str> for Sku {
    type Error = InvalidSku;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for Sku {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Sku {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sku({})", self.as_str())
    }
}

impl Serialize for Sku {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Sku {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl From<Sku> for bson::Bson {
    fn from(sku: Sku) -> Self {
        bson::Bson::String(sku.as_str().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints_an_asin() {
        let sku: Sku = "B0CHX1W1XY".parse().unwrap();
        assert_eq!(sku.to_string(), "B0CHX1W1XY");
        assert_eq!(serde_json_like(&sku), "B0CHX1W1XY");
    }

    #[test]
    fn rejects_anything_else() {
        for bad in [
            "",
            "B0CHX1W1X",
            "B0CHX1W1XYZ",
            "b0chx1w1xy",
            "B0CHX1W1X-",
            "B0CHX1W1XÉ",
        ] {
            assert!(bad.parse::<Sku>().is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn is_a_string_in_mongodb() {
        let sku: Sku = "B0CHX1W1XY".parse().unwrap();
        assert_eq!(
            bson::Bson::from(sku),
            bson::Bson::String("B0CHX1W1XY".into())
        );
        assert_eq!(bson::to_bson(&sku).unwrap(), bson::Bson::from(sku));
        let back: Sku = bson::from_bson(bson::Bson::from(sku)).unwrap();
        assert_eq!(back, sku);
    }

    fn serde_json_like(sku: &Sku) -> String {
        match bson::to_bson(sku).unwrap() {
            bson::Bson::String(s) => s,
            other => panic!("expected a string, got {other:?}"),
        }
    }
}
