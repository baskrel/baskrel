//! Load after grant checks under the store lock. Rebuild from the host's restricted
//! request and current scope on each review and execution. Only the digest travels
//! with the command. The full profile never enters an approval or a receipt.
use super::{parse_positive_u64, validate_key};
use crate::store::{
    lock_account_for_update, lock_active_profile_field_defs_for_share, lock_active_tier_for_share,
    require_read_committed,
};
use crate::types::{
    compute_request_fingerprint, next_revision, to_positive_i64, validate_max_len,
    validate_profile, validate_request_key,
};
use crate::{
    ProfileFieldDefInput, RegistrationInput, TierDefInput, Tx, register_account, update_profile,
    upsert_profile_field_def, upsert_tier_def,
};
use baskrel_access::{Actor, Effect, Kind, Operation, Permission, Profile, Protection};
use baskrel_mcp::{Arguments, Error, Error::InvalidArguments, Field, Input, Output, Tool};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, Visitor},
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub enum ProfilePermission {
    Register,
    UpdateProfile,
    DefineTier,
    DefineField,
}
use ProfilePermission::*;

impl ProfilePermission {
    /// The store supplies each stable catalogue code. Tier definitions change access rules.
    pub const fn effect(self, code: u32) -> Effect {
        let kind = match self {
            DefineTier => Kind::Security,
            Register | UpdateProfile | DefineField => Kind::Configurable,
        };
        Effect { code, kind }
    }
}

impl Permission for ProfilePermission {
    fn protection(self) -> Protection {
        match self {
            DefineTier => Protection::Confirm,
            Register | UpdateProfile | DefineField => Protection::Routine,
        }
    }
}

/// Server-derived assignment and permitted profile keys for this specific request.
#[derive(Clone)]
pub struct ProfileScope {
    pub actor: Actor,
    /// Authorized (account ID, customer ID). Reserve the same account ID on registration retries.
    pub account: Option<(u64, u64)>,
    pub fields: BTreeSet<String>,
}

