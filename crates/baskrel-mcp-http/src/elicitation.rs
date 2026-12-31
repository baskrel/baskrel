use super::{
    Reply, Rpc, json_response,
    rpc::{members, text},
};
use serde_json::{Value, json, value::RawValue};

pub(super) fn supports_form(caps: &RawValue) -> Option<bool> {
    let Some(raw) = members(caps)?.remove("elicitation") else {
        return Some(false);
    };
    let modes = members(raw)?;
    for mode in ["form", "url"] {
        if modes
            .get(mode)
            .is_some_and(|value| !value.get().starts_with('{'))
        {
            return None;
        }
    }
    Some(modes.is_empty() || modes.contains_key("form"))
}

fn only<'a>(raw: &'a RawValue, key: &str) -> Option<&'a RawValue> {
    let mut fields = members(raw)?;
    let value = fields.remove(key)?;
    fields.is_empty().then_some(value)
}

pub(super) fn decision(responses: &RawValue) -> Option<bool> {
    let mut fields = members(only(responses, "confirm")?)?;
    let proceed = match text(fields.remove("action")?)?.as_str() {
        "accept" => {
            let value = only(fields.remove("content")?, "proceed")?;
            serde_json::from_str(value.get()).ok()?
        }
        "decline" | "cancel" => false,
        _ => return None,
    };
    fields.is_empty().then_some(proceed)
}

pub(super) fn missing_form(id: &Value) -> Reply {
    json_response(
        400,
        json!({
            "jsonrpc":"2.0","id":id,
            "error":{
                "code":-32021,"message":"This tool requires form elicitation.",
                "data":{"requiredCapabilities":{"elicitation":{"form":{}}}}
            }
        }),
    )
}

impl Rpc {
    /// Send the authorized question after committing its short-lived state.
    pub fn ask(self, state: &str, message: &str) -> Reply {
        if !self.supports_form() {
            return missing_form(self.id());
        }
        self.success(json!({
            "resultType":"input_required","requestState":state,
            "inputRequests":{"confirm":{
                "method":"elicitation/create",
                "params":{
                    "mode":"form","message":message,
                    "requestedSchema":{
                        "type":"object","properties":{"proceed":{"type":"boolean"}},"required":["proceed"]
                    }
                }
            }}
        }))
    }
}
