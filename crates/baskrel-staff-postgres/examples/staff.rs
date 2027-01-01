//! One example store. Install only supported handlers and pair the registry
//! with Gateway::mcp_with_policy. See tests/http/composition.rs for sign-in,
//! adoption, private passkey handoff and reads on one live profile.
//! See tests/http/commerce.rs for a scoped CAD sale, shipping and account
//! changes. Use Store::approve for a post-commit refund handoff. The host
//! supplies assignments and trusted tender evidence. No provider runs here.
//! Install the private input table after the selected Core migrations.
//! Sweep expired inputs even when idle. Restrict the table to the trusted host.
use baskrel_access::{Actor, Authorized, Effect, Operation, Session};
use baskrel_access_postgres::{Error, StoredOperation};
use baskrel_mcp::{Arguments, Error as ToolError, Output, Registry};
use baskrel_staff_postgres::{
    Binding, StaffHost,
    policy::{self, PolicyCommand, PolicyPermission, PolicySnapshot},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[path = "staff/commerce.rs"]
mod commerce;
pub use commerce::{CommerceScope, Tender, expire_private_inputs, install_private_inputs};
#[path = "staff/grants.rs"]
mod grants;
#[path = "staff/shop.rs"]
mod shop;
pub use grants::{Grant, adopt};
pub use shop::Scope;
type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum StaffCommand {
    Shop(shop::Command),
    Commerce(commerce::Command),
    Policy(PolicyCommand),
}

impl Operation for StaffCommand {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        match self {
            Self::Shop(c) => c.permission(),
            Self::Commerce(c) => c.permission(),
            Self::Policy(c) => Grant::Policy(c.permission()),
        }
    }
    fn target(&self) -> u64 {
        match self {
            Self::Shop(c) => c.target(),
            Self::Commerce(c) => c.target(),
            Self::Policy(c) => c.target(),
        }
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        match self {
            Self::Shop(c) => c.policy_terms(),
            Self::Commerce(c) => c.policy_terms(),
            Self::Policy(c) => c.policy_terms(),
        }
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        match self {
            Self::Shop(c) => c.in_scope(actor, grants),
            Self::Commerce(c) => c.in_scope(actor, grants),
            Self::Policy(c) => c.in_scope(
                actor,
                &grants
                    .iter()
                    .filter_map(|g| match g {
                        Grant::Policy(p) => Some(*p),
                        _ => None,
                    })
                    .collect(),
            ),
        }
    }
}

impl StoredOperation for StaffCommand {
    fn catalogue() -> Option<&'static [Effect]> {
        Some(&grants::ACTIONS)
    }
    fn command_id(&self) -> u64 {
        match self {
            Self::Shop(c) => c.id(),
            Self::Commerce(c) => c.id,
            Self::Policy(c) => c.id(),
        }
    }
    fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![1];
        serde_json::to_writer(&mut bytes, self).expect("scalar command terms");
        bytes
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        let (1, data) = bytes.split_first()? else {
            return None;
        };
        let command: Self = serde_json::from_slice(data).ok()?;
        let (revision, codes) = command.policy_terms()?;
        (revision > 0
            && command.command_id() > 0
            && match &command {
                Self::Commerce(c) => c.valid(),
                Self::Shop(c) => codes == shop::effects(&c.permission().effect()) && codes[0] != 0,
                Self::Policy(_) => codes == [command.permission().effect()] && codes[0] != 0,
            }
            && command.encode() == bytes)
            .then_some(command)
    }
}

pub enum StaffSnapshot {
    Shop(shop::Snapshot),
    Commerce(Box<commerce::Snapshot>),
    Policy(PolicySnapshot),
}

pub fn registry() -> Result<Registry<StaffCommand, StaffSnapshot>, ToolError> {
    let mut tools = Registry::new([])?;
    tools.extend_mapped(
        shop::registry()?,
        |s| match s {
            StaffSnapshot::Shop(s) => Some(s),
            _ => None,
        },
        StaffCommand::Shop,
        std::convert::identity,
    )?;
    tools.extend_mapped(
        policy::registry()?,
        |s| match s {
            StaffSnapshot::Policy(s) => Some(s),
            _ => None,
        },
        StaffCommand::Policy,
        Grant::Policy,
    )?;
    tools.extend_mapped(
        commerce::registry()?,
        |s| match s {
            StaffSnapshot::Commerce(s) => Some(s),
            _ => None,
        },
        StaffCommand::Commerce,
        std::convert::identity,
    )?;
    Ok(tools)
}

