//! Serde helpers. Durations are serialised as **seconds** (a JSON float)
//! everywhere in the contracts: `#[serde(with = "secs")]` for `Duration`,
//! `#[serde(with = "opt_secs")]` for `Option<Duration>` (`null` = `None`).

/// `Duration` ⇄ seconds as `f64`. Rejects negative and non-finite values.
pub mod secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let x = f64::deserialize(d)?;
        Duration::try_from_secs_f64(x).map_err(|_| serde::de::Error::custom(format!("invalid duration {x} s")))
    }
}

/// `Option<Duration>` ⇄ seconds as `f64` or `null`. Use with
/// `#[serde(default, with = "opt_secs")]` so a missing field is `None`.
pub mod opt_secs {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_some(&d.as_secs_f64()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        match Option::<f64>::deserialize(d)? {
            None => Ok(None),
            Some(x) => Duration::try_from_secs_f64(x)
                .map(Some)
                .map_err(|_| serde::de::Error::custom(format!("invalid duration {x} s"))),
        }
    }
}
