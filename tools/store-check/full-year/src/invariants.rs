//! Cross-cutting financial, inventory, privacy, sequence, evidence, and replay invariants.
use std::collections::{BTreeMap, BTreeSet};

use baskrel_gift_cards_postgres::{Card as GiftCard, balance as gift_card_balance};
use baskrel_orders::{Action as OrderAction, Balance as OrderBalance, payments};
use baskrel_orders_postgres::load as load_order;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Connection, FromRow, PgConnection};

use crate::backoffice::BackOfficeState;
use crate::effects::{Effects, MailSnapshot, MonerisSnapshot};
use crate::pos::PosState;
use crate::web::WebState;
use crate::{Cad, Outcome, text};

/// Snapshot of external effect ledgers used to assert zero duplicate side effects on replay.
/// Excludes the test-side `recorded_secret_substrings` audit registry so equality matches
/// `diff_json()` and external-effect semantics exactly.
#[derive(Debug, Clone, Default)]
pub struct EffectsCheckpoint {
    pub moneris: MonerisSnapshot,
    pub mail: MailSnapshot,
    pub analytics: Vec<String>,
}

impl PartialEq for EffectsCheckpoint {
    fn eq(&self, other: &Self) -> bool {
        verify_effects_unchanged(self, other).is_ok()
    }
}

impl Eq for EffectsCheckpoint {}

fn strings_sha256(items: &[String]) -> String {
    let mut hasher = Sha256::new();
    for item in items {
        hasher.update((item.len() as u64).to_be_bytes());
        hasher.update(item.as_bytes());
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest.as_slice() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn map_entry_count(map: &BTreeMap<String, Vec<String>>) -> usize {
    map.values().map(Vec::len).sum()
}

fn map_sha256(map: &BTreeMap<String, Vec<String>>) -> String {
    let mut hasher = Sha256::new();
    for (key, vals) in map {
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key.as_bytes());
        hasher.update((vals.len() as u64).to_be_bytes());
        for val in vals {
            hasher.update((val.len() as u64).to_be_bytes());
            hasher.update(val.as_bytes());
        }
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest.as_slice() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

impl EffectsCheckpoint {
    pub fn capture(effects: &Effects) -> Self {
        Self {
            moneris: effects.moneris.snapshot(),
            mail: effects.mail.snapshot(),
            analytics: effects.analytics.snapshot(),
        }
    }

    pub fn diff_json(&self) -> Value {
        let delivered_keys = self.mail.delivered_idempotency_keys.as_slice();
        json!({
            "moneris_http_calls": self.moneris.http_calls,
            "moneris_unique_charges": self.moneris.unique_charges,
            "moneris_inquiries": self.moneris.inquiries,
            "moneris_capture_count": map_entry_count(&self.moneris.captures_by_order),
            "moneris_captures_sha256": map_sha256(&self.moneris.captures_by_order),
            "moneris_void_count": map_entry_count(&self.moneris.voids_by_order),
            "moneris_voids_sha256": map_sha256(&self.moneris.voids_by_order),
            "moneris_refund_count": map_entry_count(&self.moneris.refunds_by_order),
            "moneris_refunds_sha256": map_sha256(&self.moneris.refunds_by_order),
            "mail_transport_attempts": self.mail.transport_attempts,
            "mail_unique_deliveries": self.mail.unique_deliveries,
            "mail_delivered_key_count": delivered_keys.len(),
            "mail_delivered_keys_sha256": strings_sha256(delivered_keys),
            "analytics_event_count": self.analytics.len(),
            "analytics_events_sha256": strings_sha256(&self.analytics),
        })
    }
}

/// Counts of rows and artifacts checked across all invariants.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InvariantSummary {
    pub balances_checked: usize,
    pub obligations_checked: usize,
    pub quotes_checked: usize,
    pub quote_lines_checked: usize,
    pub revisions_checked: usize,
    pub orders_checked: usize,
    pub secrets_checked: usize,
    pub mail_audit_rows_checked: usize,
    pub mail_outbox_rows_checked: usize,
    pub mail_attachments_checked: usize,
    pub sequence_counters_checked: usize,
    pub sequence_allocations_checked: i64,
    pub evidence_rows_checked: i64,
    pub z_close_rows_checked: i64,
    pub gift_cards_checked: usize,
    pub coupon_rules_checked: usize,
    pub effects_moneris_charges: u64,
    pub effects_mail_deliveries: u64,
    pub effects_analytics_events: usize,
}

/// Result of evaluating every invariant without aborting on the first violation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantReport {
    pub summary: InvariantSummary,
    pub violations: Vec<String>,
}

impl InvariantReport {
    pub fn all_passed(&self) -> bool {
        self.violations.is_empty()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "all_passed": self.all_passed(),
            "violations": self.violations,
            "summary": self.summary,
        })
    }
}

