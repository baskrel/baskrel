use baskrel_access::Challenge;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Field names and source labels come from the application. The only
/// free-text variant keeps a visible trust label in both delivery formats.
pub type Output<P> = BTreeMap<&'static str, Field<P>>;
pub enum Field<P> {
    Restricted { permission: P, value: Box<Field<P>> },
    Integer(i64),
    Flag(bool),
    Untrusted { source: &'static str, text: String },
}

impl<P: Ord> Field<P> {
    fn project(self, grants: &BTreeSet<P>) -> Option<Value> {
        match self {
            Self::Integer(n) => Some(Value::from(n)),
            Self::Flag(flag) => Some(Value::Bool(flag)),
            Self::Untrusted { source, text } => {
                Some(json!({"source":source,"untrusted":true,"text":text}))
            }
            Self::Restricted { permission, value } if grants.contains(&permission) => {
                value.project(grants)
            }
            Self::Restricted { .. } => None,
        }
    }
}

pub struct Reply {
    result: Value,
    challenge: Option<Challenge>,
}

impl Reply {
    /// The only data to include in the tools/call result.
    pub fn result(&self) -> &Value {
        &self.result
    }

    /// Server-only reference for the trusted approval flow. Never serialize
    /// this value to the model or use it as a public QR reference.
    pub fn challenge(&self) -> Option<Challenge> {
        self.challenge
    }

    pub fn ready<P: Ord>(fields: Output<P>, grants: &BTreeSet<P>) -> Self {
        let data = fields
            .into_iter()
            .filter_map(|(key, field)| Some((key.to_owned(), field.project(grants)?)))
            .collect();
        Self::new(Value::Object(data), None)
    }

    /// Format a server-generated status without projecting any business records.
    pub fn status(data: Value) -> Value {
        Self::new(data, None).result
    }

    pub(super) fn pending(challenge: Challenge) -> Self {
        Self::new(json!({"status":"approval_required"}), Some(challenge))
    }

    fn new(data: Value, challenge: Option<Challenge>) -> Self {
        let fallback = data.to_string();
        let result = json!({
            "resultType":"complete",
            "content":[{"type":"text","text":fallback}],
            "structuredContent":data,
            "isError":false
        });
        Self { result, challenge }
    }
}
