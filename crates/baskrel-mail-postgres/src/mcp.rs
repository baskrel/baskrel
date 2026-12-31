//! Both order and mail callers register the same tools, grants and command terms.
//! Resolve the current assignment and exact store-owned link again on every load.
//! Resolve the strongest tier across [prerequisites] and the discovery grant.
use crate::{
    OutboxStatus, enqueue, outbox, requeue_dead_letter, set_invoice_trigger_checked, triggers,
};
use baskrel_access::{Actor, Operation, Permission, Profile, Protection};
use baskrel_mail::{AuditOutcome, InvoiceDispatchTrigger as Trigger, OutboundMessage};
use baskrel_mcp::{Arguments, Error, Field, Input, Output, Registry, Tool};
use baskrel_orders_postgres::mcp::OrderScope;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeSet;

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum MailPermission {
    Status,
    DeliveryAudit,
    Requeue,
    Resend,
    GetInvoiceTrigger,
    SetInvoiceTrigger,
}
use MailPermission::*;

impl Permission for MailPermission {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}

pub fn prerequisites(permission: MailPermission) -> &'static [MailPermission] {
    match permission {
        Requeue | Resend => &[Status],
        SetInvoiceTrigger => &[GetInvoiceTrigger],
        Status | DeliveryAudit | GetInvoiceTrigger => &[],
    }
}

const ORDER: Input = Input::Text("order_id", 19);
const OUTBOX: Input = Input::Text("outbox_id", 19);
const PREVIEW: Input = Input::Flag("preview");
const KEY: Input = Input::Text("request_key", 128);

pub fn tools() -> Vec<Tool<MailCommand, MailSnapshot>> {
    let tool = |name, description, permission, inputs| Tool {
        name,
        description,
        permission,
        inputs,
        prepare,
    };
    vec![
        tool(
            "mail.status",
            "Check order delivery state and times. Leave outbox_id empty for the linked receipt.",
            Status,
            &[ORDER, OUTBOX],
        ),
        tool(
            "mail.delivery_audit",
            "List 1–50 safe delivery outcomes for an order, starting at offset 0.",
            DeliveryAudit,
            &[
                ORDER,
                OUTBOX,
                Input::Text("offset", 19),
                Input::Positive("limit"),
            ],
        ),
        tool(
            "mail.requeue",
            "Retry a failed order delivery on the original queue item.",
            Requeue,
            &[ORDER, OUTBOX, PREVIEW, KEY],
        ),
        tool(
            "mail.resend",
            "Queue a new copy of a delivered order document for the verified original recipient.",
            Resend,
            &[ORDER, OUTBOX, PREVIEW, KEY],
        ),
        tool(
            "mail.get_invoice_trigger",
            "Read automatic invoice statuses. Empty text means absent and [] means manual.",
            GetInvoiceTrigger,
            &[],
        ),
        tool(
            "mail.set_invoice_trigger",
            "Compare expected_statuses_json with current settings. Supply up to 50 statuses as a JSON array or [] for manual.",
            SetInvoiceTrigger,
            &[
                Input::Text("expected_statuses_json", 4096),
                Input::Text("statuses_json", 4096),
                PREVIEW,
                KEY,
            ],
        ),
    ]
}

pub fn registry() -> Result<Registry<MailCommand, MailSnapshot>, Error> {
    let mut registry = Registry::new(tools())?;
    for tool in tools() {
        registry.require(tool.name, prerequisites(tool.permission).iter().copied())?;
    }
    Ok(registry)
}

/// One allowed outbox record from the store's trusted order mapping. For a
/// resend, rebuild the intended envelope and document independently of mail
/// storage under the parent lock, including its verified original destination.
#[derive(Clone, Copy)]
pub struct OrderMail<'a> {
    pub store: u64,
    pub order_id: i64,
    pub outbox_id: i64,
    pub verified: Option<&'a OutboundMessage>,
}

#[derive(Clone, Copy)]
pub struct MailScope<'a> {
    pub orders: OrderScope<'a>,
    pub linked: Option<OrderMail<'a>>,
    /// The store-wide identity allocated by the host for this request key.
    pub command_id: Option<u64>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
