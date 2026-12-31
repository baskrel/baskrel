//! Deterministic, fault-injectable simulated external effects for full-year replay.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use baskrel_feeds::analytics::{AnalyticsEvent, AnalyticsEventKind, AnalyticsSink};
use baskrel_mail::{DeliveryReceipt, DispatchMessage, MailTransport, Sensitivity, TransportError};
use baskrel_media_store::MemoryMediaStore;
use baskrel_payments::gateway::GatewayError;
use baskrel_payments_moneris::HttpExchange;
use http::{Response, StatusCode, header};

const DEFAULT_TIMEZONE_OFFSET_MINUTES: i32 = -300;
const MAX_TIMEZONE_OFFSET_MINUTES: i32 = 840;
const XML_CONTENT_TYPE: &str = "application/xml; charset=utf-8";
const MONERIS_APPROVED_CODE: &str = "027";
const TRANS_TYPE_PREAUTH: &str = "01";
const TRANS_TYPE_COMPLETION: &str = "02";
const TRANS_TYPE_REFUND: &str = "04";
const TRANS_TYPE_PURCHASE_CORRECTION: &str = "11";

/// Bundle of deterministic simulated external dependencies shared across replay stages.
pub struct Effects {
    now_ms: Arc<AtomicI64>,
    pub moneris: SimulatedMonerisExchange,
    pub mail: SimulatedMailTransport,
    pub media: MemoryMediaStore,
    pub analytics: SimulatedAnalyticsSink,
}

impl fmt::Debug for Effects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Effects")
            .field("now_ms", &self.now_ms())
            .field("moneris", &self.moneris)
            .field("mail", &self.mail)
            .field("media", &self.media)
            .field("analytics", &self.analytics)
            .finish()
    }
}

impl Default for Effects {
    fn default() -> Self {
        Self::new(crate::clock::calendar_milestones_2024().jan_open)
    }
}

impl Effects {
    /// Construct simulated external effects anchored to `initial_now_ms` (never `SystemTime::now()`).
    pub fn new(initial_now_ms: i64) -> Self {
        let now_ms = Arc::new(AtomicI64::new(initial_now_ms));
        Self {
            moneris: SimulatedMonerisExchange::with_clock(Arc::clone(&now_ms)),
            mail: SimulatedMailTransport::with_clock(Arc::clone(&now_ms)),
            media: MemoryMediaStore::new(),
            analytics: SimulatedAnalyticsSink::default(),
            now_ms,
        }
    }

