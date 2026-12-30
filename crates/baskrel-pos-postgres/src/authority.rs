//! Durable `baskrel-access-postgres` permission/operation adapters and sealed
//! typed permit handoff for protected POS writes.

use baskrel_access::{Actor, Authorized, Operation, Permission, Protection};
use baskrel_access_postgres::{StoredOperation, StoredPermission};
use baskrel_pos::authority::{PosCommand, PosCommandEffect, PosPermission, PosReturnDisposition};
use baskrel_pos::basket::DiscountTarget;
use std::collections::BTreeSet;

// v2 adds cutoff (`post_close`), `variance_reason`, and currency bindings.
const ENCODING_VERSION: u8 = 2;

/// Durable `baskrel-access-postgres` permission wrapper with stable wire codes `1..=11`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DurablePosPermission(pub PosPermission);

impl Permission for DurablePosPermission {
    fn protection(self) -> Protection {
        self.0.protection()
    }
}

impl StoredPermission for DurablePosPermission {
    fn code(self) -> u32 {
        match self.0 {
            PosPermission::OpenSession => 1,
            PosPermission::CloseSession => 2,
            PosPermission::ParkBasket => 3,
            PosPermission::LookupItem => 4,
            PosPermission::Checkout => 5,
            PosPermission::ApplyCashierCoupon => 6,
            PosPermission::RecordCashMovement => 7,
            PosPermission::ManualDiscountOverride => 8,
            PosPermission::TenderReclassify => 9,
            PosPermission::ProcessReturn => 10,
            PosPermission::RecordPostCloseVariance => 11,
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        Some(Self(match code {
            1 => PosPermission::OpenSession,
            2 => PosPermission::CloseSession,
            3 => PosPermission::ParkBasket,
            4 => PosPermission::LookupItem,
            5 => PosPermission::Checkout,
            6 => PosPermission::ApplyCashierCoupon,
            7 => PosPermission::RecordCashMovement,
            8 => PosPermission::ManualDiscountOverride,
            9 => PosPermission::TenderReclassify,
            10 => PosPermission::ProcessReturn,
            11 => PosPermission::RecordPostCloseVariance,
            _ => return None,
        }))
    }
}

/// Durable effect-bearing POS command suitable for `baskrel_access_postgres::run`
/// and `baskrel_access_postgres::execute`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurablePosCommand {
    pub command_id: u64,
    pub command: PosCommand,
}

impl Operation for DurablePosCommand {
    type Permission = DurablePosPermission;

    fn permission(&self) -> Self::Permission {
        DurablePosPermission(self.command.permission())
    }

    fn target(&self) -> u64 {
        self.command.target()
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Self::Permission>) -> bool {
        let mapped: BTreeSet<PosPermission> = grants.iter().map(|g| g.0).collect();
        self.command.in_scope(actor, &mapped)
    }
}

fn push_string(out: &mut Vec<u8>, value: &str) {
    let len = u32::try_from(value.len()).expect("POS command string fits in u32");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn push_opt_u64(out: &mut Vec<u8>, value: Option<u64>) {
    match value {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
}

fn push_opt_i64(out: &mut Vec<u8>, value: Option<i64>) {
    match value {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
}

fn push_opt_string(out: &mut Vec<u8>, value: Option<&str>) {
    match value {
        None => out.push(0),
        Some(s) => {
            out.push(1);
            push_string(out, s);
        }
    }
}

fn push_refunds(out: &mut Vec<u8>, refunds: &[(u64, String, i64, i64)]) {
    let count = u32::try_from(refunds.len()).expect("POS command refund count fits in u32");
    out.extend_from_slice(&count.to_be_bytes());
    for (capture_payment_id, tender_code, applied_minor, physical_cash_minor) in refunds {
        out.extend_from_slice(&capture_payment_id.to_be_bytes());
        push_string(out, tender_code);
        out.extend_from_slice(&applied_minor.to_be_bytes());
        out.extend_from_slice(&physical_cash_minor.to_be_bytes());
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.bytes.len() < n {
            return None;
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }

    fn currency(&mut self) -> Option<[u8; 3]> {
        self.take(3)?.try_into().ok()
    }

    fn string(&mut self) -> Option<String> {
        let len = usize::try_from(self.u32()?).ok()?;
        let raw = self.take(len)?;
        std::str::from_utf8(raw).ok().map(ToOwned::to_owned)
    }

    fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn opt_u64(&mut self) -> Option<Option<u64>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.u64()?)),
            _ => None,
        }
    }

    fn opt_i64(&mut self) -> Option<Option<i64>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.i64()?)),
            _ => None,
        }
    }

    fn opt_string(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.string()?)),
            _ => None,
        }
    }

    fn refunds(&mut self) -> Option<Vec<(u64, String, i64, i64)>> {
        let count = usize::try_from(self.u32()?).ok()?;
        // Guard against bogus lengths claiming more bytes than remain (each item >= 28 bytes).
        if count > self.bytes.len() / 28 {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push((self.u64()?, self.string()?, self.i64()?, self.i64()?));
        }
        Some(out)
    }
}

