//! Typed MCP template editing. Only the trusted host supplies layouts, policy,
//! sample renderers, locked revisions and the authenticated session.
#![forbid(unsafe_code)]
use baskrel_access::{Actor, Authorized, Operation, Permission, Protection, Verifier};
use baskrel_mcp::{Arguments, Error, Field, Input, Output, Registry, Reply, Staff, Tool};
use baskrel_previews::{Document, Vault};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeSet;

pub mod content;
mod patch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Kind {
    Invoice,
    Email,
    Receipt,
    PageBlock,
    Banner,
    Popup,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Grant {
    Inspect(Kind),
    Publish(Kind),
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        match self {
            Self::Inspect(_) => Protection::Routine,
            Self::Publish(_) => Protection::Confirm,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub store: u64,
    pub id: u64,
    pub kind: Kind,
    pub key: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Get,
    Preview(Value),
    Publish(Value),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    identity: Identity,
    original: Value,
    action: Action,
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        match self.action {
            Action::Publish(_) => Grant::Publish(self.identity.kind),
            _ => Grant::Inspect(self.identity.kind),
        }
    }
    fn target(&self) -> u64 {
        self.identity.id
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        actor.store == self.identity.store && grants.contains(&Grant::Inspect(self.identity.kind))
    }
}
pub struct Approved {
    actor: Actor,
    identity: Identity,
    layout: Value,
}
impl Approved {
    pub fn into_parts(self) -> (Actor, Identity, Value) {
        (self.actor, self.identity, self.layout)
    }
}
type Render = dyn Fn(&Value) -> Result<Document, Error> + Send + Sync;
pub struct Record {
    identity: Identity,
    current: Value,
    guide: Value,
    render: Box<Render>,
    // Deserialize directly from the merged object to retain nested duplicate checks.
    apply: fn(&Value, &str) -> Result<Value, Error>,
}
const EDIT: &[Input] = &[
    Input::Text("key", 128),
    Input::Text("revision", 20),
    Input::Text("patch", 16384),
];

pub fn registry(kind: Kind) -> Result<Registry<Command, Record>, Error> {
    Registry::new([
        Tool {
            name: "templates.get",
            description: "Inspect the current layout, allowed fields and revision for an authorized invoice, email or receipt key.",
            permission: Grant::Inspect(kind),
            inputs: &[Input::Text("key", 128)],
            prepare: |r: &Record, args| r.prepare(args, Action::Get),
        },
        Tool {
            name: "templates.preview",
            description: "Show a synthetic preview. Send the revision as decimal text and patch as a JSON object string. Use {} for the current layout.",
            permission: Grant::Inspect(kind),
            inputs: EDIT,
            prepare: |r, args| r.edit(args, false),
        },
        Tool {
            name: "templates.publish",
            description: "Request confirmation of a revision and JSON patch as in templates.preview. This does not print, issue or send a document.",
            permission: Grant::Publish(kind),
            inputs: EDIT,
            prepare: |r, args| r.edit(args, true),
        },
    ])
}

impl Record {
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    pub fn new<T: Serialize + DeserializeOwned>(
        identity: Identity,
        current: &T,
        guide: Value,
        render: impl Fn(&T) -> Result<Document, Error> + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if identity.store == 0
            || identity.id == 0
            || identity.key.is_empty()
            || identity.key.len() > 128
        {
            return Err(Error::InvalidDefinition);
        }
        let current = serde_json::to_value(current).map_err(|_| Error::InvalidDefinition)?;
        Ok(Self {
            identity,
            current,
            guide,
            apply: patch::apply::<T>,
            render: Box::new(move |value| {
                let layout =
                    serde_json::from_value(value.clone()).map_err(|_| Error::InvalidArguments)?;
                render(&layout)
            }),
        })
    }
    /// For a trusted host to bind a proposed change to the exact prior layout.
    pub fn layout(&self) -> &Value {
        &self.current
    }

    /// Apply the same closed schema and rendering policy in a combined registry.
    /// The caller owns authorization, revision checks and preview custody.
    /// Never send a rendered document or its raw layout as a trusted MCP field.
    pub fn draft(&self, patch: &str) -> Result<(Value, Document), Error> {
        let layout = (self.apply)(&self.current, patch)?;
        let document = (self.render)(&layout)?;
        Ok((layout, document))
    }

    /// Project after authorization. Preserve provenance for each exposed value.
    pub fn inspect<P>(&self) -> Output<P> {
        let data = |text| Field::Untrusted {
            source: "template",
            text,
        };
        [
            ("revision", data(self.identity.revision.to_string())),
            ("layout", data(self.current.to_string())),
            ("guide", data(self.guide.to_string())),
        ]
        .into()
    }

    fn command(&self, action: Action) -> Command {
        Command {
            identity: self.identity.clone(),
            original: self.current.clone(),
            action,
        }
    }
    fn prepare(&self, args: &Arguments, action: Action) -> Result<Command, Error> {
        if args.text("key")? != self.identity.key {
            return Err(Error::InvalidArguments);
        }
        Ok(self.command(action))
    }
    fn edit(&self, args: &Arguments, publish: bool) -> Result<Command, Error> {
        if args.text("revision")? != self.identity.revision.to_string()
            || args.text("key")? != self.identity.key
        {
            return Err(Error::InvalidArguments);
        }
        let patch = args.text("patch")?;
        if publish {
            return self.publication(patch);
        }
        self.prepare(args, Action::Preview((self.apply)(&self.current, patch)?))
    }
    /// Rebuild from freshly loaded state before review and again before confirmation.
    pub fn publication(&self, patch: &str) -> Result<Command, Error> {
        let next = (self.apply)(&self.current, patch)?;
        if next == self.current {
            return Err(Error::InvalidArguments);
        }
        (self.render)(&next)?;
        Ok(self.command(Action::Publish(next)))
    }
    /// Consume a one-use confirmation. Persist with a revision check in the same transaction.
    pub fn approved(&self, permit: Authorized<Command>) -> Result<Approved, Error> {
        let (actor, cmd) = permit.into_parts();
        let Action::Publish(layout) = cmd.action else {
            return Err(Error::InvalidArguments);
        };
        if cmd.identity != self.identity
            || cmd.original != self.current
            || actor.store != self.identity.store
        {
            return Err(Error::InvalidArguments);
        }
        (self.render)(&layout)?;
        Ok(Approved {
            actor,
            identity: cmd.identity,
            layout,
        })
    }
    pub fn call<V: Verifier>(
        &self,
        staff: Staff<'_, Command, V>,
        name: &str,
        raw: &str,
        vault: &mut Vault,
    ) -> Result<Reply, Error> {
        let session = staff.session;
        let now = staff.now_ms;
        registry(self.identity.kind)?.call(staff, name, raw, self, |permit| {
            let (_, cmd) = permit.into_parts();
            match cmd.action {
                Action::Get => Ok(self.inspect()),
                Action::Preview(layout) => {
                    let doc = (self.render)(&layout)?;
                    let path = vault
                        .issue(session, now, doc)
                        .map_err(|_| Error::Unavailable)?;
                    Ok([(
                        "preview_path",
                        Field::Untrusted {
                            source: "preview",
                            text: path,
                        },
                    )]
                    .into())
                }
                Action::Publish(_) => Err(Error::Unavailable),
            }
        })
    }
}