    /// Current controlled timestamp in Unix epoch milliseconds.
    pub fn now_ms(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    /// Advance or rewind the controlled timestamp shared by Moneris and mail receipts.
    pub fn set_now_ms(&self, now_ms: i64) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    /// Snapshot `(moneris_http_calls, mail_unique_deliveries, analytics_events)`.
    pub fn counters(&self) -> (u64, u64, u64) {
        let moneris_calls = self.moneris.snapshot().http_calls;
        let mail_unique = self.mail.snapshot().unique_deliveries;
        let analytics_events = self.analytics.event_count();
        (moneris_calls, mail_unique, analytics_events)
    }

    /// Non-destructive baseline snapshot `(moneris_http_calls, mail_unique_deliveries, analytics_events)`
    /// captured before replay checks without clearing authoritative ledgers.
    pub fn reset_counters_snapshot(&self) -> (u64, u64, u64) {
        self.counters()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MonerisOp {
    Preauth,
    Completion,
    Void,
    PurchaseCorrection,
    Refund,
}

impl MonerisOp {
    fn from_fault_kind(raw: &str) -> Self {
        match raw {
            "res_preauth_cc" | "preauth" | "authorize" => Self::Preauth,
            "completion" | "capture" => Self::Completion,
            "void" => Self::Void,
            "purchasecorrection" | "purchase_correction" => Self::PurchaseCorrection,
            "refund" => Self::Refund,
            other => panic!("unsupported Moneris fault operation kind: {other}"),
        }
    }

    const fn trans_type(self) -> &'static str {
        match self {
            Self::Preauth => TRANS_TYPE_PREAUTH,
            Self::Completion | Self::Void => TRANS_TYPE_COMPLETION,
            Self::PurchaseCorrection => TRANS_TYPE_PURCHASE_CORRECTION,
            Self::Refund => TRANS_TYPE_REFUND,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LedgerKey {
    op: MonerisOp,
    order_id: String,
    parent_txn_number: Option<String>,
    amount: Option<String>,
}

#[derive(Debug, Clone)]
struct LedgerEntry {
    txn_number: String,
    trans_date: String,
    trans_time: String,
}

#[derive(Debug, Clone)]
struct ParsedMonerisRequest {
    status_check: bool,
    key: LedgerKey,
}

#[derive(Debug, Default)]
struct MonerisState {
    next_txn_seq: u64,
    http_calls: u64,
    inquiries: u64,
    unique_charges: u64,
    pending_lost_ack: BTreeMap<MonerisOp, usize>,
    entries: BTreeMap<LedgerKey, LedgerEntry>,
    captures_by_order: BTreeMap<String, Vec<String>>,
    voids_by_order: BTreeMap<String, Vec<String>>,
    refunds_by_order: BTreeMap<String, Vec<String>>,
}

/// Snapshot of simulated Moneris traffic and accepted ledger entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MonerisSnapshot {
    pub http_calls: u64,
    /// Distinct accepted positive completions (captures), excluding preauth holds and voids.
    pub unique_charges: u64,
    pub captures_by_order: BTreeMap<String, Vec<String>>,
    pub voids_by_order: BTreeMap<String, Vec<String>>,
    pub refunds_by_order: BTreeMap<String, Vec<String>>,
    pub inquiries: u64,
}

/// Deterministic, clone-sharing Moneris XML [`HttpExchange`] with lost-ack fault injection.
#[derive(Clone)]
pub struct SimulatedMonerisExchange {
    state: Arc<Mutex<MonerisState>>,
    now_ms: Arc<AtomicI64>,
    timezone_offset_minutes: Arc<AtomicI32>,
}

impl fmt::Debug for SimulatedMonerisExchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SimulatedMonerisExchange")
            .field("snapshot", &self.snapshot())
            .field(
                "timezone_offset_minutes",
                &self.timezone_offset_minutes.load(Ordering::SeqCst),
            )
            .finish()
    }
}

impl Default for SimulatedMonerisExchange {
    fn default() -> Self {
        Self::with_clock(Arc::new(AtomicI64::new(
            crate::clock::calendar_milestones_2024().jan_open,
        )))
    }
}

impl SimulatedMonerisExchange {
    pub fn with_clock(now_ms: Arc<AtomicI64>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MonerisState::default())),
            now_ms,
            timezone_offset_minutes: Arc::new(AtomicI32::new(DEFAULT_TIMEZONE_OFFSET_MINUTES)),
        }
    }

    /// Match the `Credentials::timezone_offset_minutes` used by `MonerisCodec`.
    pub fn set_timezone_offset_minutes(&self, offset: i32) {
        assert!(
            (-MAX_TIMEZONE_OFFSET_MINUTES..=MAX_TIMEZONE_OFFSET_MINUTES).contains(&offset),
            "timezone offset out of range: {offset}"
        );
        self.timezone_offset_minutes.store(offset, Ordering::SeqCst);
    }

    /// Arm a single simulated timeout/crash occurring after the gateway accepts the next matching write.
    pub fn arm_lost_ack_once(&self, operation_kind: &str) {
        let op = MonerisOp::from_fault_kind(operation_kind);
        let mut state = self.state.lock().expect("moneris state lock poisoned");
        *state.pending_lost_ack.entry(op).or_insert(0) += 1;
    }

    /// Return a deterministic snapshot of counters and accepted transactions by order ID.
    pub fn snapshot(&self) -> MonerisSnapshot {
        let state = self.state.lock().expect("moneris state lock poisoned");
        MonerisSnapshot {
            http_calls: state.http_calls,
            unique_charges: state.unique_charges,
            captures_by_order: state.captures_by_order.clone(),
            voids_by_order: state.voids_by_order.clone(),
            refunds_by_order: state.refunds_by_order.clone(),
            inquiries: state.inquiries,
        }
    }

    fn handle_request(&self, body: &[u8]) -> Result<Response<Vec<u8>>, GatewayError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| GatewayError::Transport("simulated moneris lock poisoned".to_owned()))?;
        state.http_calls += 1;
        let parsed = parse_moneris_request(body)?;

        if parsed.status_check {
            state.inquiries += 1;
            return match state.entries.get(&parsed.key) {
                Some(entry) => build_approved_response(&parsed.key, entry),
                None => build_pending_response(&parsed.key),
            };
        }

        if let Some(existing) = state.entries.get(&parsed.key) {
            return build_approved_response(&parsed.key, existing);
        }

        state.next_txn_seq += 1;
        let txn_number = format!("BP-TXN-{:06}", state.next_txn_seq);
        let tz_offset = self.timezone_offset_minutes.load(Ordering::SeqCst);
        let (trans_date, trans_time) =
            format_local_date_time(self.now_ms.load(Ordering::SeqCst), tz_offset);
        let entry = LedgerEntry {
            txn_number: txn_number.clone(),
            trans_date,
            trans_time,
        };

        match parsed.key.op {
            MonerisOp::Completion => {
                state.unique_charges += 1;
                state
                    .captures_by_order
                    .entry(parsed.key.order_id.clone())
                    .or_default()
                    .push(txn_number);
            }
            MonerisOp::Void => {
                state
                    .voids_by_order
                    .entry(parsed.key.order_id.clone())
                    .or_default()
                    .push(txn_number);
            }
            MonerisOp::Refund => {
                state
                    .refunds_by_order
                    .entry(parsed.key.order_id.clone())
                    .or_default()
                    .push(txn_number);
            }
            MonerisOp::Preauth | MonerisOp::PurchaseCorrection => {}
        }

        state.entries.insert(parsed.key.clone(), entry.clone());

        if let Some(count) = state.pending_lost_ack.get_mut(&parsed.key.op) {
            *count -= 1;
            if *count == 0 {
                state.pending_lost_ack.remove(&parsed.key.op);
            }
            return Err(GatewayError::Transport(
                "simulated lost ack after gateway acceptance".to_owned(),
            ));
        }

        build_approved_response(&parsed.key, &entry)
    }
}

