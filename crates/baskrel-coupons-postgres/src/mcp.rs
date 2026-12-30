use crate::cleanup::CleanupCandidate;
use crate::rules::{StoredRule, decode_rule_json, normalize_code, validate_page};
use crate::tier_store::{StoredTierSchedule, decode_tier_schedule_json};
use baskrel_access::{Actor, Operation, Permission, Protection};
use baskrel_coupons::tier::TierDiscountRule;
use baskrel_coupons::{Benefit, Rule};
use baskrel_mcp::{Arguments, Error as McpError, Input, Tool};
use std::collections::BTreeSet;

/// Permissions for coupon MCP tools.
///
/// `UpsertRule` and `UpsertTierSchedule` stay `Routine` only for low-impact
/// creates and updates. `prepare` rejects high-impact mutations on those tools
/// (`Percent` above `9_000` bps, unguarded `FixedCart` or `FixedProduct` rules,
/// `StoreCredit` rules, `maximum <= 0` on an active rule, missing/non-positive
/// `server_now_sec` or past/current `expires_at` on an active rule with
/// `expires_at`, contradictory inclusion/exclusion eligibility on an active rule,
/// tier schedules with any tier above `9_000` bps or all-zero active tier schedules,
/// activating or deactivating an existing rule or schedule, changing
/// `usage_limit` on an active rule to `<= active_usage_count` (or creating an
/// active rule with `usage_limit <= active_usage_count`), loosening
/// usage/per-customer limits or expiry, and reassigning an active tier schedule
/// to another company), directing callers to the corresponding `Confirm` tools
/// (`ConfirmUpsertRule`, `DeactivateRule`, and `ConfirmUpsertTierSchedule`).
/// Routine `UpsertRule` callers must execute the SQL write through
/// `rules::upsert_rule_unexhausted` so the `baskrel_coupons.rules` row is
/// locked `FOR UPDATE` and live `reserved`/`committed` usage is checked
/// atomically even if `CouponSnapshot.active_usage_count` is stale.
/// `ConfirmUpsertRule` (on updates) and `DeactivateRule` bind confirmation to the
/// locked row's `instance_id`, which callers must enforce with
/// `upsert_rule_checked` / `deactivate_rule_checked`.
/// For `coupons.list`, populate only [`CouponSnapshot::store`] from the
/// authenticated session. Dispatch the authorized action to [`crate::list_rules`].
/// For existing rules, populate [`CouponSnapshot`] from the locked row, including
/// `active_usage_count` from [`crate::count_active_usage`]. For routine rule writes
/// supply `server_now_sec` from the database clock.
/// For cleanup, supply the server cutoff and bounded expired unreferenced
/// candidates from [`crate::load_expired_cleanup_snapshot`]. Prepare the snapshot
/// inside the transaction before invoking `complete` or `complete_async`.
/// For reviewed cleanup confirmation, durable DB-backed hosts must consume
/// approval via `baskrel-access-postgres` alongside
/// `lock_and_verify_cleanup_candidates` and `cleanup_expired_candidates`
/// (reconstructing the exact command from the locked verified set and preserved
/// `cutoff_sec`) inside one single `READ COMMITTED` transaction so approval
/// consumption, successful execution evidence, and candidate deletion commit
/// atomically, while denial and rollback audit evidence survives failed
/// execution. In-memory `Access` is test-only and does not roll back on SQL
/// rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CouponPermission {
    Lookup,
    UpsertRule,
    ConfirmUpsertRule,
    DeactivateRule,
    UpsertTierSchedule,
    ConfirmUpsertTierSchedule,
    CleanupExpired,
    List,
}

