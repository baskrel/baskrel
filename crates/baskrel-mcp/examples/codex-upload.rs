//! Synthetic stdio interoperability test only. One process, one trusted fixture
//! supplied at launch and one test identity. Never install as a staff server.
use baskrel_access::{
    Access, Actor, Challenge, Operation, Permission, Profile, Protection, Verifier,
};
use baskrel_mcp::{Error, Registry, Staff, upload::Upload};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::BTreeSet,
    io::{self, BufRead, Read},
    time::Instant,
};

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
struct Stage;
impl Permission for Stage {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
#[derive(PartialEq, Eq)]
struct FileFor(u64);
impl Operation for FileFor {
    type Permission = Stage;
    fn permission(&self) -> Stage {
        Stage
    }
    fn target(&self) -> u64 {
        self.0
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Stage>) -> bool {
        self.0 == 42
    }
}
struct NoApprovals;
impl Verifier for NoApprovals {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

#[derive(Deserialize)]
struct Call<'a> {
    name: &'a str,
    #[serde(borrow)]
    arguments: &'a RawValue,
}
fn success(value: Value) -> Value {
    json!({"structuredContent":value,"content":[{"type":"text","text":value.to_string()}]})
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let now = Instant::now();
    let upload = Upload {
        name: "attachments.upload",
        description: "Stage the selected test file",
        permission: Stage,
        max_bytes: 68,
        command: FileFor,
    };
    let mut access = Access::bootstrap(1, 1, [Stage], 1, NoApprovals);
    let session = access
        .sign_in(
            Actor {
                store: 1,
                person: 1,
                client: 1,
                profile: Profile::Admin,
            },
            0,
            60_000,
        )
        .unwrap();
    let source = std::fs::File::open(std::env::args_os().nth(1).expect("fixture required"))?;
    let mut slot = Some(upload.attach(session, 42, 0, 60_000, source).unwrap());
    let registry = Registry::new([upload.discovery::<()>()]).unwrap();

    let mut stdin = io::stdin().lock();
    loop {
        let mut line = String::new();
        if (&mut stdin).take(65537).read_line(&mut line)? == 0 || line.len() > 65536 {
            break;
        }
        #[derive(Deserialize)]
        struct Message<'a> {
            id: Option<Value>,
            method: &'a str,
            #[serde(borrow)]
            params: Option<&'a RawValue>,
        }
        let req: Message = serde_json::from_str(&line)?;
        let Some(id) = req.id else { continue };
        let now_ms = now.elapsed().as_millis() as i64;
        let staff = Staff {
            access: Some(&mut access),
            session,
            now_ms,
            expires_ms: 60_000,
        };
        let result = match req.method {
            "initialize" => {
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}})
            }
            "tools/list" => {
                let mut list = registry.list(staff).unwrap();
                list["tools"].as_array_mut().unwrap().push(json!({"name":"attachments.current","description":"Get the test attachment reference","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}));
                json!({"tools":list["tools"]})
            }
            "tools/call" => {
                let call: Call = serde_json::from_str(req.params.unwrap().get())?;
                let response=match call.name{
                    "attachments.current" if call.arguments.get()=="{}" && now_ms<60_000=>slot.as_ref().map(|file|success(json!({"attachment":file.id()}))),
                    "attachments.upload"=>upload.stage(staff,call.arguments.get(),&mut slot,async |_,_,bytes|{
                        let hex:String=bytes.iter().map(|b|format!("{b:02x}")).collect();
                        if hex!="89504e470d0a1a0a0000000d4948445200000001000000010804000000b51c0c020000000b4944415478da6364f80f00010501012718e3660000000049454e44ae426082" {return Err(Error::Unavailable);}
                        Ok(7)
                    }).await.ok().map(|reply|reply.result().clone()),
                    _=>None,
                };
                response.unwrap_or_else(
                    || json!({"isError":true,"content":[{"type":"text","text":"Unavailable"}]}),
                )
            }
            _ => {
                println!(
                    "{}",
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported method"}})
                );
                continue;
            }
        };
        println!("{}", json!({"jsonrpc":"2.0","id":id,"result":result}));
    }
    Ok(())
}