impl HttpExchange for SimulatedMonerisExchange {
    async fn execute(
        &self,
        request: http::Request<Vec<u8>>,
    ) -> Result<Response<Vec<u8>>, GatewayError> {
        self.handle_request(request.body())
    }
}

#[derive(Debug, Clone)]
struct DeliveredMail {
    receipt: DeliveryReceipt,
    payload_fingerprint: [u8; 32],
}

#[derive(Debug, Default)]
struct MailState {
    next_msg_seq: u64,
    transport_attempts: u64,
    armed_lost_ack: BTreeSet<String>,
    delivered: BTreeMap<String, DeliveredMail>,
    recorded_secret_substrings: BTreeSet<String>,
}

/// Snapshot of simulated mail deliveries and captured secret substrings for audit checks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailSnapshot {
    pub transport_attempts: u64,
    pub unique_deliveries: u64,
    pub delivered_idempotency_keys: Vec<String>,
    pub recorded_secret_substrings: Vec<String>,
}

/// Deterministic, idempotent simulated [`MailTransport`] with lost-ack fault injection.
#[derive(Clone)]
pub struct SimulatedMailTransport {
    state: Arc<Mutex<MailState>>,
    now_ms: Arc<AtomicI64>,
}

impl fmt::Debug for SimulatedMailTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock().expect("mail state lock poisoned");
        f.debug_struct("SimulatedMailTransport")
            .field("transport_attempts", &state.transport_attempts)
            .field("unique_deliveries", &state.delivered.len())
            .field(
                "recorded_secret_count",
                &state.recorded_secret_substrings.len(),
            )
            .finish()
    }
}

impl Default for SimulatedMailTransport {
    fn default() -> Self {
        Self::with_clock(Arc::new(AtomicI64::new(
            crate::clock::calendar_milestones_2024().jan_open,
        )))
    }
}

impl SimulatedMailTransport {
    pub fn with_clock(now_ms: Arc<AtomicI64>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MailState::default())),
            now_ms,
        }
    }

    /// Arm a single transient failure occurring after the provider accepts `idempotency_key`.
    pub fn arm_lost_ack_once(&self, idempotency_key: &str) {
        let mut state = self.state.lock().expect("mail state lock poisoned");
        state.armed_lost_ack.insert(idempotency_key.to_owned());
    }

    /// Register a secret token substring that audit-scrubbing checks must never find persisted.
    pub fn record_secret_for_audit_check(&self, secret: impl Into<String>) {
        let secret = secret.into();
        if !secret.is_empty() {
            let mut state = self.state.lock().expect("mail state lock poisoned");
            state.recorded_secret_substrings.insert(secret);
        }
    }

    /// Return the recorded SHA-256 payload fingerprint for an accepted `idempotency_key`.
    pub fn payload_digest(&self, idempotency_key: &str) -> Option<[u8; 32]> {
        let state = self.state.lock().expect("mail state lock poisoned");
        state
            .delivered
            .get(idempotency_key)
            .map(|entry| entry.payload_fingerprint)
    }

    /// Return a deterministic snapshot of mail counters, idempotency keys, and captured secrets.
    pub fn snapshot(&self) -> MailSnapshot {
        let state = self.state.lock().expect("mail state lock poisoned");
        MailSnapshot {
            transport_attempts: state.transport_attempts,
            unique_deliveries: state.delivered.len() as u64,
            delivered_idempotency_keys: state.delivered.keys().cloned().collect(),
            recorded_secret_substrings: state.recorded_secret_substrings.iter().cloned().collect(),
        }
    }
}

impl MailTransport for SimulatedMailTransport {
    async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        let fingerprint = message.message.payload_fingerprint();
        let key = message.message.idempotency_key.clone();
        let mut state = self.state.lock().map_err(|_| TransportError::Transient {
            code: "simulated_mail_lock_poisoned".to_owned(),
            retry_after_ms: Some(1_000),
        })?;

        state.transport_attempts += 1;
        if message.message.sensitivity == Sensitivity::RedactedAudit {
            capture_https_urls(
                &message.message.text_body,
                &mut state.recorded_secret_substrings,
            );
            if let Some(html) = &message.message.html_body {
                capture_https_urls(html, &mut state.recorded_secret_substrings);
            }
        }

        if let Some(existing) = state.delivered.get(&key) {
            if existing.payload_fingerprint != fingerprint {
                return Err(TransportError::Permanent {
                    code: "idempotency_conflict".to_owned(),
                });
            }
            return Ok(existing.receipt.clone());
        }

