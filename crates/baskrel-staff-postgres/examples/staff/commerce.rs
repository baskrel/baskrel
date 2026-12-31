//! A single-currency shop with one whole reservation and one verified tender
//! per assigned sale. Do not enable refund until the site can supply both the
//! immutable instrument binding and the matching provider callback.
use super::*;
use baskrel_access_postgres::StoredPermission;
use baskrel_customer_accounts_postgres::mcp::{
    AccountPermission::Lookup,
    profile::{
        self, ProfileCommand, ProfilePermission::UpdateProfile, ProfileScope, ProfileSnapshot,
    },
};
use baskrel_mcp::{Field, Tool};
use baskrel_orders_postgres::mcp::{
    self as orders, OrderCommand,
    OrderPermission::{self as P, *},
    OrderScope, OrderSnapshot, cancellation,
    create::{Context, CurrencyCode},
    payments, read,
};
use baskrel_shipping_postgres::mcp::{
    self as shipping, ShippingCommand, ShippingPermission::*, ShippingSnapshot,
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;

#[path = "commerce/private.rs"]
mod private;
pub use private::{expire_private_inputs, install_private_inputs};
#[path = "commerce/orders.rs"]
mod sales;
const CAD: CurrencyCode = CurrencyCode("CAD");

/// The trusted store supplies current assignments, full shipping visibility,
/// a permitted account/customer pair and editable fields. Resolve anew under
/// the authority lock. This example's allocation links are immutable.
pub struct CommerceScope {
    pub orders: Vec<i64>,
    pub reservation: Option<(i64, String, BTreeSet<i64>)>,
    pub tender: Option<Tender>,
    pub account: Option<(u64, u64)>,
    pub fields: BTreeSet<String>,
    pub shipping: bool,
}

#[derive(Serialize)]
pub struct Tender {
    pub order_id: i64,
    pub capture_id: u64,
    pub account: String,
    pub alias: String,
    pub instrument: [u8; 32],
}

fn enabled(grant: Grant) -> bool {
    matches!(
        grant,
        Grant::Orders(ListOrders | ReadOrder | ReadCustomerNotes | CancelCommitted | Refund)
            | Grant::Shipping(ReadSettings | ReplaceSettings)
            | Grant::Profile(UpdateProfile)
    )
}

fn adapt<C: Operation, S>(
    tool: Tool<C, S>,
    map: fn(C::Permission) -> Grant,
) -> Tool<Command, Snapshot> {
    Tool {
        name: tool.name,
        description: tool.description,
        permission: map(tool.permission),
        inputs: tool.inputs,
        prepare: Snapshot::prepare,
    }
}

pub(super) fn registry() -> Result<Registry<Command, Snapshot>, ToolError> {
    let definitions: Vec<_> = orders::tools()
        .into_iter()
        .map(|t| adapt(t, Grant::Orders))
        .chain(
            shipping::tools()
                .into_iter()
                .map(|t| adapt(t, Grant::Shipping)),
        )
        .chain(
            profile::tools()
                .into_iter()
                .map(|t| adapt(t, Grant::Profile)),
        )
        .filter(|t| enabled(t.permission))
        .collect();
    let required: Vec<_> = definitions
        .iter()
        .map(|t| (t.name, prerequisites(t.permission)))
        .collect();
    let mut tools = Registry::new(definitions)?;
    for (name, grants) in required {
        tools.require(name, grants)?;
    }
    Ok(tools)
}

fn mac(key: &[u8; 32], data: impl Serialize) -> Result<[u8; 32], Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Error::Invalid)?;
    mac.update(b"staff-commerce-v1");
    mac.update(&serde_json::to_vec(&data).map_err(|_| Error::Invalid)?);
    Ok(mac.finalize().into_bytes().into())
}

fn actor_id(actor: Actor) -> (u64, u64, u64, i64) {
    let profile = match actor.profile {
        baskrel_access::Profile::Admin => -1,
        baskrel_access::Profile::Staff(n) => n as i64,
    };
    (actor.store, actor.person, actor.client, profile)
}

