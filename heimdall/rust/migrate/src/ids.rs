//! Space Engineers entity and identity IDs are 64-bit. JSON readers such as
//! browsers lose precision above 2^53, so reports write them as strings.

use serde::Serializer;
use std::collections::BTreeMap;

pub fn ser<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

pub fn ser_opt<S: Serializer>(value: &Option<i64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.serialize_str(&value.to_string()),
        None => serializer.serialize_none(),
    }
}

pub fn ser_vec<S: Serializer>(values: &[i64], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(values.iter().map(i64::to_string))
}

pub fn ser_map<S: Serializer>(map: &BTreeMap<i64, u32>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_map(map.iter().map(|(key, value)| (key.to_string(), *value)))
}
