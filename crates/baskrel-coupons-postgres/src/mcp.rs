use crate::rules::{StoredRule, decode_rule_json, normalize_code};
use crate::tier_store::{StoredTierSchedule, decode_tier_schedule_json};
use baskrel_access::{Actor, Operation, Permission, Protection};
use baskrel_coupons::tier::TierDiscountRule;
use baskrel_coupons::{Benefit, Rule};
use baskrel_mcp::{Arguments, Error as McpError, Input, Tool};
use std::collections::BTreeSet;

/// Permissions for coupon MCP tools.
///
/// `UpsertRule` and `UpsertTierSchedule` stay `Routine` only for creating or
/// making non-deactivating, non-loosening updates: `prepare` rejects
/// deactivating an active rule (forcing `coupons.deactivate_rule` under
/// `Confirm`), deactivating an active tier schedule, and high-impact rule edits
/// (`Benefit::Percent(10_000)`, removing or raising `usage_limit` or
/// `per_customer_limit`, and removing or extending `expires_at`). Hosts must
/// populate [`CouponSnapshot`] from the locked database row inside the
/// enclosing transaction before invoking `complete` or `complete_async`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum CouponPermission {
    Lookup,
    UpsertRule,
    DeactivateRule,
    UpsertTierSchedule,
    CleanupExpired,
}

impl Permission for CouponPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Lookup | Self::UpsertRule | Self::UpsertTierSchedule => Protection::Routine,
            Self::DeactivateRule | Self::CleanupExpired => Protection::Confirm,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CouponAction {
    Lookup {
        code: String,
        coupon_id: Option<u64>,
    },
    UpsertRule {
        code: String,
        rule: Box<Rule<[u8; 3]>>,
        active: bool,
        expected_revision: Option<u64>,
    },
    DeactivateRule {
        coupon_id: u64,
        expected_revision: u64,
    },
    UpsertTierSchedule {
        schedule: TierDiscountRule<[u8; 3]>,
        active: bool,
        expected_revision: Option<u64>,
    },
    CleanupExpired {
        now_sec: i64,
        limit: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CouponCommand {
    pub store: u64,
    pub action: CouponAction,
}

impl Operation for CouponCommand {
    type Permission = CouponPermission;

    fn permission(&self) -> Self::Permission {
        match &self.action {
            CouponAction::Lookup { .. } => CouponPermission::Lookup,
            CouponAction::UpsertRule { .. } => CouponPermission::UpsertRule,
            CouponAction::DeactivateRule { .. } => CouponPermission::DeactivateRule,
            CouponAction::UpsertTierSchedule { .. } => CouponPermission::UpsertTierSchedule,
            CouponAction::CleanupExpired { .. } => CouponPermission::CleanupExpired,
        }
    }

    fn target(&self) -> u64 {
        match &self.action {
            CouponAction::Lookup { coupon_id, .. } => coupon_id.unwrap_or(0),
            CouponAction::UpsertRule { rule, .. } => rule.id,
            CouponAction::DeactivateRule { coupon_id, .. } => *coupon_id,
            CouponAction::UpsertTierSchedule { schedule, .. } => schedule.id,
            CouponAction::CleanupExpired { .. } => self.store,
        }
    }

    fn in_scope(&self, actor: Actor, _grants: &BTreeSet<Self::Permission>) -> bool {
        actor.store == self.store
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CouponSnapshot {
    pub store: u64,
    pub rule: Option<StoredRule>,
    pub tier_schedule: Option<StoredTierSchedule>,
}

const LOOKUP_INPUTS: &[Input] = &[Input::Text("code", 64)];
const UPSERT_RULE_INPUTS: &[Input] = &[
    Input::Text("code", 64),
    Input::Text("rule_json", 16_384),
    Input::Flag("active"),
    Input::Text("expected_revision", 20),
];
const DEACTIVATE_RULE_INPUTS: &[Input] = &[
    Input::Positive("coupon_id"),
    Input::Text("expected_revision", 20),
];
const UPSERT_TIER_INPUTS: &[Input] = &[
    Input::Text("schedule_json", 16_384),
    Input::Flag("active"),
    Input::Text("expected_revision", 20),
];
const CLEANUP_INPUTS: &[Input] = &[Input::Text("now_sec", 20), Input::Positive("limit")];

fn parse_positive_u64(raw: &str) -> Result<u64, McpError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(McpError::InvalidArguments);
    }
    let parsed = raw.parse::<u64>().map_err(|_| McpError::InvalidArguments)?;
    if parsed == 0 {
        return Err(McpError::InvalidArguments);
    }
    Ok(parsed)
}

fn parse_optional_positive_u64(raw: &str) -> Result<Option<u64>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        parse_positive_u64(raw).map(Some)
    }
}

fn parse_i64(raw: &str) -> Result<i64, McpError> {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(McpError::InvalidArguments);
    }
    raw.parse::<i64>().map_err(|_| McpError::InvalidArguments)
}

fn ensure_store(snapshot: &CouponSnapshot) -> Result<u64, McpError> {
    if snapshot.store == 0 {
        return Err(McpError::InvalidArguments);
    }
    Ok(snapshot.store)
}

fn check_expected_revision(
    store: u64,
    target_id: u64,
    expected_revision: Option<u64>,
    existing: Option<(u64, u64, u64)>,
) -> Result<(), McpError> {
    match (expected_revision, existing) {
        (None, None) => Ok(()),
        (Some(expected), Some((row_store, row_id, row_rev)))
            if row_store == store && row_id == target_id && row_rev == expected =>
        {
            Ok(())
        }
        _ => Err(McpError::InvalidArguments),
    }
}