enum Request {
    Delivery {
        order: i64,
        outbox: Option<i64>,
        page: Option<(i64, i64)>,
    },
    Get,
    Set {
        expected: Option<Trigger>,
        next: Trigger,
    },
}

fn decimal(raw: &str) -> Result<i64, Error> {
    if !raw.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::InvalidArguments);
    }
    raw.parse().map_err(|_| Error::InvalidArguments)
}

fn trigger(raw: &str) -> Result<Trigger, Error> {
    let list: Vec<String> = serde_json::from_str(raw).map_err(|_| Error::InvalidArguments)?;
    if list.is_empty() {
        return Ok(Trigger::ManualOnly);
    }
    let count = list.len();
    let statuses: BTreeSet<_> = list.into_iter().collect();
    if count > 50 || statuses.len() != count {
        return Err(Error::InvalidArguments);
    }
    let policy = Trigger::OnOrderStatuses { statuses };
    policy.validate().map_err(|_| Error::InvalidArguments)?;
    Ok(policy)
}

fn parse(permission: MailPermission, args: &Arguments) -> Result<(Request, bool), Error> {
    let preview = if matches!(permission, Requeue | Resend | SetInvoiceTrigger) {
        let preview = args.flag("preview")?;
        let key = args.text("request_key")?;
        if (!preview && key.is_empty()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::InvalidArguments);
        }
        preview
    } else {
        false
    };
    let request = match permission {
        GetInvoiceTrigger => Request::Get,
        SetInvoiceTrigger => {
            let raw = args.text("expected_statuses_json")?;
            Request::Set {
                expected: (!raw.is_empty()).then(|| trigger(raw)).transpose()?,
                next: trigger(args.text("statuses_json")?)?,
            }
        }
        Status | DeliveryAudit | Requeue | Resend => {
            let order = decimal(args.text("order_id")?)?;
            let raw = args.text("outbox_id")?;
            let outbox = (!raw.is_empty()).then(|| decimal(raw)).transpose()?;
            if order == 0 || outbox == Some(0) {
                return Err(Error::InvalidArguments);
            }
            let page = if permission == DeliveryAudit {
                let limit = args.positive("limit")?;
                if limit > 50 {
                    return Err(Error::InvalidArguments);
                }
                Some((decimal(args.text("offset")?)?, limit as i64))
            } else {
                None
            };
            Request::Delivery {
                order,
                outbox,
                page,
            }
        }
    };
    Ok((request, preview))
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
enum Current {
    Trigger(Option<Trigger>),
    Delivery {
        revision: i64,
        outbox_id: i64,
        lease: i64,
        fingerprint: [u8; 32],
        status: OutboxStatus,
        created: i64,
        updated: i64,
        accepted: Option<i64>,
        scrubbed: Option<i64>,
        events: Vec<(AuditOutcome, i64)>,
    },
}

/// The host binds the session, policy revision and request key. Only the
/// in-transaction snapshot may carry the verified message.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct MailCommand {
    store: u64,
    person: u64,
    client: u64,
    profile: Option<u64>,
    command_id: Option<u64>,
    permission: MailPermission,
    request: Request,
    preview: bool,
    current: Current,
}

impl Operation for MailCommand {
    type Permission = MailPermission;
    fn permission(&self) -> MailPermission {
        self.permission
    }
    fn target(&self) -> u64 {
        match self.current {
            Current::Delivery { outbox_id, .. } => outbox_id as u64,
            Current::Trigger(_) => self.store,
        }
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<MailPermission>) -> bool {
        self.actor() == actor
            && grants.contains(&self.permission)
            && prerequisites(self.permission)
                .iter()
                .all(|p| grants.contains(p))
    }
}

impl MailCommand {
    fn actor(&self) -> Actor {
        Actor {
            store: self.store,
            person: self.person,
            client: self.client,
            profile: self.profile.map_or(Profile::Admin, Profile::Staff),
        }
    }
    pub fn order_id(&self) -> Option<i64> {
        match self.request {
            Request::Delivery { order, .. } => Some(order),
            _ => None,
        }
    }
}