fn binding(actor: Actor) -> (u64, u64, u64, Option<u64>) {
    let profile = match actor.profile {
        Profile::Admin => None,
        Profile::Staff(id) => Some(id),
    };
    (actor.store, actor.person, actor.client, profile)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileCommand {
    actor: (u64, u64, u64, Option<u64>),
    permission: ProfilePermission,
    target: u64,
    preview: bool,
    digest: [u8; 32],
}

impl ProfileCommand {
    /// Bind these terms alongside the command identity in the store's versioned codec.
    pub fn fingerprint(&self) -> [u8; 32] {
        self.digest
    }
}

impl Operation for ProfileCommand {
    type Permission = ProfilePermission;
    fn permission(&self) -> ProfilePermission {
        self.permission
    }
    fn target(&self) -> u64 {
        self.target
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<ProfilePermission>) -> bool {
        binding(actor) == self.actor && grants.contains(&self.permission)
    }
}

pub fn tools() -> Vec<Tool<ProfileCommand, ProfileSnapshot>> {
    vec![
        Tool {
            name: "accounts.register",
            description: "Register a new customer under an active tier, not another account for an existing customer. Supply an object of profile field strings in profile_json.",
            permission: Register,
            inputs: &[
                Input::Text("customer_id", 19),
                Input::Text("tier_key", 64),
                Input::Text("profile_json", 32_768),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, args| s.prepare(Register, args),
        },
        Tool {
            name: "accounts.update_profile",
            description: "Set only the named profile fields at the account revision. Supply a JSON object of field strings in profile_json.",
            permission: UpdateProfile,
            inputs: &[
                Input::Text("account_id", 19),
                Input::Text("expected_revision", 19),
                Input::Text("profile_json", 32_768),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, args| s.prepare(UpdateProfile, args),
        },
        Tool {
            name: "accounts.define_tier",
            description: "Define an access rule for registrations and assignments without changing existing accounts. Empty expected_revision creates a tier.",
            permission: DefineTier,
            inputs: &[
                Input::Text("tier_key", 64),
                Input::Flag("approval_required"),
                Input::Flag("active"),
                Input::Text("expected_revision", 19),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, args| s.prepare(DefineTier, args),
        },
        Tool {
            name: "accounts.define_field",
            description: "Define a profile field without rewriting saved values. Empty expected_revision creates a field.",
            permission: DefineField,
            inputs: &[
                Input::Text("field_key", 64),
                Input::Flag("required"),
                Input::Positive("max_len"),
                Input::Flag("active"),
                Input::Text("expected_revision", 19),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, args| s.prepare(DefineField, args),
        },
    ]
}

type Values = BTreeMap<String, String>;

struct UniqueFields;
impl<'de> Visitor<'de> for UniqueFields {
    type Value = Values;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("profile fields with unique keys and string values")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Values, M::Error> {
        let mut fields = Values::new();
        while let Some((key, value)) = map.next_entry()? {
            if fields.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate profile field"));
            }
        }
        Ok(fields)
    }
}

fn fields(args: &Arguments) -> Result<Values, Error> {
    let mut decoder = serde_json::Deserializer::from_str(args.text("profile_json")?);
    let result = decoder
        .deserialize_map(UniqueFields)
        .map_err(|_| InvalidArguments)?;
    decoder.end().map_err(|_| InvalidArguments)?;
    Ok(result)
}

fn invalid(_: crate::Error) -> Error {
    InvalidArguments
}
fn unavailable(_: crate::Error) -> Error {
    Error::Unavailable
}

#[derive(Serialize, Eq, PartialEq)]
struct Proposal {
    preview: bool,
    request_key: String,
    change: Change,
}

#[derive(Serialize, Eq, PartialEq)]
enum Change {
    Register {
        customer_id: u64,
        tier: String,
        profile: Values,
    },
    Update {
        account_id: u64,
        revision: u64,
        changes: Values,
    },
    Tier {
        key: String,
        revision: Option<u64>,
        approval_required: bool,
        active: bool,
    },
    Field {
        key: String,
        revision: Option<u64>,
        required: bool,
        max_len: u32,
        active: bool,
    },
}

impl Proposal {
    fn parse(permission: ProfilePermission, args: &Arguments) -> Result<Self, Error> {
        let preview = args.flag("preview")?;
        let request_key = args.text("request_key")?;
        if !preview || !request_key.is_empty() {
            validate_request_key(request_key).map_err(invalid)?;
            if !request_key.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(InvalidArguments);
            }
        }
        let key = |name| {
            validate_key(args.text(name)?)
                .map(String::from)
                .map_err(invalid)
        };
        let revision = || -> Result<Option<u64>, Error> {
            let raw = args.text("expected_revision")?;
            if raw.is_empty() {
                return Ok(None);
            }
            let value = parse_positive_u64(raw)?;
            next_revision(value).map_err(invalid)?;
            Ok(Some(value))
        };
        let change = match permission {
            Register => Change::Register {
                customer_id: parse_positive_u64(args.text("customer_id")?)?,
                tier: key("tier_key")?,
                profile: fields(args)?,
            },
            UpdateProfile => Change::Update {
                account_id: parse_positive_u64(args.text("account_id")?)?,
                revision: revision()?.ok_or(InvalidArguments)?,
                changes: fields(args)?,
            },
            DefineTier => Change::Tier {
                key: key("tier_key")?,
                revision: revision()?,
                approval_required: args.flag("approval_required")?,
                active: args.flag("active")?,
            },
            DefineField => {
                let max_len =
                    u32::try_from(args.positive("max_len")?).map_err(|_| InvalidArguments)?;
                validate_max_len(max_len).map_err(invalid)?;
                Change::Field {
                    key: key("field_key")?,
                    revision: revision()?,
                    required: args.flag("required")?,
                    max_len,
                    active: args.flag("active")?,
                }
            }
        };
        Ok(Self {
            preview,
            request_key: request_key.into(),
            change,
        })
    }
}

#[derive(Serialize, Eq, PartialEq)]
enum Locked {
    Replay {
        account_id: u64,
    },
    Registration {
        account_id: u64,
        tier_revision: u64,
        approval_required: bool,
        fields: Vec<(String, u64)>,
    },
    Edit {
        customer_id: u64,
        merged: Values,
        fields: Vec<(String, u64)>,
    },
    Tier(Option<(i64, bool, bool)>),
    Field(Option<(i64, bool, i32, bool)>),
}

pub struct ProfileSnapshot {
    scope: ProfileScope,
    proposal: Proposal,
    command: ProfileCommand,
    locked: Locked,
}

async fn definitions(
    tx: &mut Tx<'_>,
    store: i64,
    profile: &Values,
) -> Result<Vec<(String, u64)>, Error> {
    let defs = lock_active_profile_field_defs_for_share(tx, store)
        .await
        .map_err(unavailable)?;
    // Validate the complete map so a retained inactive key also stops the edit.
    validate_profile(profile, &defs).map_err(invalid)?;
    Ok(defs
        .into_iter()
        .map(|d| (d.field_key, d.revision))
        .collect())
}

impl ProfileScope {
    fn subject(&self, values: &Values) -> Result<(u64, u64), Error> {
        if !values.keys().all(|k| self.fields.contains(k)) {
            return Err(Error::Unavailable);
        }
        let (account, customer) = self.account.ok_or(Error::Unavailable)?;
        to_positive_i64(account).map_err(invalid)?;
        to_positive_i64(customer).map_err(invalid)?;
        Ok((account, customer))
    }
}

impl Proposal {
    fn registration(&self, account_id: u64) -> Result<RegistrationInput, Error> {
        let Change::Register {
            customer_id,
            tier,
            profile,
        } = &self.change
        else {
            return Err(InvalidArguments);
        };
        Ok(RegistrationInput {
            account_id,
            customer_id: *customer_id,
            tier_key: tier.clone(),
            request_key: self.request_key.clone(),
            profile: profile.clone(),
        })
    }

    async fn lock(&self, tx: &mut Tx<'_>, scope: &ProfileScope) -> Result<Locked, Error> {
        let actor = scope.actor;
        let store = to_positive_i64(actor.store).map_err(invalid)?;
        require_read_committed(tx).await.map_err(unavailable)?;
        Ok(match &self.change {
            Change::Register {
                customer_id,
                tier,
                profile,
            } => {
                let (account_id, customer) = scope.subject(profile)?;
                if customer != *customer_id {
                    return Err(Error::Unavailable);
                }
                let registration = self.registration(account_id)?;
                let fingerprint = compute_request_fingerprint(actor.store, &registration, false);
                let matches: Vec<bool> = sqlx::query_scalar(
                    "SELECT account_id = $2 AND customer_id = $3 AND request_key = $4
                            AND request_fingerprint = $5 AND erased_at_ms IS NULL
                     FROM baskrel_customer_accounts.accounts
                     WHERE store = $1 AND (account_id = $2 OR request_key = $4)
                     ORDER BY account_id FOR UPDATE",
                )
                .bind(store)
                .bind(account_id as i64)
                .bind(customer as i64)
                .bind(&self.request_key)
                .bind(fingerprint.as_slice())
                .fetch_all(&mut **tx)
                .await
                .map_err(|_| Error::Unavailable)?;
                match matches.as_slice() {
                    [true] => return Ok(Locked::Replay { account_id }),
                    [] => {}
                    _ => return Err(Error::Unavailable),
                }
                // Staff signup is not proof of entitlement to an existing customer.
                if sqlx::query("SELECT FROM baskrel_customer_accounts.customers WHERE store = $1 AND customer_id = $2")
                    .bind(store)
                    .bind(customer as i64)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(|_| Error::Unavailable)?
                    .is_some()
                {
                    return Err(Error::Unavailable);
                }
                let tier = lock_active_tier_for_share(tx, store, tier)
                    .await
                    .map_err(unavailable)?;
                Locked::Registration {
                    account_id,
                    tier_revision: tier.revision,
                    approval_required: tier.approval_required,
                    fields: definitions(tx, store, profile).await?,
                }
            }
            Change::Update {
                account_id,
                revision,
                changes,
            } => {
                let (id, customer) = scope.subject(changes)?;
                if id != *account_id || changes.is_empty() {
                    return Err(Error::Unavailable);
                }
                let account =
                    lock_account_for_update(tx, store, to_positive_i64(id).map_err(invalid)?)
                        .await
                        .map_err(unavailable)?;
                if account.customer_id != customer
                    || account.erased_at_ms.is_some()
                    || account.revision != *revision
                {
                    return Err(Error::Unavailable);
                }
                let mut merged = account.profile;
                merged.extend(changes.clone());
                Locked::Edit {
                    customer_id: customer,
                    fields: definitions(tx, store, &merged).await?,
                    merged,
                }
            }
            Change::Tier { key, revision, .. } => {
                let current: Option<(i64,bool,bool)> = sqlx::query_as(
                    "SELECT revision, approval_required, active FROM baskrel_customer_accounts.tier_defs
                     WHERE store = $1 AND tier_key = $2 FOR UPDATE",
                )
                .bind(store)
                .bind(key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|_| Error::Unavailable)?;
                if current.map(|row| row.0 as u64) != *revision {
                    return Err(Error::Unavailable);
                }
                Locked::Tier(current)
            }
            Change::Field { key, revision, .. } => {
                if !scope.fields.contains(key) {
                    return Err(Error::Unavailable);
                }
                let current: Option<(i64,bool,i32,bool)> = sqlx::query_as(
                    "SELECT revision, required, max_len, active FROM baskrel_customer_accounts.profile_field_defs
                     WHERE store = $1 AND field_key = $2 FOR UPDATE",
                )
                .bind(store)
                .bind(key)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|_| Error::Unavailable)?;
                if current.map(|row| row.0 as u64) != *revision {
                    return Err(Error::Unavailable);
                }
                Locked::Field(current)
            }
        })
    }
}

impl ProfileSnapshot {
    /// Use the admitted name and arguments. Derive scope from live server assignments.
    pub async fn load(
        tx: &mut Tx<'_>,
        scope: &ProfileScope,
        name: &str,
        args: &Arguments,
    ) -> Result<Self, Error> {
        let permission = tools()
            .into_iter()
            .find(|t| t.name == name)
            .ok_or(Error::UnknownTool)?
            .permission;
        let proposal = Proposal::parse(permission, args)?;
        let actor = scope.actor;
        let locked = proposal.lock(tx, scope).await?;
        let target = match &proposal.change {
            Change::Register { .. } | Change::Update { .. } => {
                scope.account.ok_or(Error::Unavailable)?.0
            }
            Change::Tier { .. } | Change::Field { .. } => actor.store,
        };
        let terms = serde_json::to_vec(&("accounts.v1", actor.store, &proposal, &locked))
            .map_err(|_| InvalidArguments)?;
        let command = ProfileCommand {
            actor: binding(actor),
            permission,
            target,
            preview: proposal.preview,
            digest: Sha256::digest(terms).into(),
        };
        Ok(Self {
            scope: scope.clone(),
            proposal,
            command,
            locked,
        })
    }

    fn prepare(
        &self,
        permission: ProfilePermission,
        args: &Arguments,
    ) -> Result<ProfileCommand, Error> {
        if permission != self.command.permission
            || Proposal::parse(permission, args)? != self.proposal
        {
            return Err(InvalidArguments);
        }
        Ok(self.command.clone())
    }

    /// Project permitted edits only, after authorization for the same locked terms.
    pub fn preview(&self, command: &ProfileCommand) -> Result<Output<ProfilePermission>, Error> {
        if command != &self.command {
            return Err(Error::Unavailable);
        }
        let mut out = Output::new();
        match &self.locked {
            Locked::Replay { account_id } => return Ok(registration_receipt(*account_id, true)),
            Locked::Registration {
                approval_required, ..
            } => {
                out.insert("approval_required", Field::Flag(*approval_required));
            }
            Locked::Tier(Some((revision, prior, was_active))) => {
                out.insert("expected_revision", text(revision));
                out.insert("previous_approval_required", Field::Flag(*prior));
                out.insert("previous_active", Field::Flag(*was_active));
            }
            Locked::Field(Some((revision, prior, len, was_active))) => {
                out.insert("expected_revision", text(revision));
                out.insert("previous_required", Field::Flag(*prior));
                out.insert("previous_max_len", Field::Integer((*len).into()));
                out.insert("previous_active", Field::Flag(*was_active));
            }
            Locked::Edit { .. } | Locked::Tier(None) | Locked::Field(None) => {}
        }
        match &self.proposal.change {
            Change::Register {
                customer_id,
                tier,
                profile,
            } => {
                out.insert("account_id", text(command.target));
                out.insert("customer_id", text(customer_id));
                out.insert("tier_key", text(tier));
                out.insert(
                    "changes",
                    text(serde_json::to_string(profile).map_err(|_| InvalidArguments)?),
                );
            }
            Change::Update {
                account_id,
                revision,
                changes,
            } => {
                out.insert("account_id", text(account_id));
                out.insert("expected_revision", text(revision));
                out.insert(
                    "changes",
                    text(serde_json::to_string(changes).map_err(|_| InvalidArguments)?),
                );
            }
            Change::Tier {
                key,
                approval_required,
                active,
                ..
            } => {
                out.insert("tier_key", text(key));
                out.insert("active", Field::Flag(*active));
                out.insert("approval_required", Field::Flag(*approval_required));
            }
            Change::Field {
                key,
                required,
                max_len,
                active,
                ..
            } => {
                out.insert("field_key", text(key));
                out.insert("active", Field::Flag(*active));
                out.insert("required", Field::Flag(*required));
                out.insert("max_len", Field::Integer((*max_len).into()));
            }
        }
        Ok(out)
    }

    /// Consume the checked host permit first. Execute with this fresh snapshot in the same transaction.
    pub async fn apply(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        now_ms: i64,
        command: ProfileCommand,
    ) -> Result<Output<ProfilePermission>, Error> {
        if binding(actor) != command.actor || command != self.command || command.preview {
            return Err(Error::Unavailable);
        }
        if self.proposal.lock(tx, &self.scope).await? != self.locked {
            return Err(Error::Unavailable);
        }
        let mut out = Output::new();
        let revision = match &self.proposal.change {
            Change::Register { .. } => {
                if let Locked::Replay { account_id } = self.locked {
                    return Ok(registration_receipt(account_id, true));
                }
                let input = self.proposal.registration(command.target)?;
                let receipt = register_account(tx, actor.store, &input, actor.person, now_ms)
                    .await
                    .map_err(unavailable)?;
                if receipt.account.erased_at_ms.is_some() {
                    return Err(Error::Unavailable);
                }
                return Ok(registration_receipt(input.account_id, receipt.replayed));
            }
            Change::Update {
                account_id,
                revision,
                ..
            } => {
                let Locked::Edit { merged, .. } = &self.locked else {
                    return Err(Error::Unavailable);
                };
                out.insert("account_id", text(account_id));
                update_profile(
                    tx,
                    actor.store,
                    *account_id,
                    *revision,
                    merged,
                    actor.person,
                    now_ms,
                )
                .await
                .map_err(unavailable)?
                .revision
            }
            Change::Tier {
                key,
                revision,
                approval_required,
                active,
            } => {
                let input = TierDefInput {
                    tier_key: key.clone(),
                    approval_required: *approval_required,
                    active: *active,
                };
                upsert_tier_def(tx, actor.store, input, *revision, actor.person, now_ms)
                    .await
                    .map_err(unavailable)?
                    .revision
            }
            Change::Field {
                key,
                revision,
                required,
                max_len,
                active,
            } => {
                let input = ProfileFieldDefInput {
                    field_key: key.clone(),
                    required: *required,
                    max_len: *max_len,
                    active: *active,
                };
                upsert_profile_field_def(tx, actor.store, input, *revision, actor.person, now_ms)
                    .await
                    .map_err(unavailable)?
                    .revision
            }
        };
        out.insert("revision", text(revision));
        Ok(out)
    }
}

fn registration_receipt(account_id: u64, replayed: bool) -> Output<ProfilePermission> {
    // Registration always creates revision 1. A retry must not disclose subsequent edits.
    Output::from([
        ("account_id", text(account_id)),
        ("revision", text(1)),
        ("replayed", Field::Flag(replayed)),
    ])
}

fn text(value: impl ToString) -> Field<ProfilePermission> {
    Field::Untrusted {
        source: "accounts",
        text: value.to_string(),
    }
}