// The high bit is reserved for the distinct approval of a mutation's disclosure.
const READ: u64 = 1 << 63;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub(super) id: u64,
    actor: (u64, u64, u64, i64),
    policy: u64,
    action: u32,
    target: u64,
    effects: Vec<u32>,
    at_ms: i64,
    payment: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<[u8; 32]>,
    scope: [u8; 32],
    input: [u8; 32],
    terms: [u8; 32],
}

fn prerequisites(grant: Grant) -> Vec<Grant> {
    match grant {
        Grant::Orders(p) => orders::prerequisites(p)
            .iter()
            .copied()
            .map(Grant::Orders)
            .collect(),
        Grant::Shipping(ReplaceSettings) => vec![Grant::Shipping(ReadSettings)],
        Grant::Profile(UpdateProfile) => vec![Grant::Accounts(Lookup)],
        _ => vec![],
    }
}
impl Command {
    fn grant(&self) -> Grant {
        Grant::from_code(self.action).expect("validated staff action")
    }

    fn mutation(&self) -> bool {
        matches!(
            self.grant(),
            Grant::Orders(CancelCommitted | Refund)
                | Grant::Shipping(ReplaceSettings)
                | Grant::Profile(UpdateProfile)
        )
    }

    pub(super) fn valid(&self) -> bool {
        let Some(grant) = Grant::from_code(self.action) else {
            return false;
        };
        if !enabled(grant)
            || self.id & !READ == 0
            || self.target == 0
            || (self.id & READ != 0 && !self.mutation())
            || self.payment.is_some() != (grant == Grant::Orders(Refund))
            || self.receipt.is_some() != matches!(grant, Grant::Orders(CancelCommitted | Refund))
            || self
                .payment
                .is_some_and(|id| id == 0 || id == self.id & !READ)
        {
            return false;
        }
        let mut expected = prerequisites(grant);
        if self.id & READ == 0 {
            expected.push(grant);
        }
        if matches!(grant, Grant::Orders(ListOrders | ReadOrder)) {
            for optional in [Grant::Orders(ReadTotals), Grant::Orders(ReadBalance)] {
                if self.effects.contains(&optional.effect()) {
                    expected.push(optional);
                }
            }
        }
        codes(expected) == self.effects
    }

    pub(super) fn rebuild(&self, original: &Self) -> Result<Self, Error> {
        if original.id & READ == 0 {
            Ok(self.clone())
        } else {
            self.alternate()
        }
    }

    pub(super) fn alternate(&self) -> Result<Self, Error> {
        if !self.mutation() {
            return Err(Error::Invalid);
        }
        let mut result = self.clone();
        result.id ^= READ;
        let mut grants = prerequisites(self.grant());
        if result.id & READ == 0 {
            grants.push(self.grant());
        }
        result.effects = codes(grants);
        Ok(result)
    }

    fn summary(&self, args: &Arguments) -> Result<String, Error> {
        match self.grant() {
            Grant::Orders(permission) => {
                let mut fields = vec![match permission {
                    ListOrders => "order summaries",
                    ReadCustomerNotes => "customer-visible notes",
                    _ => "order details",
                }];
                for (field, label) in [
                    (ReadTotals, "totals"),
                    (ReadBalance, "balance"),
                    (ReadPaymentHistory, "payment history"),
                ] {
                    if self.effects.contains(&Grant::Orders(field).effect()) {
                        fields.push(label);
                    }
                }
                // Only label the caller's selector. A resolved ID or a field
                // from the matched record would disclose data before approval.
                let selector = sales::selector(args)?;
                Ok(format!("{} for {selector}", fields.join(", ")))
            }
            Grant::Shipping(_) => Ok("Complete store shipping settings".into()),
            _ => Ok("Proposed fields of the selected account".into()),
        }
    }
}

