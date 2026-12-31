use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::{collections::BTreeMap, fmt};

pub const VERSION: &str = "2026-07-28";
pub enum Method {
    Discover,
    List,
    Call { name: String, arguments: String },
}

pub struct Rpc {
    id: Value,
    method: Method,
    supports_form: bool,
    answer: Option<(String, bool)>,
}
impl Rpc {
    /// The JSON-RPC ID, preserving the distinction between integers and strings.
    pub fn id(&self) -> &Value {
        &self.id
    }

    pub fn supports_form(&self) -> bool {
        self.supports_form
    }

    /// Untrusted state and decision. Recheck the binding and require a fresh RPC ID.
    pub fn answer(&self) -> Option<(&str, bool)> {
        self.answer
            .as_ref()
            .map(|(state, yes)| (state.as_str(), *yes))
    }

    pub fn method(&self) -> &Method {
        &self.method
    }
}

// serde_json::Value would silently coalesce duplicate keys and change number
// representations. Keep each member in its original form until dispatch.
struct Members<'a>(BTreeMap<String, &'a RawValue>);
struct Object;
impl<'de> Visitor<'de> for Object {
    type Value = Members<'de>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut members = BTreeMap::new();
        while let Some((key, value)) = map.next_entry()? {
            if members.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate"));
            }
        }
        Ok(Members(members))
    }
}
impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_map(Object)
    }
}

pub(super) fn members(raw: &RawValue) -> Option<BTreeMap<String, &RawValue>> {
    let Members(fields) = serde_json::from_str(raw.get()).ok()?;
    Some(fields)
}

fn check_nested(raw: &RawValue, depth: usize) -> Option<()> {
    if depth > 16 {
        return None;
    }
    match raw.get().as_bytes()[0] {
        b'{' => {
            let fields = members(raw)?;
            for value in fields.values() {
                check_nested(value, depth + 1)?;
            }
        }
        b'[' => {
            for value in serde_json::from_str::<Vec<&RawValue>>(raw.get()).ok()? {
                check_nested(value, depth + 1)?;
            }
        }
        _ => {
            serde_json::from_str::<Value>(raw.get()).ok()?;
        }
    }
    Some(())
}

pub(super) fn text(raw: &RawValue) -> Option<String> {
    serde_json::from_str(raw.get()).ok()
}

fn metadata(raw: &RawValue) -> Option<(String, bool)> {
    check_nested(raw, 0)?;
    let fields = members(raw)?;
    let caps = fields.get("io.modelcontextprotocol/clientCapabilities")?;
    let supports_form = elicitation::supports_form(caps)?;
    if let Some(info) = fields.get("io.modelcontextprotocol/clientInfo") {
        let parts = members(info)?;
        text(parts.get("name")?)?;
        text(parts.get("version")?)?;
    }
    let version = text(fields.get("io.modelcontextprotocol/protocolVersion")?)?;
    Some((version, supports_form))
}

fn matches_name(value: &str, expected: &str) -> bool {
    if let Some(payload) = value
        .strip_prefix("=?base64?")
        .and_then(|s| s.strip_suffix("?="))
    {
        return STANDARD
            .decode(payload)
            .is_ok_and(|b| b == expected.as_bytes());
    }
    value.trim() == value && value == expected
}
fn error(id: Option<&Value>, status: u16, code: i32, message: &str) -> Reply {
    let mut body = json!({"jsonrpc":"2.0","error":{"code":code,"message":message}});
    if let Some(id) = id {
        body["id"] = id.clone()
    }
    json_response(status, body)
}

fn valid_id(id: &Value) -> bool {
    id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| s.len() <= 256)
}

impl Incoming {
    /// Parse after checking the bearer against the live staff authority. Reject form replies.
    pub fn parse(self) -> Result<Rpc, Reply> {
        self.parse_rpc(false)
    }

    /// Parse authenticated calls including form replies. Check [`Rpc::answer`]
    /// before dispatch so a reply cannot start a new call.
    pub fn parse_with_forms(self) -> Result<Rpc, Reply> {
        self.parse_rpc(true)
    }