impl StoredOperation for DurablePosCommand {
    fn command_id(&self) -> u64 {
        self.command_id
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        out.push(ENCODING_VERSION);
        out.extend_from_slice(&self.command_id.to_be_bytes());
        out.extend_from_slice(
            &DurablePosPermission(self.command.permission)
                .code()
                .to_be_bytes(),
        );
        out.extend_from_slice(&self.command.store.to_be_bytes());
        out.extend_from_slice(&self.command.register_id.to_be_bytes());
        out.extend_from_slice(&self.command.session_id.to_be_bytes());
        out.extend_from_slice(&self.command.expected_revision.to_be_bytes());
        push_opt_u64(&mut out, self.command.order_id);
        push_opt_i64(&mut out, self.command.amount_minor);
        match &self.command.effect {
            None => out.push(0),
            Some(PosCommandEffect::ManualOverride {
                target,
                amount_minor,
                currency,
            }) => {
                out.push(1);
                match target {
                    DiscountTarget::Line { line_id } => {
                        out.push(0);
                        out.extend_from_slice(&line_id.to_be_bytes());
                    }
                    DiscountTarget::Cart => out.push(1),
                }
                out.extend_from_slice(&amount_minor.to_be_bytes());
                out.extend_from_slice(currency);
            }
            Some(PosCommandEffect::Return {
                line_id,
                quantity_thousandths,
                disposition,
                currency,
                post_close,
                variance_reason,
                refunds,
            }) => {
                out.push(2);
                out.extend_from_slice(&line_id.to_be_bytes());
                out.extend_from_slice(&quantity_thousandths.to_be_bytes());
                out.push(match disposition {
                    PosReturnDisposition::Restock => 0,
                    PosReturnDisposition::Discard => 1,
                    PosReturnDisposition::Quarantine => 2,
                });
                out.extend_from_slice(currency);
                out.push(u8::from(*post_close));
                push_opt_string(&mut out, variance_reason.as_deref());
                push_refunds(&mut out, refunds);
            }
            Some(PosCommandEffect::AbortPaid {
                order_id,
                session_id,
                currency,
                post_close,
                variance_reason,
                refunds,
            }) => {
                out.push(3);
                out.extend_from_slice(&order_id.to_be_bytes());
                out.extend_from_slice(&session_id.to_be_bytes());
                out.extend_from_slice(currency);
                out.push(u8::from(*post_close));
                push_opt_string(&mut out, variance_reason.as_deref());
                push_refunds(&mut out, refunds);
            }
            Some(PosCommandEffect::Reclassify {
                original_payment_id,
                from_tender_code,
                to_tender_code,
                amount_minor,
                currency,
                post_close,
            }) => {
                out.push(4);
                out.extend_from_slice(&original_payment_id.to_be_bytes());
                push_string(&mut out, from_tender_code);
                push_string(&mut out, to_tender_code);
                out.extend_from_slice(&amount_minor.to_be_bytes());
                out.extend_from_slice(currency);
                out.push(u8::from(*post_close));
            }
            Some(PosCommandEffect::PostCloseVariance {
                order_id,
                tender_code,
                delta_minor,
                currency,
            }) => {
                out.push(5);
                push_opt_u64(&mut out, *order_id);
                push_opt_string(&mut out, tender_code.as_deref());
                out.extend_from_slice(&delta_minor.to_be_bytes());
                out.extend_from_slice(currency);
            }
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader { bytes };
        if r.u8()? != ENCODING_VERSION {
            return None;
        }
        let command_id = r.u64()?;
        let permission = DurablePosPermission::from_code(r.u32()?)?.0;
        let store = r.u64()?;
        let register_id = r.u64()?;
        let session_id = r.u64()?;
        let expected_revision = r.u64()?;
        let order_id = r.opt_u64()?;
        let amount_minor = r.opt_i64()?;
        let effect = match r.u8()? {
            0 => None,
            1 => {
                let target = match r.u8()? {
                    0 => DiscountTarget::Line { line_id: r.u64()? },
                    1 => DiscountTarget::Cart,
                    _ => return None,
                };
                Some(PosCommandEffect::ManualOverride {
                    target,
                    amount_minor: r.i64()?,
                    currency: r.currency()?,
                })
            }
            2 => {
                let line_id = r.u64()?;
                let quantity_thousandths = r.i64()?;
                let disposition = match r.u8()? {
                    0 => PosReturnDisposition::Restock,
                    1 => PosReturnDisposition::Discard,
                    2 => PosReturnDisposition::Quarantine,
                    _ => return None,
                };
                let currency = r.currency()?;
                let post_close = r.bool()?;
                let variance_reason = r.opt_string()?;
                let refunds = r.refunds()?;
                Some(PosCommandEffect::Return {
                    line_id,
                    quantity_thousandths,
                    disposition,
                    currency,
                    post_close,
                    variance_reason,
                    refunds,
                })
            }
            3 => Some(PosCommandEffect::AbortPaid {
                order_id: r.u64()?,
                session_id: r.u64()?,
                currency: r.currency()?,
                post_close: r.bool()?,
                variance_reason: r.opt_string()?,
                refunds: r.refunds()?,
            }),
            4 => Some(PosCommandEffect::Reclassify {
                original_payment_id: r.u64()?,
                from_tender_code: r.string()?,
                to_tender_code: r.string()?,
                amount_minor: r.i64()?,
                currency: r.currency()?,
                post_close: r.bool()?,
            }),
            5 => Some(PosCommandEffect::PostCloseVariance {
                order_id: r.opt_u64()?,
                tender_code: r.opt_string()?,
                delta_minor: r.i64()?,
                currency: r.currency()?,
            }),
            _ => return None,
        };
        if !r.bytes.is_empty() {
            return None;
        }
        Some(Self {
            command_id,
            command: PosCommand {
                permission,
                store,
                register_id,
                session_id,
                expected_revision,
                order_id,
                amount_minor,
                effect,
            },
        })
    }
}

mod private {
    pub trait Sealed {}
}

/// Sealed linear permit accepted by protected `baskrel-pos-postgres` entrypoints.
///
/// Implemented solely for `Authorized<PosCommand>` and
/// `Authorized<DurablePosCommand>` so downstream callers cannot forge permits.
pub trait PosPermit: private::Sealed {
    fn into_pos_parts(self) -> (Actor, PosCommand);
}

impl private::Sealed for Authorized<PosCommand> {}
impl PosPermit for Authorized<PosCommand> {
    fn into_pos_parts(self) -> (Actor, PosCommand) {
        self.into_parts()
    }
}

impl private::Sealed for Authorized<DurablePosCommand> {}
impl PosPermit for Authorized<DurablePosCommand> {
    fn into_pos_parts(self) -> (Actor, PosCommand) {
        let (actor, durable) = self.into_parts();
        (actor, durable.command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_pos_permission_codes_round_trip() {
        for code in 1..=11 {
            let perm = DurablePosPermission::from_code(code).expect("valid code");
            assert_eq!(perm.code(), code);
        }
        assert_eq!(DurablePosPermission::from_code(0), None);
        assert_eq!(DurablePosPermission::from_code(12), None);
    }

    #[test]
    fn durable_pos_command_codec_is_canonical_and_lossless() {
        let samples = [
            None,
            Some(PosCommandEffect::ManualOverride {
                target: DiscountTarget::Line { line_id: 7 },
                amount_minor: 250,
                currency: *b"CAD",
            }),
            Some(PosCommandEffect::ManualOverride {
                target: DiscountTarget::Cart,
                amount_minor: 500,
                currency: *b"USD",
            }),
            Some(PosCommandEffect::Return {
                line_id: 3,
                quantity_thousandths: 1_000,
                disposition: PosReturnDisposition::Quarantine,
                currency: *b"CAD",
                post_close: true,
                variance_reason: Some("Post-close customer return".into()),
                refunds: vec![(11, "cash".into(), 502, 500), (12, "card".into(), 300, 0)],
            }),
            Some(PosCommandEffect::AbortPaid {
                order_id: 99,
                session_id: 4,
                currency: *b"CAD",
                post_close: true,
                variance_reason: Some("Session closed before abort".into()),
                refunds: vec![(21, "cash".into(), 2, 0)],
            }),
            Some(PosCommandEffect::Reclassify {
                original_payment_id: 42,
                from_tender_code: "cash".into(),
                to_tender_code: "card".into(),
                amount_minor: 800,
                currency: *b"CAD",
                post_close: false,
            }),
            Some(PosCommandEffect::PostCloseVariance {
                order_id: Some(99),
                tender_code: Some("cash".into()),
                delta_minor: -800,
                currency: *b"CAD",
            }),
        ];
        for (idx, effect) in samples.into_iter().enumerate() {
            let cmd = DurablePosCommand {
                command_id: 1_000 + idx as u64,
                command: PosCommand {
                    permission: PosPermission::ProcessReturn,
                    store: 1,
                    register_id: 2,
                    session_id: 3,
                    expected_revision: 4,
                    order_id: Some(99),
                    amount_minor: Some(800),
                    effect,
                },
            };
            let encoded = cmd.encode();
            assert_eq!(encoded[0], 2);
            let decoded = DurablePosCommand::decode(&encoded).expect("decode");
            assert_eq!(decoded, cmd);
            assert_eq!(decoded.encode(), encoded);

            let mut trailing = encoded.clone();
            trailing.push(0);
            assert_eq!(DurablePosCommand::decode(&trailing), None);

            let mut wrong_ver = encoded;
            wrong_ver[0] = 1;
            assert_eq!(DurablePosCommand::decode(&wrong_ver), None);
        }
    }
}