/// Assert exact equality across every Moneris, mail, and analytics ledger field
/// (including `http_calls`, `inquiries`, and `transport_attempts`).
pub fn verify_effects_unchanged(
    before: &EffectsCheckpoint,
    after: &EffectsCheckpoint,
) -> Outcome<()> {
    let mut violations = Vec::new();
    if after.moneris.http_calls != before.moneris.http_calls {
        violations.push(format!(
            "moneris http_calls changed across replay: {} -> {}",
            before.moneris.http_calls, after.moneris.http_calls
        ));
    }
    if after.moneris.unique_charges != before.moneris.unique_charges {
        violations.push(format!(
            "moneris unique_charges changed across replay: {} -> {}",
            before.moneris.unique_charges, after.moneris.unique_charges
        ));
    }
    if after.moneris.inquiries != before.moneris.inquiries {
        violations.push(format!(
            "moneris inquiries changed across replay: {} -> {}",
            before.moneris.inquiries, after.moneris.inquiries
        ));
    }
    if after.moneris.captures_by_order != before.moneris.captures_by_order {
        violations.push("moneris captures_by_order changed across replay".to_owned());
    }
    if after.moneris.voids_by_order != before.moneris.voids_by_order {
        violations.push("moneris voids_by_order changed across replay".to_owned());
    }
    if after.moneris.refunds_by_order != before.moneris.refunds_by_order {
        violations.push("moneris refunds_by_order changed across replay".to_owned());
    }
    if after.mail.transport_attempts != before.mail.transport_attempts {
        violations.push(format!(
            "mail transport_attempts changed across replay: {} -> {}",
            before.mail.transport_attempts, after.mail.transport_attempts
        ));
    }
    if after.mail.unique_deliveries != before.mail.unique_deliveries {
        violations.push(format!(
            "mail unique_deliveries changed across replay: {} -> {}",
            before.mail.unique_deliveries, after.mail.unique_deliveries
        ));
    }
    if after.mail.delivered_idempotency_keys != before.mail.delivered_idempotency_keys {
        violations.push("mail delivered_idempotency_keys changed across replay".to_owned());
    }
    if after.analytics != before.analytics {
        violations.push(format!(
            "analytics events changed across replay: {} -> {}",
            before.analytics.len(),
            after.analytics.len()
        ));
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations.join("; "))
    }
}

/// Evaluate all 7 cross-cutting invariants and collect every violation without leaking secrets.
pub async fn evaluate_all(
    db: &mut PgConnection,
    effects: &Effects,
    web: &WebState,
    backoffice: &BackOfficeState,
    pos: &PosState,
) -> Outcome<InvariantReport> {
    let mut summary = InvariantSummary::default();
    let mut violations = Vec::new();

    check_inventory(&mut *db, &mut summary, &mut violations).await?;
    check_orders(&mut *db, &mut summary, &mut violations).await?;
    check_mail_secrets(&mut *db, effects, web, &mut summary, &mut violations).await?;
    check_sequences(&mut *db, backoffice, &mut summary, &mut violations).await?;
    check_evidence_z_close(&mut *db, pos, &mut summary, &mut violations).await?;
    check_gift_cards_and_coupons(&mut *db, &mut summary, &mut violations).await?;

    let checkpoint = EffectsCheckpoint::capture(effects);
    summary.effects_moneris_charges = checkpoint.moneris.unique_charges;
    summary.effects_mail_deliveries = checkpoint.mail.unique_deliveries;
    summary.effects_analytics_events = checkpoint.analytics.len();

    Ok(InvariantReport {
        summary,
        violations,
    })
}