pub struct MailSnapshot {
    command: MailCommand,
    copy: Option<OutboundMessage>,
}

fn prepare(snapshot: &MailSnapshot, args: &Arguments) -> Result<MailCommand, Error> {
    let command = &snapshot.command;
    let (request, preview) = parse(command.permission, args)?;
    if request != command.request || preview != command.preview {
        return Err(Error::InvalidArguments);
    }
    Ok(command.clone())
}

impl MailSnapshot {
    pub fn command(&self) -> &MailCommand {
        &self.command
    }

    pub async fn load(
        tx: &mut Tx<'_>,
        scope: MailScope<'_>,
        name: &str,
        args: &Arguments,
    ) -> Result<Self, Error> {
        let permission = tools()
            .into_iter()
            .find(|tool| tool.name == name)
            .ok_or(Error::UnknownTool)?
            .permission;
        let (request, preview) = parse(permission, args)?;
        Self::lock(tx, scope, permission, request, preview).await
    }

    pub async fn reload(
        tx: &mut Tx<'_>,
        scope: MailScope<'_>,
        original: &MailCommand,
    ) -> Result<Self, Error> {
        let snapshot = Self::lock(
            tx,
            scope,
            original.permission,
            original.request.clone(),
            original.preview,
        )
        .await?;
        if &snapshot.command != original {
            return Err(Error::Unavailable);
        }
        Ok(snapshot)
    }

    async fn lock(
        tx: &mut Tx<'_>,
        scope: MailScope<'_>,
        permission: MailPermission,
        request: Request,
        preview: bool,
    ) -> Result<Self, Error> {
        let actor = scope.orders.actor;
        let store = actor.store;
        let command_id = if !preview && matches!(permission, Requeue | Resend | SetInvoiceTrigger) {
            Some(
                scope
                    .command_id
                    .filter(|id| *id > 0)
                    .ok_or(Error::Unavailable)?,
            )
        } else {
            None
        };
        let mut copy = None;
        let current = match (&request, permission) {
            (Request::Get, GetInvoiceTrigger) | (Request::Set { .. }, SetInvoiceTrigger) => {
                let current = triggers::read_trigger(tx, store, true)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                if let Request::Set { expected, .. } = &request
                    && current != *expected
                {
                    return Err(Error::Unavailable);
                }
                Current::Trigger(current)
            }
            (
                Request::Delivery {
                    order,
                    outbox,
                    page,
                },
                _,
            ) => {
                let link = scope
                    .linked
                    .filter(|link| {
                        link.store == store
                            && link.order_id == *order
                            && outbox.is_none_or(|id| id == link.outbox_id)
                    })
                    .ok_or(Error::Unavailable)?;
                let parent = scope
                    .orders
                    .lock(tx, *order)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                let row = outbox::lock_order_mail(tx, store, link.outbox_id)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                let mut events = Vec::new();
                match permission {
                    DeliveryAudit => {
                        let (offset, limit) = page.ok_or(Error::InvalidArguments)?;
                        events = outbox::delivery_states(tx, store, row.id, offset, limit)
                            .await
                            .map_err(|_| Error::Unavailable)?;
                    }
                    Requeue => {
                        outbox::check_requeue(
                            tx,
                            row.id,
                            row.sensitivity,
                            row.scrubbed_at_ms,
                            row.status,
                        )
                        .await
                        .map_err(|_| Error::Unavailable)?;
                        outbox::check_live_attempt(tx, &row, None)
                            .await
                            .map_err(|_| Error::Unavailable)?;
                    }
                    Resend => {
                        copy = Some(
                            outbox::verified_copy(
                                tx,
                                &row,
                                link.verified.ok_or(Error::Unavailable)?,
                                command_id,
                            )
                            .await
                            .map_err(|_| Error::Unavailable)?,
                        )
                    }
                    Status => {}
                    _ => return Err(Error::InvalidArguments),
                }
                Current::Delivery {
                    revision: parent.revision,
                    outbox_id: row.id,
                    lease: row.lease_token,
                    fingerprint: row.payload_fingerprint,
                    status: row.status,
                    created: row.created_at_ms,
                    updated: row.updated_at_ms,
                    accepted: row.provider_accepted_at_ms,
                    scrubbed: row.scrubbed_at_ms,
                    events,
                }
            }
            _ => return Err(Error::Unavailable),
        };
        let profile = match actor.profile {
            Profile::Admin => None,
            Profile::Staff(id) => Some(id),
        };
        Ok(Self {
            command: MailCommand {
                store,
                person: actor.person,
                client: actor.client,
                profile,
                command_id,
                permission,
                request,
                preview,
                current,
            },
            copy,
        })
    }

