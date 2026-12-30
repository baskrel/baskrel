//! Optional transactional mail enqueue for gift-card claim links using `RedactedAudit`.

use std::fmt;

use baskrel_mail::{ClaimTokenLink, MailCategory, OutboundMessage, Sensitivity};
use baskrel_mail_postgres::{EnqueueReceipt, enqueue};

use crate::{Error, Tx};

/// Transactional delivery request for a gift-card claim link.
///
/// Intentionally carries a validated [`ClaimTokenLink`] rather than any plaintext bearer code.
#[derive(Clone, Eq, PartialEq)]
pub struct GiftCardDeliveryRequest {
    pub idempotency_key: String,
    pub event_key: String,
    pub from_email: String,
    pub to_email: String,
    pub subject: String,
    pub claim_link: ClaimTokenLink,
    pub amount_minor: i64,
    pub currency: [u8; 3],
    pub currency_scale: u8,
    pub expires_at: Option<i64>,
    pub message_note: Option<String>,
}

impl fmt::Debug for GiftCardDeliveryRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GiftCardDeliveryRequest")
            .field("idempotency_key", &"<redacted>")
            .field("event_key", &self.event_key)
            .field("has_from_email", &!self.from_email.is_empty())
            .field("to_email", &"<redacted>")
            .field("subject_len", &self.subject.len())
            .field("claim_link", &self.claim_link)
            .field("amount_minor", &self.amount_minor)
            .field("currency", &self.currency)
            .field("currency_scale", &self.currency_scale)
            .field("expires_at", &self.expires_at)
            .field("has_message_note", &self.message_note.is_some())
            .finish()
    }
}

fn map_mail_error(err: baskrel_mail_postgres::Error) -> Error {
    match err {
        baskrel_mail_postgres::Error::Database(sql_err) => Error::Storage(sql_err),
        baskrel_mail_postgres::Error::Conflict => Error::Conflict,
        _ => Error::Invalid,
    }
}

fn format_amount(amount_minor: i64, currency_scale: u8, currency: &str) -> Result<String, Error> {
    if currency_scale > 4 {
        return Err(Error::Invalid);
    }
    if currency_scale == 0 {
        return Ok(format!("{amount_minor} {currency}"));
    }
    let divisor = 10_i64
        .checked_pow(u32::from(currency_scale))
        .ok_or(Error::Invalid)?;
    let major = amount_minor / divisor;
    let minor = amount_minor % divisor;
    let width = usize::from(currency_scale);
    Ok(format!("{major}.{minor:0width$} {currency}"))
}

fn build_text_body(req: &GiftCardDeliveryRequest, currency: &str) -> Result<String, Error> {
    let formatted_amount = format_amount(req.amount_minor, req.currency_scale, currency)?;
    let mut body = format!("You have received a gift card.\n\nAmount: {formatted_amount}\n");
    if let Some(expires_at) = req.expires_at {
        body.push_str(&format!("Expires at (UTC epoch seconds): {expires_at}\n"));
    }
    if let Some(note) = req.message_note.as_deref()
        && !note.trim().is_empty()
    {
        body.push('\n');
        body.push_str(note);
        body.push('\n');
    }
    body.push_str(&format!(
        "\nClaim your gift card: {}\n",
        req.claim_link.as_str()
    ));
    Ok(body)
}

/// Enqueue a transactional, `RedactedAudit` gift-card claim-link email inside `tx`.
///
/// The claim URL is placed solely in the transient text body (never in the subject or
/// durable audit preview) and is scrubbed by `baskrel_mail_postgres::worker::process_outbox`
/// upon terminal delivery.
pub async fn enqueue_gift_card_delivery(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    req: &GiftCardDeliveryRequest,
) -> Result<EnqueueReceipt, Error> {
    if req.amount_minor <= 0
        || req.currency_scale > 4
        || !req.currency.iter().all(u8::is_ascii_uppercase)
        || req.expires_at.is_some_and(|ts| ts <= 0)
    {
        return Err(Error::Invalid);
    }
    let currency = std::str::from_utf8(&req.currency).map_err(|_| Error::Invalid)?;
    let text_body = build_text_body(req, currency)?;
    let message = OutboundMessage {
        idempotency_key: req.idempotency_key.clone(),
        event_key: req.event_key.clone(),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::RedactedAudit,
        from_email: req.from_email.clone(),
        to_email: req.to_email.clone(),
        reply_to: None,
        consent_subject: None,
        subject: req.subject.clone(),
        text_body,
        html_body: None,
        unsubscribe_url: None,
        attachments: Vec::new(),
    };
    enqueue(tx, store, now_ms, &message)
        .await
        .map_err(map_mail_error)
}