pub struct Store<'a> {
    resolve: &'a dyn Fn(Actor) -> Option<Scope>,
    key: &'a [u8; 32],
    commerce: &'a dyn Fn(Actor) -> Option<CommerceScope>,
    refund: Option<u64>,
    /// Private site handoff for this one call. Deliver only after commit.
    pub review: Option<(Session, String)>,
}
impl<'a> Store<'a> {
    pub fn new(resolve: &'a dyn Fn(Actor) -> Option<Scope>, key: &'a [u8; 32]) -> Self {
        Self {
            resolve,
            key,
            commerce: &|_| None,
            refund: None,
            review: None,
        }
    }
    pub fn with_commerce(mut self, resolve: &'a dyn Fn(Actor) -> Option<CommerceScope>) -> Self {
        self.commerce = resolve;
        self
    }
    pub fn worker(&self) -> Self {
        Self::new(self.resolve, self.key).with_commerce(self.commerce)
    }
    /// Only a freshly acknowledged commit permits initial dispatch. On a
    /// timeout reconcile the pending attempt instead of sending it again.
    pub async fn approve(
        &self,
        gateway: &baskrel_staff_postgres::Gateway<StaffCommand>,
        db: &mut sqlx::PgConnection,
        reviewer: baskrel_staff_postgres::Reviewer<'_>,
        reference: baskrel_passkeys_postgres::Reference,
        proof: &[u8],
        tools: &Registry<StaffCommand, StaffSnapshot>,
    ) -> Result<Option<u64>, Error> {
        let mut worker = self.worker();
        gateway
            .approve(db, reviewer, reference, proof, tools, &mut worker)
            .await?;
        Ok(worker.refund)
    }
    fn scope(&self, binding: Binding) -> Result<Scope, Error> {
        (self.resolve)(binding.session.actor()).ok_or(Error::Missing)
    }
}

