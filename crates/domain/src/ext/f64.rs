use serde::{Deserialize, Deserializer, Serializer, de};
use serde_json::value::RawValue;

/// Stores an `f64`, or an `Option` of one, as text:
/// `#[serde(with = "ExactF64")]`.
///
/// `serde_json` reads some `f64` numbers back with another last bit, and its
/// `float_roundtrip` feature would change how every other crate of the build
/// reads numbers, model files included.
pub trait ExactF64: Sized {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error>;

    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error>;
}

impl ExactF64 for f64 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }

    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as Deserialize>::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

/// `None` is meant to be left out when stored, and doesn't read back from a
/// null.
impl ExactF64 for Option<f64> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Some(value) => ExactF64::serialize(value, serializer),
            None => serializer.serialize_none(),
        }
    }

    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <f64 as ExactF64>::deserialize(deserializer).map(Some)
    }
}

/// Reads an `f64`, or a list of them, stored as plain JSON numbers, with every
/// bit: `#[serde(deserialize_with = "ExactNumber::deserialize")]`. Reading a
/// time any other way can move a frame out of a confirmation window.
///
/// Works only where serde reads JSON text itself: not from a
/// `serde_json::Value`, nor inside a `flatten`, `untagged` or internally
/// tagged type.
pub(crate) trait ExactNumber: Sized {
    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error>;
}

impl ExactNumber for f64 {
    /// One too large for an `f64` is refused, as `serde_json` does: infinity
    /// couldn't be stored again.
    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = <Box<RawValue> as Deserialize>::deserialize(deserializer)?;
        let number: f64 = json.get().parse().map_err(de::Error::custom)?;
        if number.is_finite() {
            Ok(number)
        } else {
            Err(de::Error::custom("number out of range"))
        }
    }
}

impl ExactNumber for Vec<f64> {
    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Exact(#[serde(deserialize_with = "ExactNumber::deserialize")] f64);

        let numbers = <Vec<Exact> as Deserialize>::deserialize(deserializer)?;
        Ok(numbers.into_iter().map(|Exact(number)| number).collect())
    }
}

#[cfg(test)]
mod tests {
    use serde::Serialize;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Stored {
        #[serde(with = "ExactF64")]
        number: f64,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
        optional: Option<f64>,
    }

    #[test]
    fn a_number_is_stored_as_text_and_reads_back_equal() {
        let number = 0.1 + 0.2;
        for (optional, json) in [
            (
                Some(-1.0),
                r#"{"number":"0.30000000000000004","optional":"-1"}"#,
            ),
            (None, r#"{"number":"0.30000000000000004"}"#),
        ] {
            let stored = Stored { number, optional };
            assert_eq!(serde_json::to_string(&stored).unwrap(), json);
            assert_eq!(serde_json::from_str::<Stored>(json).unwrap(), stored);
        }
    }

    #[test]
    fn what_is_not_a_number_in_text_is_refused() {
        for json in [
            r#"{"number":"abc"}"#,
            r#"{"number":0.5}"#,
            r#"{"number":"1","optional":null}"#,
        ] {
            assert!(serde_json::from_str::<Stored>(json).is_err(), "{json}");
        }
    }
}