fn codes(grants: impl IntoIterator<Item = Grant>) -> Vec<u32> {
    let mut codes: Vec<_> = grants.into_iter().map(Grant::effect).collect();
    codes.sort_unstable();
    codes
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        if self.id & READ == 0 {
            self.grant()
        } else {
            prerequisites(self.grant())[0]
        }
    }
    fn target(&self) -> u64 {
        self.target
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((self.policy, &self.effects))
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        actor_id(actor) == self.actor
            && grants.contains(&self.grant())
            && self
                .effects
                .iter()
                .all(|&code| Grant::from_code(code).is_some_and(|g| grants.contains(&g)))
    }
}

enum Domain {
    Orders(OrderSnapshot, OrderCommand),
    Settings(ShippingCommand),
    Account(ProfileSnapshot, ProfileCommand),
}

pub struct Snapshot {
    pub(super) command: Command,
    pub(super) summary: String,
    input: Vec<u8>,
    name: String,
    data: Domain,
    now_ms: i64,
    order_ids: Vec<i64>,
    grants: BTreeSet<P>,
}

impl Snapshot {
    fn prepare(&self, args: &Arguments) -> Result<Command, ToolError> {
        if args.canonical(&self.name)? != self.input {
            return Err(ToolError::InvalidArguments);
        }
        Ok(self.command.clone())
    }

    pub(super) fn output(&self, c: &Command) -> Result<Output<Grant>, ToolError> {
        if self.command != *c {
            return Err(ToolError::Unavailable);
        }
        match &self.data {
            Domain::Orders(s, cmd) => {
                let fields = match cmd {
                    OrderCommand::Read(_) => read::project(s, &self.grants),
                    OrderCommand::Cancel(_) => cancellation::preview(s, cmd),
                    OrderCommand::Payment(_) => payments::preview(s, cmd),
                    _ => Err(ToolError::Unavailable),
                }?;
                Ok(project(fields, Grant::Orders))
            }
            Domain::Settings(cmd) => Ok(project(cmd.preview()?, Grant::Shipping)),
            Domain::Account(s, cmd) => Ok(project(s.preview(cmd)?, Grant::Profile)),
        }
    }

    pub(super) async fn apply(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        c: &Command,
        store: &mut Store<'_>,
    ) -> Result<Output<Grant>, ToolError> {
        if c != &self.command || c.actor != actor_id(actor) || c.id & READ != 0 {
            return Err(ToolError::Unavailable);
        }
        let out = match &self.data {
            Domain::Orders(_, OrderCommand::Read(_)) => self.output(c)?,
            Domain::Orders(s, cmd) => self.apply_order(tx, actor, store, s, cmd).await?,
            Domain::Settings(cmd) => project(cmd.clone().apply(tx).await?, Grant::Shipping),
            Domain::Account(s, cmd) => project(
                s.apply(tx, actor, self.now_ms, cmd.clone()).await?,
                Grant::Profile,
            ),
        };
        if c.mutation() {
            private::remove(tx, c)
                .await
                .map_err(|_| ToolError::Unavailable)?;
        }
        Ok(out)
    }
}

// Preserve nested grant checks and untrusted labels in both MCP representations.
fn project<P>(fields: Output<P>, map: fn(P) -> Grant) -> Output<Grant> {
    fn convert<P>(field: Field<P>, map: fn(P) -> Grant) -> Field<Grant> {
        match field {
            Field::Integer(n) => Field::Integer(n),
            Field::Flag(v) => Field::Flag(v),
            Field::Untrusted { source, text } => Field::Untrusted { source, text },
            Field::Restricted { permission, value } => Field::Restricted {
                permission: map(permission),
                value: Box::new(convert(*value, map)),
            },
        }
    }
    fields
        .into_iter()
        .map(|(k, v)| (k, convert(v, map)))
        .collect()
}

struct Review {
    grant: Grant,
    target: u64,
    effects: Vec<u32>,
    terms: [u8; 32],
}

