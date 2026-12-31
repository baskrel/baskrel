//! Structural policy tools for a verified owner using the Admin profile.
//! Compose [registry] to retain owner checks before loading any records.
use super::*;
use baskrel_access::{
    Actor, Authorized, Kind, Operation, Permission, Policy, Profile, Protection, Tier,
};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Registry, Tool};
use pg::policy::tier_name;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

/// Audit identities only. Do not add these to any profile's business grants.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum PolicyPermission {
    List,
    Change,
}
impl Permission for PolicyPermission {
    fn protection(self) -> Protection {
        match self {
            Self::List => Protection::Routine,
            Self::Change => Protection::Confirm,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Tier")]
enum WireTier {
    Routine,
    Ask,
    Passkey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Edit {
    action: u32,
    #[serde(with = "WireTier")]
    old: Tier,
    #[serde(with = "WireTier")]
    new: Tier,
    reset: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Request {
    List { after: u32, limit: usize },
    Disclosure(Edit),
    Change(Edit),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PolicyCommand {
    id: u64,
    store: u64,
    revision: u64,
    code: u32,
    request: Request,
}

impl Operation for PolicyCommand {
    type Permission = PolicyPermission;
    fn permission(&self) -> PolicyPermission {
        match self.request {
            Request::List { .. } | Request::Disclosure(_) => PolicyPermission::List,
            Request::Change(_) => PolicyPermission::Change,
        }
    }
    fn target(&self) -> u64 {
        match self.request {
            Request::List { .. } => self.store,
            Request::Change(e) | Request::Disclosure(e) => e.action.into(),
        }
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((self.revision, std::slice::from_ref(&self.code)))
    }
    fn in_scope(&self, actor: Actor, _: &BTreeSet<PolicyPermission>) -> bool {
        actor.store == self.store && actor.profile == Profile::Admin
    }
}

impl PolicyCommand {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Rebind only for a completed receipt, never for a pending edit.
    pub fn receipt(&self, binding: Binding) -> Result<Self, Error> {
        if !matches!(self.request, Request::Change(_))
            || binding.command_id != Some(self.id)
            || self.store != binding.session.actor().store
        {
            return Err(Error::Conflict);
        }
        Ok(Self {
            revision: binding.policy_revision,
            ..*self
        })
    }

    pub(super) fn summary(&self) -> String {
        match self.request {
            Request::List { after, limit } => {
                format!("Up to {limit} approval settings after action {after}")
            }
            Request::Disclosure(e) => format!("Approval settings for action {}", e.action),
            Request::Change(e) => format!(
                "Action {} at revision {} from {} to {}",
                e.action,
                self.revision,
                tier_name(e.old),
                tier_name(e.new)
            ),
        }
    }
}

pub struct PolicySnapshot {
    policy: Policy,
    id: u64,
    store: u64,
    list: u32,
    change: u32,
}

impl PolicySnapshot {
    pub async fn load<C: StoredOperation>(
        tx: &mut Tx<'_>,
        binding: Binding,
    ) -> Result<Self, Error> {
        let policy = pg::policy::for_owner::<C>(tx, binding.session, binding.now_ms).await?;
        if policy.revision() != binding.policy_revision {
            return Err(Error::Conflict);
        }
        let code = |kind| {
            let mut found = policy.catalogue().filter(|e| e.kind == kind);
            match (found.next(), found.next()) {
                (Some(e), None) => Ok(e.code),
                _ => Err(Error::Invalid),
            }
        };
        Ok(Self {
            list: code(Kind::PolicyList)?,
            change: code(Kind::PolicyChange)?,
            policy,
            store: binding.session.actor().store,
            id: match binding.command_id {
                Some(id) => id,
                None => requests::random_id()?,
            },
        })
    }

    fn command(&self, id: u64, request: Request) -> Result<PolicyCommand, Error> {
        let code = match request {
            Request::List { limit, .. } => {
                if !(1..=50).contains(&limit) {
                    return Err(Error::Invalid);
                }
                self.list
            }
            Request::Change(e) | Request::Disclosure(e) => {
                if self.current(e.action)? != e.old || (e.reset && e.new != Tier::Routine) {
                    return Err(Error::Conflict);
                }
                if matches!(request, Request::Change(_)) {
                    self.change
                } else {
                    self.list
                }
            }
        };
        Ok(PolicyCommand {
            id,
            store: self.store,
            revision: self.policy.revision(),
            code,
            request,
        })
    }

    fn current(&self, action: u32) -> Result<Tier, Error> {
        let effect = self
            .policy
            .catalogue()
            .find(|e| e.code == action)
            .ok_or(Error::Invalid)?;
        if effect.kind.default_tier() == Tier::Passkey {
            return Err(Error::Invalid);
        }
        Ok(self.policy.tier(&[action])?)
    }

    pub fn rebuild(&self, original: &PolicyCommand) -> Result<PolicyCommand, Error> {
        let current = self.command(original.id, original.request)?;
        if &current != original {
            return Err(Error::Conflict);
        }
        Ok(current)
    }

    /// Give each read approval an ID distinct from its exact mutation.
    pub fn disclosure(&self, command: &PolicyCommand) -> Result<PolicyCommand, Error> {
        let Request::Change(edit) = self.rebuild(command)?.request else {
            return Err(Error::Invalid);
        };
        self.command(command.id ^ (1 << 63), Request::Disclosure(edit))
    }

    pub fn previewed(&self, disclosure: &PolicyCommand) -> Result<PolicyCommand, Error> {
        let Request::Disclosure(edit) = self.rebuild(disclosure)?.request else {
            return Err(Error::Invalid);
        };
        self.command(disclosure.id ^ (1 << 63), Request::Change(edit))
    }

    fn prepare(&self, request: Request) -> Result<PolicyCommand, ToolError> {
        self.command(self.id, request)
            .map_err(|_| ToolError::InvalidArguments)
    }

    fn edit(&self, args: &Arguments, tier: Option<Tier>) -> Result<PolicyCommand, ToolError> {
        if args.text("expected_revision")? != self.policy.revision().to_string() {
            return Err(ToolError::InvalidArguments);
        }
        let action =
            u32::try_from(args.positive("action")?).map_err(|_| ToolError::InvalidArguments)?;
        let old = self
            .current(action)
            .map_err(|_| ToolError::InvalidArguments)?;
        self.prepare(Request::Change(Edit {
            action,
            old,
            new: tier.unwrap_or(Tier::Routine),
            reset: tier.is_none(),
        }))
    }

    pub fn preview<P>(&self, command: &PolicyCommand) -> Result<Output<P>, ToolError> {
        let text = |text| Field::Untrusted {
            source: "approval_policy",
            text,
        };
        let mut output = Output::from([("revision", text(self.policy.revision().to_string()))]);
        match self
            .rebuild(command)
            .map_err(|_| ToolError::Unavailable)?
            .request
        {
            Request::List { after, limit } => {
                let mut rows = Vec::new();
                for effect in self
                    .policy
                    .catalogue()
                    .filter(|e| e.code > after)
                    .take(limit)
                {
                    let default = effect.kind.default_tier();
                    rows.push(json!({
                        "action": effect.code,
                        "default": tier_name(default),
                        "effective": tier_name(self.policy.tier(&[effect.code])?),
                        "fixed": default == Tier::Passkey
                    }));
                }
                output.insert("actions", text(json!(rows).to_string()));
            }
            Request::Change(e) => {
                output.insert("action", Field::Integer(e.action.into()));
                output.insert("old_tier", text(tier_name(e.old).into()));
                output.insert("new_tier", text(tier_name(e.new).into()));
                output.insert("reset", Field::Flag(e.reset));
            }
            Request::Disclosure(_) => return Err(ToolError::InvalidArguments),
        }
        Ok(output)
    }
}

pub fn registry() -> Result<Registry<PolicyCommand, PolicySnapshot>, ToolError> {
    Registry::owner_only(tools())
}

pub fn tools() -> Vec<Tool<PolicyCommand, PolicySnapshot>> {
    vec![
        Tool {
            name: "policy.list",
            description: "List up to 50 actions in code order with defaults, fixed flags and effective tiers. Use empty after for the first page or the last action code.",
            permission: PolicyPermission::List,
            inputs: &[Input::Text("after", 10), Input::Positive("limit")],
            prepare: |s, args| {
                let after = match args.text("after")? {
                    "" => 0,
                    v if v.bytes().all(|b| b.is_ascii_digit()) => {
                        v.parse().map_err(|_| ToolError::InvalidArguments)?
                    }
                    _ => return Err(ToolError::InvalidArguments),
                };
                let limit = usize::try_from(args.positive("limit")?)
                    .map_err(|_| ToolError::InvalidArguments)?;
                s.prepare(Request::List { after, limit })
            },
        },
        Tool {
            name: "policy.set",
            description: "Preview or propose routine, ask or passkey for one configurable action at the listed revision. Changes require a passkey.",
            permission: PolicyPermission::Change,
            inputs: &[
                Input::Positive("action"),
                Input::Text("tier", 7),
                Input::Text("expected_revision", 20),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, args| {
                let tier = match args.text("tier")? {
                    "routine" => Tier::Routine,
                    "ask" => Tier::Ask,
                    "passkey" => Tier::Passkey,
                    _ => return Err(ToolError::InvalidArguments),
                };
                s.edit(args, Some(tier))
            },
        },
        Tool {
            name: "policy.reset",
            description: "Preview or propose restoring one configurable action to its default at the listed revision. Resets require a passkey.",
            permission: PolicyPermission::Change,
            inputs: &[
                Input::Positive("action"),
                Input::Text("expected_revision", 20),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, args| s.edit(args, None),
        },
    ]
}

pub(super) async fn change<C: StoredOperation, S, H: StaffHost<C, S>>(
    tx: &mut Tx<'_>,
    _host: &H,
    permit: Authorized<C>,
    now_ms: i64,
) -> Result<u64, Error> {
    let (actor, command) = permit.into_parts();
    pg::policy::change(
        tx,
        actor,
        &command,
        |c| {
            let inner = H::policy_command(c)?;
            let Request::Change(edit) = inner.request else {
                return None;
            };
            (inner.id == c.command_id()
                && inner.policy_terms() == c.policy_terms()
                && inner.target() == c.target())
            .then_some((edit.action, edit.new))
        },
        now_ms,
    )
    .await
}