        state.next_msg_seq += 1;
        let receipt = DeliveryReceipt {
            provider_message_id: format!("bp-mail-{:06}", state.next_msg_seq),
            accepted_ms: self.now_ms.load(Ordering::SeqCst),
        };
        state.delivered.insert(
            key.clone(),
            DeliveredMail {
                receipt: receipt.clone(),
                payload_fingerprint: fingerprint,
            },
        );

        if state.armed_lost_ack.remove(&key) {
            return Err(TransportError::Transient {
                code: "simulated_lost_ack".to_owned(),
                retry_after_ms: Some(1_000),
            });
        }

        Ok(receipt)
    }
}

/// Shared, deterministic sink capturing consent-gated [`AnalyticsEvent`] emissions.
#[derive(Clone, Default)]
pub struct SimulatedAnalyticsSink {
    events: Arc<Mutex<Vec<AnalyticsEvent>>>,
}

impl fmt::Debug for SimulatedAnalyticsSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SimulatedAnalyticsSink")
            .field("event_count", &self.event_count())
            .finish()
    }
}

impl SimulatedAnalyticsSink {
    /// Return concise `"kind:event_id:path"` tags in emission order.
    pub fn snapshot(&self) -> Vec<String> {
        let events = self.events.lock().expect("analytics sink lock poisoned");
        events
            .iter()
            .map(|event| {
                format!(
                    "{}:{}:{}",
                    event_kind_str(event.kind),
                    event.event_id,
                    event.path
                )
            })
            .collect()
    }

    /// Return cloned events in emission order.
    pub fn events(&self) -> Vec<AnalyticsEvent> {
        self.events
            .lock()
            .expect("analytics sink lock poisoned")
            .clone()
    }

    fn event_count(&self) -> u64 {
        self.events
            .lock()
            .expect("analytics sink lock poisoned")
            .len() as u64
    }
}

impl AnalyticsSink for SimulatedAnalyticsSink {
    fn emit(&mut self, event: &AnalyticsEvent) -> Result<(), baskrel_feeds::Error> {
        let mut events = self
            .events
            .lock()
            .map_err(|_| baskrel_feeds::Error::InvalidField)?;
        events.push(event.clone());
        Ok(())
    }
}

const fn event_kind_str(kind: AnalyticsEventKind) -> &'static str {
    match kind {
        AnalyticsEventKind::PageView => "page_view",
        AnalyticsEventKind::ViewItem => "view_item",
        AnalyticsEventKind::AddToCart => "add_to_cart",
        AnalyticsEventKind::BeginCheckout => "begin_checkout",
        AnalyticsEventKind::Purchase => "purchase",
    }
}

fn capture_https_urls(text: &str, out: &mut BTreeSet<String>) {
    const SCHEME: &str = "https://";
    let mut rest = text;
    while let Some(start) = rest.find(SCHEME) {
        let after_scheme = &rest[start + SCHEME.len()..];
        let end = after_scheme
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | ';' | ',')
            })
            .unwrap_or(after_scheme.len());
        let candidate = &rest[start..start + SCHEME.len() + end];
        let trimmed = candidate.trim_end_matches('.');
        if trimmed.len() > SCHEME.len() {
            out.insert(trimmed.to_owned());
        }
        rest = &after_scheme[end..];
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_xml(raw: &str) -> Result<String, GatewayError> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after
            .find(';')
            .ok_or_else(|| GatewayError::Protocol("unterminated XML entity".to_owned()))?;
        let ch = match &after[..semi] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => return Err(GatewayError::Protocol("unsupported XML entity".to_owned())),
        };
        out.push(ch);
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn extract_tag<'a>(xml: &'a str, tag: &str) -> Result<Option<(&'a str, &'a str)>, GatewayError> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = xml.find(&open) else {
        return Ok(None);
    };
    let inner_start = start + open.len();
    let end_rel = xml[inner_start..]
        .find(&close)
        .ok_or_else(|| GatewayError::Protocol(format!("missing closing tag </{tag}>")))?;
    let inner = &xml[inner_start..inner_start + end_rel];
    let after = &xml[inner_start + end_rel + close.len()..];
    Ok(Some((inner, after)))
}

fn require_tag_value(xml: &str, tag: &str) -> Result<String, GatewayError> {
    let (raw, _) = extract_tag(xml, tag)?
        .ok_or_else(|| GatewayError::Protocol(format!("missing required tag <{tag}>")))?;
    unescape_xml(raw)
}