    /// Project only the safe terms after the host has authorized the relevant read effects.
    pub fn preview(&self, command: &MailCommand) -> Result<Output<MailPermission>, Error> {
        if command != &self.command {
            return Err(Error::Unavailable);
        }
        let mut out = Output::new();
        let mut put = |source, text| {
            out.insert(source, Field::Untrusted { source, text });
        };
        match &command.current {
            Current::Trigger(current) => {
                let encode = |trigger: &Trigger| match trigger {
                    Trigger::ManualOnly => "[]".to_owned(),
                    Trigger::OnOrderStatuses { statuses } => json!(statuses).to_string(),
                };
                put(
                    "statuses_json",
                    current.as_ref().map(encode).unwrap_or_default(),
                );
                if let Request::Set { next, .. } = &command.request {
                    put("next_statuses_json", encode(next));
                }
            }
            Current::Delivery { events, .. } if command.permission == DeliveryAudit => {
                let events: Vec<_> = events
                    .iter()
                    .map(|(outcome, at)| json!({"outcome":outcome,"occurred_at_ms":at.to_string()}))
                    .collect();
                put("events", json!(events).to_string());
            }
            Current::Delivery {
                status,
                created,
                updated,
                accepted,
                ..
            } => {
                put("status", status.as_str().into());
                put("created_at_ms", created.to_string());
                put("updated_at_ms", updated.to_string());
                if let Some(at) = accepted {
                    put("accepted_at_ms", at.to_string());
                }
                if matches!(command.permission, Resend | Requeue) {
                    out.insert("new_copy", Field::Flag(command.permission == Resend));
                }
            }
        }
        Ok(out)
    }

    /// Consume the command from the matching permit while all locks are held.
    pub async fn apply(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        now_ms: i64,
        command: MailCommand,
    ) -> Result<Output<MailPermission>, Error> {
        if command.actor() != actor || command != self.command {
            return Err(Error::Unavailable);
        }
        if command.preview {
            return self.preview(&command);
        }
        match command.permission {
            Requeue => {
                let Current::Delivery { outbox_id, .. } = command.current else {
                    return Err(Error::Unavailable);
                };
                requeue_dead_letter(tx, actor.store, outbox_id, now_ms)
                    .await
                    .map_err(|_| Error::Unavailable)?;
            }
            Resend => {
                enqueue(
                    tx,
                    actor.store,
                    now_ms,
                    self.copy.as_ref().ok_or(Error::Unavailable)?,
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            }
            SetInvoiceTrigger => {
                let Request::Set { expected, next } = command.request else {
                    return Err(Error::Unavailable);
                };
                set_invoice_trigger_checked(
                    tx,
                    actor.store,
                    actor.person,
                    now_ms,
                    expected.as_ref(),
                    &next,
                )
                .await
                .map_err(|_| Error::Unavailable)?;
                return Ok(Output::from([("updated", Field::Flag(true))]));
            }
            _ => return self.preview(&command),
        }
        let mut out = Output::from([
            ("new_copy", Field::Flag(command.permission == Resend)),
            (
                "status",
                Field::Untrusted {
                    source: "status",
                    text: OutboxStatus::Pending.as_str().into(),
                },
            ),
        ]);
        if command.permission == Requeue {
            out.insert(
                "updated_at_ms",
                Field::Untrusted {
                    source: "updated_at_ms",
                    text: now_ms.to_string(),
                },
            );
        }
        Ok(out)
    }
}