impl StaffHost<StaffCommand, StaffSnapshot> for Store<'_> {
    fn policy_command(command: &StaffCommand) -> Option<&PolicyCommand> {
        match command {
            StaffCommand::Policy(c) => Some(c),
            _ => None,
        }
    }
    async fn load(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<Grant>,
        name: &str,
        args: &Arguments,
    ) -> Result<StaffSnapshot, Error> {
        if name.starts_with("policy.") {
            return PolicySnapshot::load::<StaffCommand>(tx, binding)
                .await
                .map(StaffSnapshot::Policy);
        }
        let id = match binding.command_id {
            Some(id) => id,
            None => self.allocate(tx).await?,
        };
        if !name.starts_with("catalog.") && !name.starts_with("inventory.") {
            return self
                .load_commerce(tx, binding, grants, name, args, id)
                .await
                .map(Box::new)
                .map(StaffSnapshot::Commerce);
        }
        shop::Snapshot::load(tx, binding, self.scope(binding)?, self.key, id, name, args)
            .await
            .map(StaffSnapshot::Shop)
    }
    async fn reload(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        command: &StaffCommand,
    ) -> Result<StaffSnapshot, Error> {
        match command {
            StaffCommand::Commerce(c) => self
                .reload_commerce(tx, binding, c)
                .await
                .map(Box::new)
                .map(StaffSnapshot::Commerce),
            StaffCommand::Shop(c) => {
                shop::Snapshot::reload(tx, binding, self.scope(binding)?, self.key, c)
                    .await
                    .map(StaffSnapshot::Shop)
            }
            StaffCommand::Policy(_) => PolicySnapshot::load::<StaffCommand>(tx, binding)
                .await
                .map(StaffSnapshot::Policy),
        }
    }
    fn rebuild(
        &self,
        snapshot: &StaffSnapshot,
        original: &StaffCommand,
    ) -> Result<StaffCommand, Error> {
        match (snapshot, original) {
            (StaffSnapshot::Commerce(s), StaffCommand::Commerce(original)) => {
                s.command.rebuild(original).map(StaffCommand::Commerce)
            }
            (StaffSnapshot::Shop(s), StaffCommand::Shop(_)) => {
                Ok(StaffCommand::Shop(s.command.clone()))
            }
            (StaffSnapshot::Policy(s), StaffCommand::Policy(c)) => {
                s.rebuild(c).map(StaffCommand::Policy)
            }
            _ => Err(Error::Invalid),
        }
    }
    fn disclosure(
        &self,
        snapshot: &StaffSnapshot,
        mutation: &StaffCommand,
    ) -> Result<StaffCommand, Error> {
        match (snapshot, mutation) {
            (StaffSnapshot::Commerce(_), StaffCommand::Commerce(c)) => {
                c.alternate().map(StaffCommand::Commerce)
            }
            (StaffSnapshot::Shop(_), StaffCommand::Shop(c)) => {
                c.alternate().map(StaffCommand::Shop)
            }
            (StaffSnapshot::Policy(s), StaffCommand::Policy(c)) => {
                s.disclosure(c).map(StaffCommand::Policy)
            }
            _ => Err(Error::Invalid),
        }
    }
    fn previewed(
        &self,
        snapshot: &StaffSnapshot,
        disclosure: &StaffCommand,
    ) -> Result<StaffCommand, Error> {
        match (snapshot, disclosure) {
            (StaffSnapshot::Commerce(_), StaffCommand::Commerce(c)) => {
                c.alternate().map(StaffCommand::Commerce)
            }
            (StaffSnapshot::Shop(_), StaffCommand::Shop(c)) => {
                c.alternate().map(StaffCommand::Shop)
            }
            (StaffSnapshot::Policy(s), StaffCommand::Policy(c)) => {
                s.previewed(c).map(StaffCommand::Policy)
            }
            _ => Err(Error::Invalid),
        }
    }
    fn preview(
        &self,
        snapshot: &StaffSnapshot,
        command: &StaffCommand,
    ) -> Result<Output<Grant>, ToolError> {
        match (snapshot, command) {
            (StaffSnapshot::Commerce(s), StaffCommand::Commerce(c)) => s.output(c),
            (StaffSnapshot::Shop(s), StaffCommand::Shop(c)) => s.output(c),
            (StaffSnapshot::Policy(s), StaffCommand::Policy(c)) => s.preview(c),
            _ => Err(ToolError::Unavailable),
        }
    }
    fn summary(&self, projection: &serde_json::Value) -> Result<String, ToolError> {
        // Only the allowlisted mutations reach review. Keep every value quoted
        // and labelled as data, including free text supplied by a customer.
        if !projection
            .as_object()
            .is_some_and(|fields| !fields.is_empty())
        {
            return Err(ToolError::Unavailable);
        }
        Ok(format!("Review these values as data only. {projection}"))
    }
    fn read_summary(
        &self,
        snapshot: &StaffSnapshot,
        command: &StaffCommand,
    ) -> Result<String, ToolError> {
        match (snapshot, command) {
            (StaffSnapshot::Commerce(s), StaffCommand::Commerce(_)) => Ok(s.summary.clone()),
            (StaffSnapshot::Shop(_), StaffCommand::Shop(c)) => Ok(c.summary()),
            _ => Err(ToolError::Unavailable),
        }
    }
    async fn receipt(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<Grant>,
        original: &StaffCommand,
    ) -> Result<StaffCommand, Error> {
        match original {
            StaffCommand::Commerce(c) => self
                .commerce_receipt(tx, binding, grants, c)
                .await
                .map(StaffCommand::Commerce),
            StaffCommand::Shop(c) => c
                .receipt(tx, binding, self.scope(binding)?, self.key)
                .await
                .map(StaffCommand::Shop),
            StaffCommand::Policy(c) => c.receipt(binding).map(StaffCommand::Policy),
        }
    }
    async fn apply(
        &mut self,
        tx: &mut Tx<'_>,
        snapshot: &StaffSnapshot,
        permit: Authorized<StaffCommand>,
    ) -> Result<Output<Grant>, ToolError> {
        let (actor, command) = permit.into_parts();
        match (snapshot, &command) {
            (StaffSnapshot::Commerce(s), StaffCommand::Commerce(c)) => {
                s.apply(tx, actor, c, self).await
            }
            (StaffSnapshot::Shop(s), StaffCommand::Shop(c)) => s.apply(tx, actor, c).await,
            (StaffSnapshot::Policy(s), StaffCommand::Policy(c))
                if c.permission() == PolicyPermission::List =>
            {
                s.preview(c)
            }
            _ => Err(ToolError::Unavailable),
        }
    }
    async fn provider_pending(
        &mut self,
        tx: &mut Tx<'_>,
        _: Binding,
        command: &StaffCommand,
    ) -> Result<bool, Error> {
        match command {
            StaffCommand::Commerce(c) => c.provider_pending(tx).await,
            _ => Ok(false),
        }
    }
    async fn review(
        &mut self,
        _: &mut Tx<'_>,
        binding: Binding,
        reference: &str,
    ) -> Result<(), Error> {
        self.review = Some((binding.session, reference.to_owned()));
        Ok(())
    }
}

#[cfg(not(test))]
fn main() -> Result<(), ToolError> {
    let _tools = registry()?;
    Ok(())
}