fn parse_moneris_request(body: &[u8]) -> Result<ParsedMonerisRequest, GatewayError> {
    let xml = std::str::from_utf8(body)
        .map_err(|_| GatewayError::Protocol("moneris request is not valid UTF-8".to_owned()))?;
    let inner = xml
        .strip_prefix("<request>")
        .and_then(|s| s.strip_suffix("</request>"))
        .ok_or_else(|| GatewayError::Protocol("missing <request> envelope".to_owned()))?;
    let (_, after_store) = extract_tag(inner, "store_id")?
        .ok_or_else(|| GatewayError::Protocol("missing <store_id>".to_owned()))?;
    let (_, after_token) = extract_tag(after_store, "api_token")?
        .ok_or_else(|| GatewayError::Protocol("missing <api_token>".to_owned()))?;
    let (status_raw, action_xml) = extract_tag(after_token, "status_check")?
        .ok_or_else(|| GatewayError::Protocol("missing <status_check>".to_owned()))?;
    let status_check = match status_raw {
        "true" => true,
        "false" => false,
        _ => return Err(GatewayError::Protocol("invalid <status_check>".to_owned())),
    };

    let key = if let Some((payload, _)) = extract_tag(action_xml, "res_preauth_cc")? {
        LedgerKey {
            op: MonerisOp::Preauth,
            order_id: require_tag_value(payload, "order_id")?,
            parent_txn_number: None,
            amount: Some(require_tag_value(payload, "amount")?),
        }
    } else if let Some((payload, _)) = extract_tag(action_xml, "completion")? {
        let amount = require_tag_value(payload, "comp_amount")?;
        let op = if amount == "0.00" {
            MonerisOp::Void
        } else {
            MonerisOp::Completion
        };
        LedgerKey {
            op,
            order_id: require_tag_value(payload, "order_id")?,
            parent_txn_number: Some(require_tag_value(payload, "txn_number")?),
            amount: Some(amount),
        }
    } else if let Some((payload, _)) = extract_tag(action_xml, "purchasecorrection")? {
        LedgerKey {
            op: MonerisOp::PurchaseCorrection,
            order_id: require_tag_value(payload, "order_id")?,
            parent_txn_number: Some(require_tag_value(payload, "txn_number")?),
            amount: None,
        }
    } else if let Some((payload, _)) = extract_tag(action_xml, "refund")? {
        LedgerKey {
            op: MonerisOp::Refund,
            order_id: require_tag_value(payload, "order_id")?,
            parent_txn_number: Some(require_tag_value(payload, "txn_number")?),
            amount: Some(require_tag_value(payload, "amount")?),
        }
    } else {
        return Err(GatewayError::Protocol(
            "unsupported Moneris action element".to_owned(),
        ));
    };

    Ok(ParsedMonerisRequest { status_check, key })
}

fn xml_response(body: String) -> Result<Response<Vec<u8>>, GatewayError> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, XML_CONTENT_TYPE)
        .body(body.into_bytes())
        .map_err(|_| GatewayError::Protocol("failed to build simulated XML response".to_owned()))
}

fn build_approved_response(
    key: &LedgerKey,
    entry: &LedgerEntry,
) -> Result<Response<Vec<u8>>, GatewayError> {
    let amount_tag = key
        .amount
        .as_deref()
        .map(|amount| format!("<TransAmount>{}</TransAmount>", escape_xml(amount)))
        .unwrap_or_default();
    let body = format!(
        "<response><receipt><ReceiptId>{}</ReceiptId><TransID>{}</TransID><TransType>{}</TransType>{amount_tag}<TransDate>{}</TransDate><TransTime>{}</TransTime><Complete>true</Complete><TimedOut>false</TimedOut><ResponseCode>{MONERIS_APPROVED_CODE}</ResponseCode></receipt></response>",
        escape_xml(&key.order_id),
        escape_xml(&entry.txn_number),
        key.op.trans_type(),
        entry.trans_date,
        entry.trans_time,
    );
    xml_response(body)
}

fn build_pending_response(key: &LedgerKey) -> Result<Response<Vec<u8>>, GatewayError> {
    let amount_tag = key
        .amount
        .as_deref()
        .map(|amount| format!("<TransAmount>{}</TransAmount>", escape_xml(amount)))
        .unwrap_or_default();
    let body = format!(
        "<response><receipt><ReceiptId>{}</ReceiptId><TransType>{}</TransType>{amount_tag}<Complete>false</Complete><TimedOut>false</TimedOut><ResponseCode>null</ResponseCode></receipt></response>",
        escape_xml(&key.order_id),
        key.op.trans_type(),
    );
    xml_response(body)
}

/// Format UTC epoch milliseconds as `(YYYY-MM-DD, HH:MM:SS)` at `timezone_offset_minutes` east of UTC.
fn format_local_date_time(utc_ms: i64, timezone_offset_minutes: i32) -> (String, String) {
    let local_ms = utc_ms + i64::from(timezone_offset_minutes) * 60_000;
    let local_secs = local_ms.div_euclid(1_000);
    let days = local_secs.div_euclid(86_400);
    let sec_of_day = local_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = sec_of_day / 3_600;
    let minute = (sec_of_day % 3_600) / 60;
    let second = sec_of_day % 60;
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{hour:02}:{minute:02}:{second:02}"),
    )
}

