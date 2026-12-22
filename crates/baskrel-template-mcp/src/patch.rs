use baskrel_mcp::Error;
use serde::{
    Deserializer, Serialize,
    de::{self, DeserializeOwned, MapAccess, Visitor},
};
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, fmt};

struct Changes;
impl<'de> Visitor<'de> for Changes {
    type Value = BTreeMap<String, &'de RawValue>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("top-level template changes")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut fields: M) -> Result<Self::Value, M::Error> {
        let mut result = BTreeMap::new();
        while let Some((key, value)) = fields.next_entry()? {
            if result.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate property"));
            }
        }
        Ok(result)
    }
}
pub(super) fn apply<T: Serialize + DeserializeOwned>(
    current: &Value,
    raw: &str,
) -> Result<Value, Error> {
    let invalid = |_| Error::InvalidArguments;
    if raw.len() > 65536 {
        return Err(Error::InvalidArguments);
    }
    let mut parser = serde_json::Deserializer::from_str(raw);
    let changes = parser.deserialize_map(Changes).map_err(invalid)?;
    parser.end().map_err(invalid)?;
    let mut fields: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(&current.to_string()).map_err(invalid)?;
    for (key, value) in changes {
        *fields.get_mut(&key).ok_or(Error::InvalidArguments)? = value.to_owned();
    }
    let typed: T =
        serde_json::from_str(&serde_json::to_string(&fields).map_err(invalid)?).map_err(invalid)?;
    serde_json::to_value(typed).map_err(invalid)
}