impl Permission for CouponPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Lookup | Self::List | Self::UpsertRule | Self::UpsertTierSchedule => {
                Protection::Routine
            }
            Self::ConfirmUpsertRule
            | Self::DeactivateRule
            | Self::ConfirmUpsertTierSchedule
            | Self::CleanupExpired => Protection::Confirm,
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
    List {
        after_coupon_id: Option<u64>,
        limit: u32,
    },
    UpsertRule {
        code: String,
        rule: Box<Rule<[u8; 3]>>,
        active: bool,
        expected_revision: Option<u64>,
    },
    ConfirmUpsertRule {
        code: String,
        rule: Box<Rule<[u8; 3]>>,
        active: bool,
        expected_revision: Option<u64>,
        expected_instance_id: Option<i64>,
    },
    DeactivateRule {
        coupon_id: u64,
        expected_revision: u64,
        expected_instance_id: i64,
    },
    UpsertTierSchedule {
        schedule: TierDiscountRule<[u8; 3]>,
        active: bool,
        expected_revision: Option<u64>,
    },
    ConfirmUpsertTierSchedule {
        schedule: TierDiscountRule<[u8; 3]>,
        active: bool,
        expected_revision: Option<u64>,
    },
    CleanupExpired {
        cutoff_sec: i64,
        candidates: Vec<CleanupCandidate>,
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
            CouponAction::List { .. } => CouponPermission::List,
            CouponAction::UpsertRule { .. } => CouponPermission::UpsertRule,
            CouponAction::ConfirmUpsertRule { .. } => CouponPermission::ConfirmUpsertRule,
            CouponAction::DeactivateRule { .. } => CouponPermission::DeactivateRule,
            CouponAction::UpsertTierSchedule { .. } => CouponPermission::UpsertTierSchedule,
            CouponAction::ConfirmUpsertTierSchedule { .. } => {
                CouponPermission::ConfirmUpsertTierSchedule
            }
            CouponAction::CleanupExpired { .. } => CouponPermission::CleanupExpired,
        }
    }

    fn target(&self) -> u64 {
        match &self.action {
            CouponAction::Lookup { coupon_id, .. } => coupon_id.unwrap_or(0),
            CouponAction::UpsertRule { rule, .. }
            | CouponAction::ConfirmUpsertRule { rule, .. } => rule.id,
            CouponAction::DeactivateRule { coupon_id, .. } => *coupon_id,
            CouponAction::UpsertTierSchedule { schedule, .. }
            | CouponAction::ConfirmUpsertTierSchedule { schedule, .. } => schedule.id,
            CouponAction::List { .. } | CouponAction::CleanupExpired { .. } => self.store,
        }
    }

    fn in_scope(&self, actor: Actor, _grants: &BTreeSet<Self::Permission>) -> bool {
        actor.store == self.store
    }
}

/// Snapshot of locked database state passed to coupon MCP tool preparation.
///
/// Listing needs only the authenticated store. [`crate::list_rules`] reads each count.
/// For an existing rule, populate `active_usage_count` from [`crate::count_active_usage`]
/// on the locked rule row inside the enclosing transaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CouponSnapshot {
    pub store: u64,
    pub rule: Option<StoredRule>,
    pub active_usage_count: u64,
    pub tier_schedule: Option<StoredTierSchedule>,
    pub server_now_sec: i64,
    pub expired_unreferenced: Vec<CleanupCandidate>,
}

const LOOKUP_INPUTS: &[Input] = &[Input::Text("code", 64)];
const LIST_INPUTS: &[Input] = &[Input::Text("after_coupon_id", 19), Input::Positive("limit")];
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
const CLEANUP_INPUTS: &[Input] = &[Input::Positive("limit")];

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

fn prepare_list(snapshot: &CouponSnapshot, args: &Arguments) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let after_coupon_id = parse_optional_positive_u64(args.text("after_coupon_id")?)?;
    let limit = u32::try_from(args.positive("limit")?).map_err(|_| McpError::InvalidArguments)?;
    validate_page(after_coupon_id, limit).map_err(|_| McpError::InvalidArguments)?;
    Ok(CouponCommand {
        store,
        action: CouponAction::List {
            after_coupon_id,
            limit,
        },
    })
}

fn is_loosened_opt<T: Ord>(previous: Option<T>, next: Option<T>) -> bool {
    match (previous, next) {
        (Some(_), None) => true,
        (Some(old), Some(new)) => new > old,
        _ => false,
    }
}

fn has_contradictory_eligibility(rule: &Rule<[u8; 3]>) -> bool {
    (!rule.products.is_empty()
        && rule
            .products
            .iter()
            .all(|id| rule.excluded_products.contains(id)))
        || (!rule.categories.is_empty()
            && rule
                .categories
                .iter()
                .all(|id| rule.excluded_categories.contains(id)))
        || (!rule.allowed_roles.is_empty()
            && rule
                .allowed_roles
                .iter()
                .all(|r| rule.excluded_roles.contains(r)))
}

fn is_high_impact_rule_edit(
    existing: Option<&StoredRule>,
    active_usage_count: u64,
    next: &Rule<[u8; 3]>,
    active: bool,
    server_now_sec: i64,
) -> bool {
    match next.benefit {
        Benefit::Percent(bps) if bps > 9_000 => return true,
        Benefit::StoreCredit => return true,
        Benefit::FixedCart(amount)
            if next
                .minimum
                .is_none_or(|min| min.minor <= 0 || min.minor <= amount.minor) =>
        {
            return true;
        }
        Benefit::FixedProduct(_)
            if next.minimum.is_none_or(|min| {
                next.cap
                    .is_none_or(|cap| min.minor <= 0 || cap.minor >= min.minor)
            }) =>
        {
            return true;
        }
        _ => {}
    }
    if active && next.maximum.is_some_and(|max| max.minor <= 0) {
        return true;
    }
    if active
        && next
            .expires_at
            .is_some_and(|exp| server_now_sec <= 0 || exp <= server_now_sec)
    {
        return true;
    }
    if active && has_contradictory_eligibility(next) {
        return true;
    }
    let Some(prev) = existing else {
        return active
            && next
                .usage_limit
                .is_some_and(|lim| active_usage_count >= lim);
    };
    if prev.active != active {
        return true;
    }
    if active
        && prev.rule.usage_limit != next.usage_limit
        && next
            .usage_limit
            .is_some_and(|lim| active_usage_count >= lim)
    {
        return true;
    }
    is_loosened_opt(prev.rule.usage_limit, next.usage_limit)
        || is_loosened_opt(prev.rule.per_customer_limit, next.per_customer_limit)
        || is_loosened_opt(prev.rule.expires_at, next.expires_at)
}