impl Domain {
    fn review(&self, key: &[u8; 32]) -> Result<Review, Error> {
        let (grant, target, terms) = match self {
            Self::Orders(_, c) => {
                let (required, terms) = match c {
                    OrderCommand::Read(cmd) => (cmd.required(), *cmd.binding()),
                    OrderCommand::Cancel(cmd) => (cmd.required(), *cmd.binding()),
                    OrderCommand::Payment(cmd) => (cmd.required(), *cmd.binding()),
                    _ => return Err(Error::Invalid),
                };
                return Ok(Review {
                    grant: Grant::Orders(c.permission()),
                    target: c.target(),
                    effects: codes(required.iter().copied().map(Grant::Orders)),
                    terms,
                });
            }
            Self::Settings(c) => (Grant::Shipping(c.permission()), c.target(), mac(key, c)?),
            Self::Account(_, c) => (
                Grant::Profile(c.permission()),
                c.target(),
                mac(key, c.fingerprint())?,
            ),
        };
        let effects = codes(prerequisites(grant).into_iter().chain([grant]));
        Ok(Review {
            grant,
            target,
            effects,
            terms,
        })
    }
}

fn checked<C: Operation, S>(
    tool: Tool<C, S>,
    snapshot: &S,
    args: &Arguments,
    actor: Actor,
    grants: &BTreeSet<C::Permission>,
) -> Result<C, Error> {
    let c = (tool.prepare)(snapshot, args).map_err(|_| Error::Invalid)?;
    if tool.permission != c.permission() || !c.in_scope(actor, grants) {
        return Err(Error::Missing);
    }
    Ok(c)
}

impl CommerceScope {
    async fn profile(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        live: &BTreeSet<Grant>,
        name: &str,
        args: &Arguments,
    ) -> Result<Domain, Error> {
        let scope = ProfileScope {
            actor,
            account: self.account,
            fields: self.fields.clone(),
        };
        let s = ProfileSnapshot::load(tx, &scope, name, args)
            .await
            .map_err(|_| Error::Missing)?;
        let tool = profile::tools()
            .into_iter()
            .find(|t| t.name == name)
            .ok_or(Error::Missing)?;
        let grants = live
            .iter()
            .filter_map(|g| match g {
                Grant::Profile(p) => Some(*p),
                _ => None,
            })
            .collect();
        let c = checked(tool, &s, args, actor, &grants)?;
        Ok(Domain::Account(s, c))
    }

    async fn settings(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        live: &BTreeSet<Grant>,
        name: &str,
        args: &Arguments,
    ) -> Result<Domain, Error> {
        if !self.shipping {
            return Err(Error::Missing);
        }
        let s = ShippingSnapshot::load(tx, actor.store, |_| true)
            .await
            .map_err(|_| Error::Missing)?;
        let tool = shipping::tools()
            .into_iter()
            .find(|t| t.name == name)
            .ok_or(Error::Missing)?;
        let grants = live
            .iter()
            .filter_map(|g| match g {
                Grant::Shipping(p) => Some(*p),
                _ => None,
            })
            .collect();
        Ok(Domain::Settings(checked(tool, &s, args, actor, &grants)?))
    }

    fn binding(&self, key: &[u8; 32], grant: Grant) -> Result<[u8; 32], Error> {
        match grant {
            Grant::Orders(CancelCommitted) => mac(key, &self.reservation),
            Grant::Orders(Refund) => mac(key, &self.tender),
            Grant::Orders(_) => mac(key, &self.orders),
            Grant::Profile(UpdateProfile) => mac(key, (self.account, &self.fields)),
            Grant::Shipping(_) if self.shipping => mac(key, "shipping"),
            _ => Err(Error::Missing),
        }
    }
}