/// Verify all invariants and fail with an error listing every violation if any fails.
pub async fn verify_all(
    db: &mut PgConnection,
    effects: &Effects,
    web: &WebState,
    backoffice: &BackOfficeState,
    pos: &PosState,
) -> Outcome<InvariantSummary> {
    let report = evaluate_all(db, effects, web, backoffice, pos).await?;
    if report.violations.is_empty() {
        Ok(report.summary)
    } else {
        Err(format!(
            "invariant violations: {}",
            report.violations.join("; ")
        ))
    }
}

async fn check_inventory(
    db: &mut PgConnection,
    summary: &mut InvariantSummary,
    violations: &mut Vec<String>,
) -> Outcome<()> {
    let balances: Vec<(i64, i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT
             b.location_id,
             b.variant_id,
             b.on_hand,
             COALESCE((
                 SELECT sum(l.remaining)::bigint
                 FROM baskrel_inventory.claim_lines l
                 JOIN baskrel_inventory.reservations r USING (request_key)
                 WHERE l.location_id = b.location_id
                   AND l.variant_id = b.variant_id
                   AND r.state = 'held'
             ), 0)::bigint AS held_remaining,
             COALESCE((
                 SELECT sum(a.quarantined)::bigint
                 FROM baskrel_inventory.adjustments a
                 WHERE a.location_id = b.location_id
                   AND a.variant_id = b.variant_id
                   AND a.quarantined > 0
             ), 0)::bigint AS quarantined,
             COALESCE((
                 SELECT sum(o.fulfilled - o.captured)::bigint
                 FROM baskrel_inventory.obligations o
                 WHERE o.location_id = b.location_id
                   AND o.variant_id = b.variant_id
                   AND o.fulfilled > o.captured
             ), 0)::bigint AS uncaptured_obligations
         FROM baskrel_inventory.balances b
         ORDER BY b.location_id, b.variant_id",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;

    summary.balances_checked = balances.len();
    for (loc, variant, on_hand, held, quarantined, uncaptured) in balances {
        if on_hand < 0 {
            violations.push(format!(
                "inventory balance ({loc}, {variant}): negative on_hand {on_hand}"
            ));
        }
        let reserved = held.saturating_add(quarantined).saturating_add(uncaptured);
        if on_hand < reserved {
            violations.push(format!(
                "inventory balance ({loc}, {variant}): on_hand {on_hand} < reserved {reserved} (held={held}, quarantined={quarantined}, uncaptured={uncaptured})"
            ));
        }
    }

    let obligations: Vec<(String, i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT request_key, location_id, variant_id, requested, fulfilled, captured + cancelled
         FROM baskrel_inventory.obligations
         ORDER BY seq",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.obligations_checked = obligations.len();
    for (key, loc, variant, requested, fulfilled, settled_or_cancelled) in obligations {
        if requested <= 0
            || fulfilled < 0
            || settled_or_cancelled < 0
            || settled_or_cancelled > requested
        {
            violations.push(format!(
                "inventory obligation {key} ({loc}, {variant}): invalid totals requested={requested}, fulfilled={fulfilled}"
            ));
        }
    }
    Ok(())
}

#[derive(FromRow)]
struct QuoteRow {
    order_id: i64,
    revision: i64,
    merchandise: i64,
    discount: i64,
    shipping: i64,
    fees: i64,
    net: i64,
    tax: i64,
    gross: i64,
}

#[derive(FromRow)]
struct AuditRow {
    id: i64,
    sensitivity: String,
    event_key: String,
    recipient: String,
    subject_preview: String,
    error_code: String,
    provider_message_id: String,
}

#[derive(FromRow)]
struct OutboxRow {
    id: i64,
    idempotency_key: String,
    event_key: String,
    from_email: String,
    to_email: String,
    reply_to: String,
    consent_subject: String,
    status: String,
    sensitivity: String,
    subject: String,
    text_body: String,
    html_body: String,
    unsubscribe_url: String,
    last_error_code: String,
    provider_message_id: String,
    provider_accepted_at_ms: Option<i64>,
    created_at_ms: i64,
    scrubbed_at_ms: Option<i64>,
}

#[derive(FromRow)]
struct SequenceCounterRow {
    store_id: i64,
    sequence_name: String,
    start_at: i64,
    next_value: i64,
    alloc_count: i64,
    distinct_values: i64,
    distinct_formatted: i64,
    min_val: Option<i64>,
    max_val: Option<i64>,
}

#[derive(FromRow)]
struct GiftCardRow {
    store: i64,
    currency: Vec<u8>,
    digest: Vec<u8>,
    issued: i64,
    tax_exempt: bool,
    post_tax_tender: bool,
}

#[derive(FromRow)]
struct CouponUsageRow {
    store: i64,
    coupon_id: i64,
    usage_limit: Option<i64>,
    per_customer_limit: Option<i64>,
    active_uses: i64,
    max_per_customer: i64,
}

async fn check_orders(
    db: &mut PgConnection,
    summary: &mut InvariantSummary,
    violations: &mut Vec<String>,
) -> Outcome<()> {
    let quotes: Vec<QuoteRow> = sqlx::query_as(
        "SELECT order_id, revision, merchandise, discount, shipping, fees, net, tax, gross
         FROM baskrel_orders.quotes
         ORDER BY order_id, revision",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.quotes_checked = quotes.len();
    for row in quotes {
        let expected_net = i128::from(row.merchandise) - i128::from(row.discount)
            + i128::from(row.shipping)
            + i128::from(row.fees);
        let expected_gross = i128::from(row.net) + i128::from(row.tax);
        if i128::from(row.net) != expected_net || i128::from(row.gross) != expected_gross {
            violations.push(format!(
                "order {} quote rev {}: conservation mismatch",
                row.order_id, row.revision
            ));
        }
    }

    let lines: Vec<(i64, i64, i32, i64, i64, i64)> = sqlx::query_as(
        "SELECT order_id, revision, line_index, net, tax, gross
         FROM baskrel_orders.quote_lines
         ORDER BY order_id, revision, line_index",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.quote_lines_checked = lines.len();
    for (order_id, rev, idx, net, tax, gross) in lines {
        if i128::from(gross) != i128::from(net) + i128::from(tax) {
            violations.push(format!(
                "order {order_id} quote_line rev {rev} idx {idx}: gross != net + tax"
            ));
        }
    }

    let revisions: Vec<(i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT order_id, revision, net, tax, gross
         FROM baskrel_orders.revisions
         ORDER BY order_id, revision",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.revisions_checked = revisions.len();
    for (order_id, rev, net, tax, gross) in revisions {
        if net < 0 || tax < 0 || i128::from(gross) != i128::from(net) + i128::from(tax) {
            violations.push(format!(
                "order {order_id} revision {rev}: invalid net/tax/gross conservation"
            ));
        }
    }

    let orders: Vec<(i64, String)> =
        sqlx::query_as("SELECT order_id, currency FROM baskrel_orders.orders ORDER BY order_id")
            .fetch_all(&mut *db)
            .await
            .map_err(text)?;
    summary.orders_checked = orders.len();

    let mut tx = db.begin().await.map_err(text)?;
    for (order_id, currency) in orders {
        if currency != "CAD" {
            violations.push(format!("order {order_id}: unexpected currency {currency}"));
            continue;
        }
        match load_order::<Cad, i64>(&mut tx, order_id, Cad).await {
            Ok(order) => {
                let net_captured = order.net_captured().minor;
                let gross = order.totals().gross.minor;
                let mut running_captured: i128 = 0;
                for (rev_idx, rev) in order.history().iter().enumerate() {
                    let rev_gross = i128::from(rev.totals.gross.minor);
                    match &rev.action {
                        OrderAction::Payment(p) if p.kind == payments::Kind::Capture => {
                            running_captured += i128::from(p.amount.minor);
                            if running_captured > rev_gross {
                                violations.push(format!(
                                    "order {order_id} rev {}: capture {running_captured} exceeds gross at capture time {rev_gross}",
                                    rev_idx + 1
                                ));
                            }
                        }
                        OrderAction::Payment(p)
                            if matches!(p.kind, payments::Kind::Refund { .. }) =>
                        {
                            running_captured -= i128::from(p.amount.minor);
                        }
                        OrderAction::ResolveCapture(res)
                            if matches!(res.outcome, payments::Outcome::Captured { .. }) =>
                        {
                            running_captured += i128::from(res.attempt.amount.minor);
                            if running_captured > rev_gross {
                                violations.push(format!(
                                    "order {order_id} rev {}: resolved capture {running_captured} exceeds gross at capture time {rev_gross}",
                                    rev_idx + 1
                                ));
                            }
                        }
                        OrderAction::ResolveRefund { result, .. }
                            if matches!(result.outcome, payments::Outcome::Refunded { .. }) =>
                        {
                            running_captured -= i128::from(result.attempt.amount.minor);
                        }
                        _ => {}
                    }
                    if running_captured < 0 {
                        violations.push(format!(
                            "order {order_id} rev {}: negative running net_captured {running_captured}",
                            rev_idx + 1
                        ));
                    }
                }
                if net_captured < 0 {
                    violations.push(format!(
                        "order {order_id}: negative net_captured {net_captured}"
                    ));
                }
                if i128::from(net_captured) != running_captured {
                    violations.push(format!(
                        "order {order_id}: net_captured {net_captured} != revision ledger {running_captured}"
                    ));
                }
                let balance_ok = match order.balance() {
                    OrderBalance::Due(due) => due.minor > 0 && due.minor == gross - net_captured,
                    OrderBalance::Settled => gross == net_captured,
                    OrderBalance::Refund(refund) => {
                        refund.minor > 0 && refund.minor == net_captured - gross
                    }
                };
                if !balance_ok {
                    violations.push(format!(
                        "order {order_id}: balance mismatch (gross={gross}, net_captured={net_captured})"
                    ));
                }
            }
            Err(err) => {
                violations.push(format!("order {order_id}: failed to load: {err:?}"));
            }
        }
    }
    tx.rollback().await.map_err(text)?;
    Ok(())
}

async fn check_mail_secrets(
    db: &mut PgConnection,
    effects: &Effects,
    web: &WebState,
    summary: &mut InvariantSummary,
    violations: &mut Vec<String>,
) -> Outcome<()> {
    let mut secrets = BTreeSet::new();
    for secret in &web.gift_card_claim_secrets {
        if !secret.is_empty() {
            secrets.insert(secret.clone());
        }
    }
    for secret in effects.mail.snapshot().recorded_secret_substrings {
        if !secret.is_empty() {
            secrets.insert(secret);
        }
    }
    summary.secrets_checked = secrets.len();

    let audit_rows: Vec<AuditRow> = sqlx::query_as(
        "SELECT id,
                sensitivity,
                event_key,
                recipient,
                COALESCE(subject_preview, '') AS subject_preview,
                COALESCE(error_code, '') AS error_code,
                COALESCE(provider_message_id, '') AS provider_message_id
         FROM baskrel_mail.delivery_audit
         ORDER BY id",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.mail_audit_rows_checked = audit_rows.len();

    for row in &audit_rows {
        if row.event_key == "gift_card.claim_issued" && row.sensitivity != "redacted_audit" {
            violations.push(format!(
                "mail delivery_audit id={}: gift_card.claim_issued must have sensitivity=redacted_audit",
                row.id
            ));
        }
        if (row.sensitivity == "redacted_audit" || row.event_key == "gift_card.claim_issued")
            && !row.subject_preview.is_empty()
        {
            violations.push(format!(
                "mail delivery_audit id={}: redacted_audit row retained subject_preview",
                row.id
            ));
        }
        let haystacks = [
            ("event_key", row.event_key.as_str()),
            ("recipient", row.recipient.as_str()),
            ("subject_preview", row.subject_preview.as_str()),
            ("error_code", row.error_code.as_str()),
            ("provider_message_id", row.provider_message_id.as_str()),
        ];
        for secret in &secrets {
            for (col, value) in haystacks {
                if value.contains(secret.as_str()) {
                    violations.push(format!(
                        "mail delivery_audit id={} column={col}: leaked secret substring",
                        row.id
                    ));
                }
            }
        }
    }

    let outbox_rows: Vec<OutboxRow> = sqlx::query_as(
        "SELECT id,
                idempotency_key,
                event_key,
                from_email,
                to_email,
                COALESCE(reply_to, '') AS reply_to,
                COALESCE(consent_subject, '') AS consent_subject,
                status,
                sensitivity,
                subject,
                COALESCE(text_body, '') AS text_body,
                COALESCE(html_body, '') AS html_body,
                COALESCE(unsubscribe_url, '') AS unsubscribe_url,
                COALESCE(last_error_code, '') AS last_error_code,
                COALESCE(provider_message_id, '') AS provider_message_id,
                provider_accepted_at_ms,
                created_at_ms,
                scrubbed_at_ms
         FROM baskrel_mail.outbox
         ORDER BY id",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.mail_outbox_rows_checked = outbox_rows.len();

    for row in &outbox_rows {
        if matches!(row.status.as_str(), "pending" | "in_flight") {
            violations.push(format!(
                "mail outbox id={}: unexpected non-terminal status {}",
                row.id, row.status
            ));
        }
        if row.status == "sent"
            && !row
                .provider_accepted_at_ms
                .is_some_and(|acc| acc >= row.created_at_ms)
        {
            violations.push(format!(
                "mail outbox id={}: sent row missing valid provider_accepted_at_ms >= created_at_ms",
                row.id
            ));
        }
        if row.event_key == "gift_card.claim_issued" && row.sensitivity != "redacted_audit" {
            violations.push(format!(
                "mail outbox id={}: gift_card.claim_issued must have sensitivity=redacted_audit",
                row.id
            ));
        }
        if (row.sensitivity == "redacted_audit" || row.event_key == "gift_card.claim_issued")
            && matches!(row.status.as_str(), "sent" | "suppressed" | "dead_letter")
            && (row.scrubbed_at_ms.is_none()
                || row.subject != "[redacted]"
                || !row.text_body.is_empty()
                || !row.html_body.is_empty()
                || !row.unsubscribe_url.is_empty())
        {
            violations.push(format!(
                "mail outbox id={}: terminal redacted_audit row was not scrubbed",
                row.id
            ));
        }
        let haystacks = [
            ("idempotency_key", row.idempotency_key.as_str()),
            ("event_key", row.event_key.as_str()),
            ("from_email", row.from_email.as_str()),
            ("to_email", row.to_email.as_str()),
            ("reply_to", row.reply_to.as_str()),
            ("consent_subject", row.consent_subject.as_str()),
            ("subject", row.subject.as_str()),
            ("text_body", row.text_body.as_str()),
            ("html_body", row.html_body.as_str()),
            ("unsubscribe_url", row.unsubscribe_url.as_str()),
            ("last_error_code", row.last_error_code.as_str()),
            ("provider_message_id", row.provider_message_id.as_str()),
        ];
        for secret in &secrets {
            for (col, value) in haystacks {
                if value.contains(secret.as_str()) {
                    violations.push(format!(
                        "mail outbox id={} column={col}: leaked secret substring",
                        row.id
                    ));
                }
            }
        }
    }

    type AttachmentRow = (i64, i64, String, String, Option<Vec<u8>>);
    let attachment_rows: Vec<AttachmentRow> = sqlx::query_as(
        "SELECT id, outbox_id, filename, content_type, content
         FROM baskrel_mail.attachments
         ORDER BY id",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.mail_attachments_checked = attachment_rows.len();
    for (att_id, outbox_id, filename, content_type, content) in &attachment_rows {
        for secret in &secrets {
            if filename.contains(secret.as_str()) {
                violations.push(format!(
                    "mail attachment id={att_id} outbox_id={outbox_id} column=filename: leaked secret substring"
                ));
            }
            if content_type.contains(secret.as_str()) {
                violations.push(format!(
                    "mail attachment id={att_id} outbox_id={outbox_id} column=content_type: leaked secret substring"
                ));
            }
            if let Some(bytes) = content
                && contains_bytes(bytes, secret.as_bytes())
            {
                violations.push(format!(
                    "mail attachment id={att_id} outbox_id={outbox_id} column=content: leaked secret substring"
                ));
            }
        }
    }
    Ok(())
}

async fn check_sequences(
    db: &mut PgConnection,
    backoffice: &BackOfficeState,
    summary: &mut InvariantSummary,
    violations: &mut Vec<String>,
) -> Outcome<()> {
    let counters: Vec<SequenceCounterRow> = sqlx::query_as(
        "SELECT
             c.store_id,
             c.sequence_name,
             c.start_at,
             c.next_value,
             count(a.allocated_value)::bigint AS alloc_count,
             count(DISTINCT a.allocated_value)::bigint AS distinct_values,
             count(DISTINCT a.formatted)::bigint AS distinct_formatted,
             min(a.allocated_value) AS min_val,
             max(a.allocated_value) AS max_val
         FROM baskrel_sequences.counters c
         LEFT JOIN baskrel_sequences.allocations a
           ON a.store_id = c.store_id AND a.sequence_name = c.sequence_name
         GROUP BY c.store_id, c.sequence_name, c.start_at, c.next_value
         ORDER BY c.store_id, c.sequence_name",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;

    summary.sequence_counters_checked = counters.len();
    let mut seen_names = BTreeSet::new();
    for row in counters {
        seen_names.insert(row.sequence_name.clone());
        summary.sequence_allocations_checked += row.alloc_count;
        if row.next_value < row.start_at {
            violations.push(format!(
                "sequence ({}, {}): next_value {} < start_at {}",
                row.store_id, row.sequence_name, row.next_value, row.start_at
            ));
        }
        if row.alloc_count != row.distinct_values || row.alloc_count != row.distinct_formatted {
            violations.push(format!(
                "sequence ({}, {}): duplicate allocations detected",
                row.store_id, row.sequence_name
            ));
        }
        if row.alloc_count != row.next_value - row.start_at {
            violations.push(format!(
                "sequence ({}, {}): non-contiguous count {} != next_value({}) - start_at({})",
                row.store_id, row.sequence_name, row.alloc_count, row.next_value, row.start_at
            ));
        }
        if let Some(min_v) = row.min_val
            && min_v < row.start_at
        {
            violations.push(format!(
                "sequence ({}, {}): min allocated {min_v} < start_at {}",
                row.store_id, row.sequence_name, row.start_at
            ));
        }
        if let Some(max_v) = row.max_val
            && max_v >= row.next_value
        {
            violations.push(format!(
                "sequence ({}, {}): max allocated {max_v} >= next_value {}",
                row.store_id, row.sequence_name, row.next_value
            ));
        }
    }

    for expected in &backoffice.sequence_names {
        if !seen_names.contains(expected) {
            violations.push(format!("missing expected sequence counter {expected}"));
        }
    }
    Ok(())
}

async fn check_evidence_z_close(
    db: &mut PgConnection,
    pos: &PosState,
    summary: &mut InvariantSummary,
    violations: &mut Vec<String>,
) -> Outcome<()> {
    let (total_rows, z_close_rows, distinct_z_keys, bad_payloads): (i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT
                 count(*)::bigint,
                 count(*) FILTER (WHERE kind = 'register_close')::bigint,
                 count(DISTINCT (store_id, subject, event_key)) FILTER (WHERE kind = 'register_close')::bigint,
                 count(*) FILTER (
                     WHERE kind = 'register_close'
                       AND (octet_length(checksum) <> 32 OR octet_length(document) = 0)
                 )::bigint
             FROM baskrel_evidence.records",
        )
        .fetch_one(&mut *db)
        .await
        .map_err(text)?;

    summary.evidence_rows_checked = total_rows;
    summary.z_close_rows_checked = z_close_rows;
    if z_close_rows != distinct_z_keys {
        violations.push(format!(
            "evidence register_close duplicates: rows={z_close_rows}, distinct_keys={distinct_z_keys}"
        ));
    }
    if bad_payloads > 0 {
        violations.push(format!(
            "evidence register_close has {bad_payloads} malformed checksum/document rows"
        ));
    }
    let expected_z = i64::try_from(pos.z_close_evidence_keys.len()).map_err(text)?;
    if z_close_rows < expected_z {
        violations.push(format!(
            "evidence register_close count {z_close_rows} < expected {expected_z}"
        ));
    }
    Ok(())
}

async fn check_gift_cards_and_coupons(
    db: &mut PgConnection,
    summary: &mut InvariantSummary,
    violations: &mut Vec<String>,
) -> Outcome<()> {
    let cards: Vec<GiftCardRow> = sqlx::query_as(
        "SELECT store, currency, digest, issued, tax_exempt, post_tax_tender
         FROM baskrel_gift_cards.cards
         ORDER BY store, id",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.gift_cards_checked = cards.len();

    for row in cards {
        if !row.tax_exempt || !row.post_tax_tender {
            violations.push(format!(
                "gift card store={}: violated tax_exempt/post_tax_tender invariant",
                row.store
            ));
        }
        let Ok(currency_arr): Result<[u8; 3], _> = row.currency.try_into() else {
            violations.push(format!(
                "gift card store={}: invalid currency length",
                row.store
            ));
            continue;
        };
        let Ok(digest_arr): Result<[u8; 32], _> = row.digest.try_into() else {
            violations.push(format!(
                "gift card store={}: invalid digest length",
                row.store
            ));
            continue;
        };
        let card = GiftCard {
            store: row.store,
            currency: currency_arr,
            digest: digest_arr,
        };
        match gift_card_balance(&mut *db, card).await {
            Ok(bal) => {
                if bal.balance < 0
                    || bal.available < 0
                    || bal.balance > row.issued
                    || bal.available > bal.balance
                {
                    violations.push(format!(
                        "gift card id={} store={}: invalid balance={} available={} issued={}",
                        bal.id, row.store, bal.balance, bal.available, row.issued
                    ));
                }
            }
            Err(err) => {
                violations.push(format!(
                    "gift card store={}: balance lookup failed: {err:?}",
                    row.store
                ));
            }
        }
    }

    let coupon_rules: Vec<CouponUsageRow> = sqlx::query_as(
        "SELECT
             r.store,
             r.coupon_id,
             r.usage_limit,
             r.per_customer_limit,
             count(u.order_id) FILTER (WHERE u.state IN ('reserved', 'committed'))::bigint AS active_uses,
             COALESCE((
                 SELECT max(c.cnt)::bigint
                 FROM (
                     SELECT count(*) AS cnt
                     FROM baskrel_coupons.usage_reservations u2
                     WHERE u2.store = r.store
                       AND u2.coupon_id = r.coupon_id
                       AND u2.customer_id IS NOT NULL
                       AND u2.state IN ('reserved', 'committed')
                     GROUP BY u2.customer_id
                 ) c
             ), 0)::bigint AS max_per_customer
         FROM baskrel_coupons.rules r
         LEFT JOIN baskrel_coupons.usage_reservations u
           ON u.store = r.store AND u.coupon_id = r.coupon_id
         GROUP BY r.store, r.coupon_id, r.usage_limit, r.per_customer_limit
         ORDER BY r.store, r.coupon_id",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    summary.coupon_rules_checked = coupon_rules.len();

    for row in coupon_rules {
        if let Some(limit) = row.usage_limit
            && row.active_uses > limit
        {
            violations.push(format!(
                "coupon ({}, {}): active_uses {} > usage_limit {limit}",
                row.store, row.coupon_id, row.active_uses
            ));
        }
        if let Some(limit) = row.per_customer_limit
            && row.max_per_customer > limit
        {
            violations.push(format!(
                "coupon ({}, {}): max_per_customer {} > per_customer_limit {limit}",
                row.store, row.coupon_id, row.max_per_customer
            ));
        }
    }
    Ok(())
}