fn is_high_impact_tier_edit(
    existing: Option<&StoredTierSchedule>,
    next: &TierDiscountRule<[u8; 3]>,
    active: bool,
) -> bool {
    if next.tiers.iter().any(|t| t.basis_points > 9_000) {
        return true;
    }
    if active && next.tiers.iter().all(|t| t.basis_points == 0) {
        return true;
    }
    let Some(prev) = existing else {
        return false;
    };
    if prev.active != active {
        return true;
    }
    prev.active && prev.schedule.company_id != next.company_id
}

struct ParsedRuleUpsert {
    store: u64,
    code: String,
    rule: Rule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
}

struct ParsedTierUpsert {
    store: u64,
    schedule: TierDiscountRule<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
}

fn parse_upsert_rule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<ParsedRuleUpsert, McpError> {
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
    Ok(ParsedRuleUpsert {
        store,
        code,
        rule,
        active,
        expected_revision,
    })
}

fn prepare_upsert_rule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let parsed = parse_upsert_rule(snapshot, args)?;
    if is_high_impact_rule_edit(
        snapshot.rule.as_ref(),
        snapshot.active_usage_count,
        &parsed.rule,
        parsed.active,
        snapshot.server_now_sec,
    ) {
        return Err(McpError::InvalidArguments);
    }
    Ok(CouponCommand {
        store: parsed.store,
        action: CouponAction::UpsertRule {
            code: parsed.code,
            rule: Box::new(parsed.rule),
            active: parsed.active,
            expected_revision: parsed.expected_revision,
        },
    })
}