impl Store<'_> {
    fn assignment(&self, actor: Actor) -> Result<CommerceScope, Error> {
        (self.commerce)(actor).ok_or(Error::Missing)
    }
    pub(super) async fn load_commerce(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<Grant>,
        name: &str,
        args: &Arguments,
        id: u64,
    ) -> Result<Snapshot, Error> {
        let s = self
            .prepare(tx, binding, grants, (name, args), id, None)
            .await?;
        private::stage(tx, binding, &s).await?;
        Ok(s)
    }

    pub(super) async fn reload_commerce(
        &self,
        tx: &mut Tx<'_>,
        binding: Binding,
        c: &Command,
    ) -> Result<Snapshot, Error> {
        private::reload(tx, binding, c, self).await
    }

    async fn prepare(
        &self,
        tx: &mut Tx<'_>,
        binding: Binding,
        live: &BTreeSet<Grant>,
        (name, args): (&str, &Arguments),
        id: u64,
        original: Option<&Command>,
    ) -> Result<Snapshot, Error> {
        let actor = binding.session.actor();
        let scope = self.assignment(actor)?;
        let grants: BTreeSet<_> = live
            .iter()
            .filter_map(|g| match g {
                Grant::Orders(p) => Some(*p),
                _ => None,
            })
            .collect();
        let at_ms = original.map_or(binding.now_ms, |c| c.at_ms);
        let input = args.canonical(name).map_err(|_| Error::Invalid)?;
        let payment = if name == "payments.refund" {
            Some(match original {
                Some(c) => c.payment.ok_or(Error::Missing)?,
                None => getrandom::u64().map_err(|_| Error::Invalid)? & !READ,
            })
        } else {
            None
        };
        let data = if name == "accounts.update_profile" {
            scope.profile(tx, actor, live, name, args).await?
        } else if name.starts_with("shipping.") {
            scope.settings(tx, actor, live, name, args).await?
        } else {
            let context = Context {
                scope: OrderScope {
                    actor,
                    allowed_ids: &scope.orders,
                },
                key: self.key,
                grants: &grants,
                at_ms,
            };
            let sale = sales::Sale {
                scope: &scope,
                context,
                binding,
                payment,
            };
            let (s, c) = sale.load(tx, name, args, original).await?;
            Domain::Orders(s, c)
        };
        let Review {
            grant,
            target,
            effects,
            terms,
        } = data.review(self.key)?;
        let command = Command {
            id,
            actor: actor_id(actor),
            policy: binding.policy_revision,
            action: grant.code(),
            target,
            effects,
            at_ms,
            payment,
            receipt: sales::receipt_binding(self.key, id, grant, args)?,
            scope: scope.binding(self.key, grant)?,
            terms,
            input: mac(self.key, (&input, id))?,
        };
        if !command.valid() || !command.in_scope(actor, live) {
            return Err(Error::Missing);
        }
        Ok(Snapshot {
            summary: command.summary(args)?,
            command,
            input,
            name: name.to_owned(),
            data,
            now_ms: binding.now_ms,
            order_ids: scope.orders,
            grants,
        })
    }

    pub(super) async fn commerce_receipt(
        &self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<Grant>,
        original: &Command,
    ) -> Result<Command, Error> {
        let actor = binding.session.actor();
        if binding.command_id != Some(original.id)
            || !original.mutation()
            || !original.in_scope(actor, grants)
        {
            return Err(Error::Missing);
        }
        let scope = self.assignment(actor)?;
        if scope.binding(self.key, original.grant())? != original.scope {
            return Err(Error::Missing);
        }
        match original.grant() {
            Grant::Orders(_) => original.order_receipt(tx, actor, &scope, self.key).await?,
            Grant::Profile(UpdateProfile) => {
                let (account, customer) = scope.account.ok_or(Error::Missing)?;
                if account != original.target {
                    return Err(Error::Missing);
                }
                sqlx::query("SELECT FROM baskrel_customer_accounts.accounts
                   WHERE store=$1 AND account_id=$2 AND customer_id=$3 AND erased_at_ms IS NULL FOR SHARE")
                    .bind(i64::try_from(actor.store)?).bind(i64::try_from(account)?).bind(i64::try_from(customer)?)
                    .fetch_optional(&mut **tx).await?.ok_or(Error::Missing)?;
            }
            Grant::Shipping(ReplaceSettings) if original.target == actor.store => {}
            _ => return Err(Error::Missing),
        }
        Ok(Command {
            policy: binding.policy_revision,
            ..original.clone()
        })
    }
}