    fn parse_rpc(self, allow_forms: bool) -> Result<Rpc, Reply> {
        let malformed = || error(None, 400, -32600, "Invalid request");
        let Members(mut fields) = serde_json::from_slice(self.request.body()).map_err(|e| {
            if e.is_syntax() || e.is_eof() {
                error(None, 400, -32700, "Parse error")
            } else {
                malformed()
            }
        })?;
        let id = fields
            .remove("id")
            .and_then(|raw| serde_json::from_str(raw.get()).ok())
            .filter(valid_id)
            .ok_or_else(malformed)?;
        let invalid = || error(Some(&id), 400, -32600, "Invalid request");
        let params_error = || error(Some(&id), 400, -32602, "Invalid params");
        let method = fields.remove("method").and_then(text).ok_or_else(invalid)?;
        let params = fields.remove("params").ok_or_else(params_error)?;
        if fields.remove("jsonrpc").and_then(text).as_deref() != Some("2.0") || !fields.is_empty() {
            return Err(invalid());
        }
        let Members(mut fields) = serde_json::from_str(params.get()).map_err(|_| params_error())?;
        let (version, supports_form) = fields
            .remove("_meta")
            .and_then(metadata)
            .ok_or_else(params_error)?;
        let name = mirrored_name(self.request.headers(), &id, &method, &version, &mut fields)?;
        let answer = if allow_forms
            && method == "tools/call"
            && let Some(responses) = fields.remove("inputResponses")
        {
            let state = fields
                .remove("requestState")
                .and_then(text)
                .filter(|s| !s.is_empty())
                .ok_or_else(params_error)?;
            let proceed = elicitation::decision(responses).ok_or_else(params_error)?;
            if !supports_form {
                return Err(elicitation::missing_form(&id));
            }
            Some((state, proceed))
        } else {
            None
        };
        let method = resolve(&id, &method, name, fields)?;
        Ok(Rpc {
            id,
            method,
            supports_form,
            answer,
        })
    }
}

fn mirrored_name(
    headers: &HeaderMap,
    id: &Value,
    method: &str,
    version: &str,
    fields: &mut BTreeMap<String, &RawValue>,
) -> Result<Option<String>, Reply> {
    let mismatch = || error(Some(id), 400, -32020, "Header mismatch");
    let params_error = || error(Some(id), 400, -32602, "Invalid params");
    if one(headers, "mcp-method") != Some(method)
        || one(headers, "mcp-protocol-version") != Some(version)
        || headers.keys().any(|h| h.as_str().starts_with("mcp-param-"))
    {
        return Err(mismatch());
    }
    if version != VERSION {
        if version.len() != 10
            || !version.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
        {
            return Err(params_error());
        }
        return Err(json_response(
            400,
            json!({
                "jsonrpc":"2.0","id":id,
                "error":{
                    "code":-32022,"message":"Unsupported protocol version",
                    "data":{"supported":[VERSION],"requested":version}
                }
            }),
        ));
    }
    let mirrored = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(key) = mirrored {
        let name = fields.remove(key).and_then(text).ok_or_else(params_error)?;
        if !one(headers, "mcp-name").is_some_and(|v| matches_name(v, &name)) {
            return Err(mismatch());
        }
        return Ok(Some(name));
    }
    if headers.contains_key("mcp-name") {
        return Err(mismatch());
    }
    Ok(None)
}

fn resolve(
    id: &Value,
    method: &str,
    name: Option<String>,
    mut fields: BTreeMap<String, &RawValue>,
) -> Result<Method, Reply> {
    let params_error = || error(Some(id), 400, -32602, "Invalid params");
    let method = match method {
        "server/discover" => Method::Discover,
        "tools/list" => Method::List,
        "tools/call" => {
            let name = name.ok_or_else(params_error)?;
            let arguments = match fields.remove("arguments") {
                Some(value) if value.get().starts_with('{') && check_nested(value, 0).is_some() => {
                    value.get()
                }
                None => "{}",
                _ => return Err(params_error()),
            };
            Method::Call {
                name,
                arguments: arguments.to_owned(),
            }
        }
        _ => return Err(error(Some(id), 404, -32601, "Method not found")),
    };
    if !fields.is_empty() {
        return Err(params_error());
    }

    Ok(method)
}

impl Rpc {
    pub fn discover(self) -> Reply {
        self.success(json!({
            "resultType":"complete","supportedVersions":[VERSION],"capabilities":{"tools":{}},
            "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"baskrel-mcp","version":env!("CARGO_PKG_VERSION")}}
        }))
    }

    /// Use only an authorized registry result after the transaction commits.
    pub fn success(self, result: Value) -> Reply {
        json_response(200, json!({"jsonrpc":"2.0","id":self.id,"result":result}))
    }

    pub fn error(self, e: baskrel_mcp::Error) -> Reply {
        use baskrel_mcp::Error;
        match e {
            Error::UnknownTool => error(Some(&self.id), 200, -32602, "Unknown tool"),
            Error::InvalidArguments => self.success(json!({
                "resultType":"complete","isError":true,
                "content":[{"type":"text","text":"Check the tool arguments against the current schema."}]
            })),
            Error::Denied(_) => error(Some(&self.id), 403, -32000, "Access denied"),
            // InvalidDefinition, Unavailable and any later error reveal nothing.
            _ => error(Some(&self.id), 503, -32603, "Service unavailable"),
        }
    }
}