/// Civil `(year, month, day)` from days since 1970-01-01 (Howard Hinnant inverse).
fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    (y as i32, m as u8, d as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cad;
    use crate::cad;
    use crate::clock::utc_ms;
    use baskrel_feeds::analytics::{
        AnalyticsConsent, AnalyticsEvent, AnalyticsEventKind, AnalyticsItem,
        dispatch_analytics_event,
    };
    use baskrel_mail::{
        ClaimTokenLink, DispatchMessage, MailCategory, MailTransport, OutboundMessage, Sensitivity,
        TransportError,
    };
    use baskrel_payments::ProviderReference;
    use baskrel_payments::gateway::{
        AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
        PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
    };
    use baskrel_payments_moneris::{
        Credentials, Environment, ExpectedReceipt, HttpExchange, MonerisCodec, MonerisGateway,
    };

    fn test_codec() -> MonerisCodec {
        MonerisCodec::new(Credentials {
            store_id: "store-bp".to_owned(),
            api_token: "token-bp".to_owned(),
            environment: Environment::Sandbox,
            timezone_offset_minutes: -300,
        })
        .unwrap()
    }

    fn test_gateway(
        exchange: SimulatedMonerisExchange,
    ) -> MonerisGateway<SimulatedMonerisExchange, Cad> {
        MonerisGateway::new(test_codec(), exchange, "bp-cad-acct", Cad).unwrap()
    }

    fn test_dispatch(
        idempotency_key: &str,
        sensitivity: Sensitivity,
        text_body: &str,
    ) -> DispatchMessage {
        DispatchMessage {
            store: 1,
            outbox_id: 10,
            attempt: 1,
            message: OutboundMessage {
                idempotency_key: idempotency_key.to_owned(),
                event_key: "order.confirmed".to_owned(),
                category: MailCategory::Transactional,
                sensitivity,
                from_email: "orders@borealpantry.example".to_owned(),
                to_email: "shopper@borealpantry.example".to_owned(),
                reply_to: None,
                consent_subject: None,
                subject: "Boreal Pantry Goods notice".to_owned(),
                text_body: text_body.to_owned(),
                html_body: None,
                unsubscribe_url: None,
                attachments: Vec::new(),
            },
        }
    }

    #[tokio::test]
    async fn moneris_lost_ack_records_txn_once_and_does_not_double_charge_on_replay() {
        let initial_ms = utc_ms(2024, 2, 29, 17, 0, 0);
        let effects = Effects::new(initial_ms);
        let codec = test_codec();
        let gateway = test_gateway(effects.moneris.clone());
        let auth_ref = ProviderReference::new("BP-ORD-1001", "BP-AUTH-0001").unwrap();

        effects.moneris.arm_lost_ack_once("completion");

        let first_req = codec.build_completion(&auth_ref, 4299, false).unwrap();
        let err = effects.moneris.execute(first_req).await.unwrap_err();
        assert!(matches!(err, GatewayError::Transport(_)), "{err:?}");

        let after_lost_ack = effects.moneris.snapshot();
        assert_eq!(after_lost_ack.http_calls, 1);
        assert_eq!(after_lost_ack.inquiries, 0);
        assert_eq!(after_lost_ack.unique_charges, 1);
        assert_eq!(
            after_lost_ack.captures_by_order.get("BP-ORD-1001"),
            Some(&vec!["BP-TXN-000001".to_owned()])
        );

        let inquiry = gateway
            .inquire_status(StatusInquiryRequest {
                attempt_id: 2,
                account: "bp-cad-acct".to_owned(),
                operation: GatewayOperation::Capture,
                provider_order_id: "BP-ORD-1001".to_owned(),
                parent_txn_number: Some("BP-AUTH-0001".to_owned()),
                amount: Some(cad(4299)),
                token: None,
            })
            .await
            .unwrap();
        assert_eq!(
            inquiry,
            StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: ProviderReference::new("BP-ORD-1001", "BP-TXN-000001").unwrap(),
                occurred_ms: initial_ms,
            })
        );

        // Replaying the same completion request must return the existing capture without double-charging.
        effects.set_now_ms(initial_ms + 60_000);
        let replay_req = codec.build_completion(&auth_ref, 4299, false).unwrap();
        let replay_resp = effects.moneris.execute(replay_req).await.unwrap();
        let replay_outcome = codec
            .parse_response(
                &ExpectedReceipt {
                    order_id: "BP-ORD-1001",
                    trans_type: "02",
                    amount_minor: Some(4299),
                    parent_txn_number: Some("BP-AUTH-0001"),
                },
                &replay_resp,
            )
            .unwrap();
        assert_eq!(
            replay_outcome,
            GatewayOutcome::Approved {
                provider_ref: ProviderReference::new("BP-ORD-1001", "BP-TXN-000001").unwrap(),
                occurred_ms: initial_ms,
            }
        );

        let after_replay = effects.moneris.snapshot();
        assert_eq!(after_replay.http_calls, 3);
        assert_eq!(after_replay.inquiries, 1);
        assert_eq!(after_replay.unique_charges, 1);
        assert_eq!(
            after_replay.captures_by_order.get("BP-ORD-1001"),
            Some(&vec!["BP-TXN-000001".to_owned()])
        );
    }

    #[tokio::test]
    async fn moneris_auth_capture_void_refund_and_unknown_inquiry_use_controlled_clock() {
        let t0 = utc_ms(2024, 1, 15, 14, 0, 0);
        let t1 = utc_ms(2024, 1, 15, 15, 30, 5);
        let t2 = utc_ms(2024, 1, 16, 10, 0, 0);
        let effects = Effects::new(t0);
        let gateway = test_gateway(effects.moneris.clone());

        // Inquiry before any write returns PendingOrUnknown.
        let unknown = gateway
            .inquire_status(StatusInquiryRequest {
                attempt_id: 1,
                account: "bp-cad-acct".to_owned(),
                operation: GatewayOperation::Capture,
                provider_order_id: "BP-ORD-MISSING".to_owned(),
                parent_txn_number: Some("BP-AUTH-NONE".to_owned()),
                amount: Some(cad(1000)),
                token: None,
            })
            .await
            .unwrap();
        assert_eq!(unknown, StatusResult::PendingOrUnknown);

        // Authorize -> Capture -> Refund on order 2001.
        let auth = gateway
            .authorize(AuthorizeRequest {
                attempt_id: 2,
                account: "bp-cad-acct".to_owned(),
                provider_order_id: "BP-ORD-2001".to_owned(),
                amount: cad(5000),
                token: "ot-bp-2001".to_owned(),
            })
            .await
            .unwrap();
        let auth_ref = match auth {
            GatewayOutcome::Approved {
                provider_ref,
                occurred_ms,
            } => {
                assert_eq!(occurred_ms, t0);
                assert_eq!(provider_ref.txn_number, "BP-TXN-000001");
                provider_ref
            }
            other => panic!("expected approved preauth, got {other:?}"),
        };

        effects.set_now_ms(t1);
        let capture = gateway
            .capture(CaptureRequest {
                attempt_id: 3,
                account: "bp-cad-acct".to_owned(),
                authorization: auth_ref,
                amount: cad(5000),
            })
            .await
            .unwrap();
        let capture_ref = match capture {
            GatewayOutcome::Approved {
                provider_ref,
                occurred_ms,
            } => {
                assert_eq!(occurred_ms, t1);
                assert_eq!(provider_ref.txn_number, "BP-TXN-000002");
                provider_ref
            }
            other => panic!("expected approved capture, got {other:?}"),
        };

        effects.set_now_ms(t2);
        let refund = gateway
            .refund(RefundRequest {
                attempt_id: 4,
                account: "bp-cad-acct".to_owned(),
                capture: capture_ref,
                amount: cad(1500),
            })
            .await
            .unwrap();
        match refund {
            GatewayOutcome::Approved {
                provider_ref,
                occurred_ms,
            } => {
                assert_eq!(occurred_ms, t2);
                assert_eq!(provider_ref.txn_number, "BP-TXN-000003");
            }
            other => panic!("expected approved refund, got {other:?}"),
        }

        // Authorize -> Void on order 2002; arming "completion" must not trip on $0.00 void.
        effects.moneris.arm_lost_ack_once("completion");
        let void_auth = gateway
            .authorize(AuthorizeRequest {
                attempt_id: 5,
                account: "bp-cad-acct".to_owned(),
                provider_order_id: "BP-ORD-2002".to_owned(),
                amount: cad(2500),
                token: "ot-bp-2002".to_owned(),
            })
            .await
            .unwrap();
        let void_auth_ref = match void_auth {
            GatewayOutcome::Approved { provider_ref, .. } => provider_ref,
            other => panic!("expected approved preauth, got {other:?}"),
        };
        let void = gateway
            .void(VoidRequest {
                attempt_id: 6,
                account: "bp-cad-acct".to_owned(),
                authorization: void_auth_ref,
            })
            .await
            .unwrap();
        match void {
            GatewayOutcome::Approved { provider_ref, .. } => {
                assert_eq!(provider_ref.txn_number, "BP-TXN-000005");
            }
            other => panic!("expected approved void, got {other:?}"),
        }

        let snap = effects.moneris.snapshot();
        assert_eq!(snap.http_calls, 6);
        assert_eq!(snap.inquiries, 1);
        assert_eq!(snap.unique_charges, 1);
        assert_eq!(
            snap.captures_by_order.get("BP-ORD-2001"),
            Some(&vec!["BP-TXN-000002".to_owned()])
        );
        assert_eq!(
            snap.refunds_by_order.get("BP-ORD-2001"),
            Some(&vec!["BP-TXN-000003".to_owned()])
        );
        assert_eq!(
            snap.voids_by_order.get("BP-ORD-2002"),
            Some(&vec!["BP-TXN-000005".to_owned()])
        );
    }

    #[tokio::test]
    async fn moneris_rejects_malformed_xml_request() {
        let effects = Effects::new(utc_ms(2024, 1, 1, 5, 0, 0));
        let req = http::Request::builder()
            .method(http::Method::POST)
            .uri(Environment::Sandbox.gateway_url())
            .body(b"<request><broken".to_vec())
            .unwrap();
        let err = effects.moneris.execute(req).await.unwrap_err();
        assert!(matches!(err, GatewayError::Protocol(_)), "{err:?}");
    }

    #[tokio::test]
    async fn mail_lost_ack_deduplicates_by_idempotency_key() {
        let first_ms = utc_ms(2024, 3, 10, 12, 0, 0);
        let effects = Effects::new(first_ms);
        effects.mail.arm_lost_ack_once("idem-1");

        let message = test_dispatch("idem-1", Sensitivity::Standard, "Order confirmed.");
        let first_err = effects.mail.send(&message).await.unwrap_err();
        assert!(
            matches!(first_err, TransportError::Transient { .. }),
            "{first_err:?}"
        );

        effects.set_now_ms(first_ms + 30_000);
        let retry_msg = DispatchMessage {
            attempt: 2,
            ..message.clone()
        };
        let receipt = effects.mail.send(&retry_msg).await.unwrap();
        assert_eq!(receipt.provider_message_id, "bp-mail-000001");
        assert_eq!(receipt.accepted_ms, first_ms);

        let conflict_msg = test_dispatch("idem-1", Sensitivity::Standard, "Different body.");
        let conflict_err = effects.mail.send(&conflict_msg).await.unwrap_err();
        assert!(
            matches!(conflict_err, TransportError::Permanent { .. }),
            "{conflict_err:?}"
        );

        let snap = effects.mail.snapshot();
        assert_eq!(snap.transport_attempts, 3);
        assert_eq!(snap.unique_deliveries, 1);
        assert_eq!(snap.delivered_idempotency_keys, vec!["idem-1".to_owned()]);
        assert_eq!(
            effects.mail.payload_digest("idem-1"),
            Some(message.message.payload_fingerprint())
        );
    }

    #[tokio::test]
    async fn mail_records_claim_secrets_for_audit_check() {
        let effects = Effects::new(utc_ms(2024, 6, 30, 16, 0, 0));
        let claim = ClaimTokenLink::new("https://borealpantry.example/claim/gc-tok-98765").unwrap();
        effects
            .mail
            .record_secret_for_audit_check("manual-secret-token-42");
        let mut msg = test_dispatch(
            "idem-gc-1",
            Sensitivity::RedactedAudit,
            &format!(
                "Claim at {} or visit https://borealpantry.example/claim/gc-tok-a,https://borealpantry.example/claim/gc-tok-b; https://.",
                claim.as_str()
            ),
        );
        msg.message.html_body = Some(
            r#"<p><a href="https://borealpantry.example/claim/gc-tok-html">Redeem</a><img src="https://borealpantry.example/claim/gc-tok-img" alt="x"/></p>"#
                .to_owned(),
        );
        let receipt = effects.mail.send(&msg).await.unwrap();
        assert_eq!(receipt.provider_message_id, "bp-mail-000001");

        let snap = effects.mail.snapshot();
        for expected in [
            "https://borealpantry.example/claim/gc-tok-98765",
            "https://borealpantry.example/claim/gc-tok-a",
            "https://borealpantry.example/claim/gc-tok-b",
            "https://borealpantry.example/claim/gc-tok-html",
            "https://borealpantry.example/claim/gc-tok-img",
            "manual-secret-token-42",
        ] {
            assert!(
                snap.recorded_secret_substrings
                    .contains(&expected.to_owned()),
                "missing {expected} in {:?}",
                snap.recorded_secret_substrings
            );
        }
        assert!(
            !snap
                .recorded_secret_substrings
                .iter()
                .any(|s| s == "https://" || s == "https://." || s.contains("\">")),
            "unexpected corrupted URL in {:?}",
            snap.recorded_secret_substrings
        );
    }

    #[tokio::test]
    async fn analytics_sink_records_only_dispatched_events_and_counters_snapshot() {
        let mut effects = Effects::new(utc_ms(2024, 11, 3, 6, 0, 0));
        let event = AnalyticsEvent {
            event_id: "evt-100".to_owned(),
            kind: AnalyticsEventKind::Purchase,
            occurred_at_ms: effects.now_ms(),
            path: "/orders/bp-100".to_owned(),
            currency: Some("CAD".to_owned()),
            currency_scale: Some(2),
            value_minor: Some(4299),
            items: vec![AnalyticsItem {
                item_id: "maple-syrup-500ml".to_owned(),
                name: None,
                quantity: 1,
                unit_price_minor: 4299,
            }],
        };

        let denied =
            dispatch_analytics_event(&event, &AnalyticsConsent::Denied, &mut effects.analytics)
                .unwrap();
        assert!(!denied);

        let allowed = dispatch_analytics_event(
            &event,
            &AnalyticsConsent::Granted {
                latest_record: None,
                expected_email: None,
            },
            &mut effects.analytics,
        )
        .unwrap();
        assert!(allowed);

        assert_eq!(
            effects.analytics.snapshot(),
            vec!["purchase:evt-100:/orders/bp-100".to_owned()]
        );
        assert_eq!(effects.counters(), (0, 0, 1));
        assert_eq!(effects.reset_counters_snapshot(), (0, 0, 1));
        // Non-destructive snapshot leaves counters intact.
        assert_eq!(effects.counters(), (0, 0, 1));
    }
}