fn prepare_confirm_upsert_rule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let parsed = parse_upsert_rule(snapshot, args)?;
    let expected_instance_id = match (parsed.expected_revision, &snapshot.rule) {
        (None, None) => None,
        (Some(_), Some(existing)) if existing.instance_id > 0 => Some(existing.instance_id),
        _ => return Err(McpError::InvalidArguments),
    };
    Ok(CouponCommand {
        store: parsed.store,
        action: CouponAction::ConfirmUpsertRule {
            code: parsed.code,
            rule: Box::new(parsed.rule),
            active: parsed.active,
            expected_revision: parsed.expected_revision,
            expected_instance_id,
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
    let expected_instance_id = snapshot
        .rule
        .as_ref()
        .map(|r| r.instance_id)
        .filter(|&inst| inst > 0)
        .ok_or(McpError::InvalidArguments)?;
    Ok(CouponCommand {
        store,
        action: CouponAction::DeactivateRule {
            coupon_id,
            expected_revision,
            expected_instance_id,
        },
    })
}

fn parse_upsert_tier_schedule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<ParsedTierUpsert, McpError> {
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
    Ok(ParsedTierUpsert {
        store,
        schedule,
        active,
        expected_revision,
    })
}

fn prepare_upsert_tier_schedule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let parsed = parse_upsert_tier_schedule(snapshot, args)?;
    if is_high_impact_tier_edit(
        snapshot.tier_schedule.as_ref(),
        &parsed.schedule,
        parsed.active,
    ) {
        return Err(McpError::InvalidArguments);
    }
    Ok(CouponCommand {
        store: parsed.store,
        action: CouponAction::UpsertTierSchedule {
            schedule: parsed.schedule,
            active: parsed.active,
            expected_revision: parsed.expected_revision,
        },
    })
}

fn prepare_confirm_upsert_tier_schedule(
    snapshot: &CouponSnapshot,
    args: &Arguments,
) -> Result<CouponCommand, McpError> {
    let parsed = parse_upsert_tier_schedule(snapshot, args)?;
    Ok(CouponCommand {
        store: parsed.store,
        action: CouponAction::ConfirmUpsertTierSchedule {
            schedule: parsed.schedule,
            active: parsed.active,
            expected_revision: parsed.expected_revision,
        },
    })
}

fn prepare_cleanup(snapshot: &CouponSnapshot, args: &Arguments) -> Result<CouponCommand, McpError> {
    let store = ensure_store(snapshot)?;
    if snapshot.server_now_sec <= 0 {
        return Err(McpError::InvalidArguments);
    }
    let limit = i64::try_from(args.positive("limit")?).map_err(|_| McpError::InvalidArguments)?;
    let limit_usize = usize::try_from(limit).map_err(|_| McpError::InvalidArguments)?;
    let mut seen = BTreeSet::new();
    for candidate in &snapshot.expired_unreferenced {
        if candidate.coupon_id == 0
            || candidate.instance_id <= 0
            || candidate.revision == 0
            || !seen.insert(candidate.coupon_id)
        {
            return Err(McpError::InvalidArguments);
        }
    }
    let mut candidates: Vec<CleanupCandidate> = snapshot
        .expired_unreferenced
        .iter()
        .take(limit_usize)
        .copied()
        .collect();
    candidates.sort_unstable();
    Ok(CouponCommand {
        store,
        action: CouponAction::CleanupExpired {
            cutoff_sec: snapshot.server_now_sec,
            candidates,
        },
    })
}

/// Build the closed set of coupon MCP tools.
///
/// `coupons.upsert_rule` and `coupons.upsert_tier_schedule` stay `Routine` only
/// for low-impact edits. High-impact rule edits (`Percent` above `9_000` bps,
/// unguarded `FixedCart` or `FixedProduct`, `StoreCredit`, `maximum <= 0` on
/// an active rule, missing/non-positive `server_now_sec` or past/current
/// `expires_at` on an active rule with `expires_at`, contradictory
/// inclusion/exclusion eligibility on an active rule, changing `usage_limit`
/// on an active rule to `<= active_usage_count` (or creating an active rule
/// with `usage_limit <= active_usage_count`), deactivation, reactivation,
/// limit loosening, or expiry extension) and high-impact tier edits (any tier
/// above `9_000` bps, all-zero active schedule, deactivation, reactivation, or
/// reassigning an active schedule's company) require
/// `coupons.upsert_rule_confirmed`, `coupons.deactivate_rule`, or
/// `coupons.upsert_tier_schedule_confirmed` under `Protection::Confirm`.
/// Callers executing `coupons.upsert_rule` must persist via
/// `rules::upsert_rule_unexhausted` so exhaustion is re-checked under
/// `baskrel_coupons.rules FOR UPDATE`.
/// `coupons.cleanup_expired` binds confirmation to server time and the bounded
/// sorted candidate `(coupon_id, instance_id, revision)` list from
/// [`CouponSnapshot`]; durable DB-backed hosts must consume approval via
/// `baskrel-access-postgres` alongside `lock_and_verify_cleanup_candidates`
/// and `cleanup_expired_candidates` in one single `READ COMMITTED` transaction
/// so approval consumption, successful execution evidence, and deletion commit
/// atomically, while denial and rollback audit evidence survives failed
/// execution (in-memory `Access` is test-only and does not roll back on SQL
/// rollback).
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
            name: "coupons.list",
            description: "List 1 to 500 coupons in the authorized store by ascending ID, including inactive and expired codes, benefits, usage and expiry. Pass empty after_coupon_id for the first page or the last ID as text.",
            permission: CouponPermission::List,
            inputs: LIST_INPUTS,
            prepare: prepare_list,
        },
        Tool {
            name: "coupons.upsert_rule",
            description: "Insert or update a low-impact coupon rule with optimistic revision checking. Pass empty expected_revision for a new rule.",
            permission: CouponPermission::UpsertRule,
            inputs: UPSERT_RULE_INPUTS,
            prepare: prepare_upsert_rule,
        },
        Tool {
            name: "coupons.upsert_rule_confirmed",
            description: "Request confirmation to insert or update a high-impact coupon rule with optimistic revision checking.",
            permission: CouponPermission::ConfirmUpsertRule,
            inputs: UPSERT_RULE_INPUTS,
            prepare: prepare_confirm_upsert_rule,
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
            description: "Insert or update a low-impact company tier discount schedule with optimistic revision checking.",
            permission: CouponPermission::UpsertTierSchedule,
            inputs: UPSERT_TIER_INPUTS,
            prepare: prepare_upsert_tier_schedule,
        },
        Tool {
            name: "coupons.upsert_tier_schedule_confirmed",
            description: "Request confirmation to insert or update a high-impact company tier discount schedule with optimistic revision checking.",
            permission: CouponPermission::ConfirmUpsertTierSchedule,
            inputs: UPSERT_TIER_INPUTS,
            prepare: prepare_confirm_upsert_tier_schedule,
        },
        Tool {
            name: "coupons.cleanup_expired",
            description: "Request confirmation to delete unreferenced expired single-use coupon rules selected at trusted server time.",
            permission: CouponPermission::CleanupExpired,
            inputs: CLEANUP_INPUTS,
            prepare: prepare_cleanup,
        },
    ]
}
