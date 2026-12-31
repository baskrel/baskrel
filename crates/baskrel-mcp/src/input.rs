use super::{Error, valid_name};
use serde::{
    Deserializer,
    de::{self, MapAccess, Visitor},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

const MAX_SAFE: u64 = (1 << 53) - 1;

/// A closed object schema. All declared scalar fields are required.
pub enum Input {
    Positive(&'static str),
    Flag(&'static str),
    Text(&'static str, usize),
}
impl Input {
    fn name(&self) -> &'static str {
        match self {
            Self::Positive(k) | Self::Flag(k) | Self::Text(k, _) => k,
        }
    }
    fn schema(&self) -> Value {
        match self {
            Self::Positive(_) => json!({"type":"integer","minimum":1,"maximum":MAX_SAFE}),
            Self::Flag(_) => json!({"type":"boolean"}),
            Self::Text(_, max) => json!({"type":"string","maxLength":max}),
        }
    }
}

pub(super) fn validate(inputs: &[Input]) -> Result<(), Error> {
    let mut fields = BTreeSet::new();
    for i in inputs {
        if !valid_name(i.name()) || !fields.insert(i.name()) {
            return Err(Error::InvalidDefinition);
        }
    }
    Ok(())
}

pub(super) fn schema(inputs: &[Input]) -> Value {
    let properties: BTreeMap<_, _> = inputs.iter().map(|i| (i.name(), i.schema())).collect();
    let required: Vec<_> = properties.keys().collect();
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

pub struct Arguments(BTreeMap<&'static str, Value>);

impl Arguments {
    /// Stable ordering and typed scalars for request binding. Hash before storage.
    pub fn canonical(&self, name: &str) -> Result<Vec<u8>, Error> {
        serde_json::to_vec(&(name, &self.0)).map_err(|_| Error::InvalidArguments)
    }

    /// Policy-enabled mutations reserve these two fields as a pair.
    pub fn mutation(&self) -> Result<Option<(bool, &str)>, Error> {
        if !self.0.contains_key("preview") && !self.0.contains_key("request_key") {
            return Ok(None);
        }
        let preview = self.flag("preview")?;
        let key = self.text("request_key")?;
        if (!preview && key.is_empty())
            || key.len() > 128
            || !key.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Error::InvalidArguments);
        }
        Ok(Some((preview, key)))
    }

    pub fn positive(&self, key: &str) -> Result<u64, Error> {
        self.0
            .get(key)
            .and_then(Value::as_u64)
            .ok_or(Error::InvalidArguments)
    }
    pub fn flag(&self, key: &str) -> Result<bool, Error> {
        self.0
            .get(key)
            .and_then(Value::as_bool)
            .ok_or(Error::InvalidArguments)
    }
    pub fn text(&self, key: &str) -> Result<&str, Error> {
        self.0
            .get(key)
            .and_then(Value::as_str)
            .ok_or(Error::InvalidArguments)
    }

    pub(super) fn parse(inputs: &[Input], raw: &str) -> Result<Self, Error> {
        let mut decoder = serde_json::Deserializer::from_str(raw);
        let args = decoder
            .deserialize_map(Object(inputs))
            .map_err(|_| Error::InvalidArguments)?;
        decoder.end().map_err(|_| Error::InvalidArguments)?;
        Ok(args)
    }
}

// Reject duplicates before any conversion to a JSON object could erase them.
// Read only the declared primitive type. Never deserialize a nested document.
struct Object<'a>(&'a [Input]);
impl<'de> Visitor<'de> for Object<'_> {
    type Value = Arguments;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a tool argument object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Arguments, A::Error> {
        let mut result = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            let field = self
                .0
                .iter()
                .find(|i| i.name() == key)
                .ok_or_else(|| de::Error::custom("unknown argument"))?;
            if result.contains_key(field.name()) {
                return Err(de::Error::custom("duplicate argument"));
            }
            let value = match field {
                Input::Positive(_) => {
                    let n = map.next_value::<u64>()?;
                    if !(1..=MAX_SAFE).contains(&n) {
                        return Err(de::Error::custom("integer out of range"));
                    }
                    Value::from(n)
                }
                Input::Flag(_) => Value::from(map.next_value::<bool>()?),
                Input::Text(_, limit) => {
                    let text = map.next_value::<String>()?;
                    if text.chars().count() > *limit {
                        return Err(de::Error::custom("text too long"));
                    }
                    Value::String(text)
                }
            };
            result.insert(field.name(), value);
        }
        if result.len() != self.0.len() {
            return Err(de::Error::custom("missing argument"));
        }
        Ok(Arguments(result))
    }
}
