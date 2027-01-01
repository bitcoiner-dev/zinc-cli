//! Parse agent-controlled JSON once, rejecting duplicate fields at every level.
//! A client, a reviewer and the dispatcher must agree on a single recipient and amount.
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Strict).map(Self)
    }
}

struct Strict;
impl<'de> Visitor<'de> for Strict {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unambiguous JSON")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("invalid number"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            items.push(v);
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if fields.contains_key(&k) {
                return Err(de::Error::custom("duplicate JSON field"));
            }
            let Unique(v) = map.next_value()?;
            fields.insert(k, v);
        }
        Ok(Value::Object(fields))
    }
}

pub(crate) fn parse(input: &str) -> serde_json::Result<Value> {
    serde_json::from_str::<Unique>(input).map(|v| v.0)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn refuses_ambiguous_fields_before_replay_or_authorization() {
        for input in [
            r#"{"to":"a","to":"b"}"#,
            r#"{"params":{"arguments":{"sign_only":true,"sign_only":false}}}"#,
            r#"{"transfers":[{"amount_raw":"1","amount_\u0072aw":"2"}]}"#,
        ] {
            assert!(parse(input).is_err());
        }
        let valid = r#"{"transfers":[{"amount_raw":"9007199254740993"}],"fee_rate":1.25,"n":3,"ok":true,"empty":null}"#;
        assert_eq!(
            parse(valid).unwrap(),
            serde_json::from_str::<serde_json::Value>(valid).unwrap()
        );
    }
}