fn prepare_lookup(snapshot: &CouponSnapshot, args: &Arguments) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let code = normalize_code(args.text("code")?).map_err(|_| McpError::InvalidArguments)?;
    let coupon_id = match &snapshot.rule {
        Some(existing) if existing.store == store && existing.code == code => {
            Some(existing.rule.id)
        }
        Some(_) => return Err(McpError::InvalidArguments),
        None => None,
    };
    Ok(CouponCommand {
        store,
        action: CouponAction::Lookup { code, coupon_id },
    })
}

fn is_loosened_opt<T: Ord>(previous: Option<T>, next: Option<T>) -> bool {
    match (previous, next) {
        (Some(_), None) => true,
        (Some(old), Some(new)) => new > old,
        _ => false,
    }
}

fn is_high_impact_rule_edit(
    existing: Option<&StoredRule>,
    next: &Rule<[u8; 3]>,
    active: bool,
) -> bool {
    if matches!(next.benefit, Benefit::Percent(10_000)) {
        return true;
    }
    let Some(prev) = existing else {
        return false;
    };
    if prev.active && !active {
        return true;
    }
    is_loosened_opt(prev.rule.usage_limit, next.usage_limit)
        || is_loosened_opt(prev.rule.per_customer_limit, next.per_customer_limit)
        || is_loosened_opt(prev.rule.expires_at, next.expires_at)
}

fn prepare_upsert_rule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let code = normalize_code(args.text("code")?).map_err(|_| McpError::InvalidArguments)?;
    let rule = decode_rule_json(args.text("rule_json")?).map_err(|_| McpError::InvalidArguments)?;
    let active = args.flag("active")?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        rule.id,
        expected_revision,
        snapshot
            .rule
            .as_ref()
            .map(|r| (r.store, r.rule.id, r.revision)),
    )?;
    if is_high_impact_rule_edit(snapshot.rule.as_ref(), &rule, active) {
        return Err(McpError::InvalidArguments);
    }
    Ok(CouponCommand {
        store,
        action: CouponAction::UpsertRule {
            code,
            rule: Box::new(rule),
            active,
            expected_revision,
        },
    })
}

fn prepare_deactivate_rule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let coupon_id = args.positive("coupon_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        coupon_id,
        Some(expected_revision),
        snapshot
            .rule
            .as_ref()
            .map(|r| (r.store, r.rule.id, r.revision)),
    )?;
    Ok(CouponCommand {
        store,
        action: CouponAction::DeactivateRule {
            coupon_id,
            expected_revision,
        },
    })
}

fn prepare_upsert_tier_schedule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let schedule = decode_tier_schedule_json(args.text("schedule_json")?)
        .map_err(|_| McpError::InvalidArguments)?;
    let active = args.flag("active")?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        schedule.id,
        expected_revision,
        snapshot
            .tier_schedule
            .as_ref()
            .map(|s| (s.store, s.schedule.id, s.revision)),
    )?;
    if snapshot.tier_schedule.as_ref().is_some_and(|s| s.active) && !active {
        return Err(McpError::InvalidArguments);
    }
    Ok(CouponCommand {
        store,
        action: CouponAction::UpsertTierSchedule {
            schedule,
            active,
            expected_revision,
        },
    })
}

fn prepare_cleanup(snapshot: &CouponSnapshot, args: &Arguments) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let now_sec = parse_i64(args.text("now_sec")?)?;
    let limit = i64::try_from(args.positive("limit")?).map_err(|_| McpError::InvalidArguments)?;
    Ok(CouponCommand {
        store,
        action: CouponAction::CleanupExpired { now_sec, limit },
    })
}

/// Build the closed set of coupon MCP tools.
///
/// `coupons.upsert_rule` rejects deactivating active rules (use
/// `coupons.deactivate_rule` with `Confirm`) and rejects high-impact edits
/// (`Percent(10_000)`, removing or raising usage/per-customer limits, or
/// removing/extending expiry). `coupons.upsert_tier_schedule` likewise rejects
/// deactivating an active schedule under `Routine`.
pub fn tools() -> Vec<Tool<CouponCommand, CouponSnapshot>> {
    vec![
        Tool {
            name: "coupons.lookup",
            description: "Look up a coupon rule by normalized code in the authorized store.",
            permission: CouponPermission::Lookup,
            inputs: LOOKUP_INPUTS,
            prepare: prepare_lookup,
        },
        Tool {
            name: "coupons.upsert_rule",
            description: "Insert or update a coupon rule with optimistic revision checking. Pass empty expected_revision for a new rule.",
            permission: CouponPermission::UpsertRule,
            inputs: UPSERT_RULE_INPUTS,
            prepare: prepare_upsert_rule,
        },
        Tool {
            name: "coupons.deactivate_rule",
            description: "Request confirmation to deactivate a coupon rule at its expected revision.",
            permission: CouponPermission::DeactivateRule,
            inputs: DEACTIVATE_RULE_INPUTS,
            prepare: prepare_deactivate_rule,
        },
        Tool {
            name: "coupons.upsert_tier_schedule",
            description: "Insert or update a company tier discount schedule with optimistic revision checking.",
            permission: CouponPermission::UpsertTierSchedule,
            inputs: UPSERT_TIER_INPUTS,
            prepare: prepare_upsert_tier_schedule,
        },
        Tool {
            name: "coupons.cleanup_expired",
            description: "Request confirmation to delete unreferenced expired single-use coupon rules.",
            permission: CouponPermission::CleanupExpired,
            inputs: CLEANUP_INPUTS,
            prepare: prepare_cleanup,
        },
    ]
}
