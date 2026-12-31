//! Per-store invoice dispatch trigger policy storage and status-gated enqueue.

use baskrel_mail::{InvoiceDispatchTrigger, OutboundMessage};
use sqlx::{Postgres, Transaction};

use crate::{EnqueueReceipt, Error, enqueue, non_negative_timestamp, positive_i64};

type Tx<'a> = Transaction<'a, Postgres>;

/// Store or replace a store's invoice dispatch trigger policy inside the caller's transaction.
pub async fn set_invoice_trigger(
    tx: &mut Tx<'_>,
    store: u64,
    actor: u64,
    now_ms: i64,
    trigger: &InvoiceDispatchTrigger,
) -> Result<(), Error> {
    let store_id = positive_i64(store)?;
    let actor_id = positive_i64(actor)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    trigger.validate()?;
    let json = serde_json::to_string(trigger).map_err(|_| Error::Invalid)?;

    sqlx::query(
        "INSERT INTO baskrel_mail.triggers (store, policy, updated_by, updated_at_ms)
         VALUES ($1, $2::text::jsonb, $3, $4)
         ON CONFLICT (store) DO UPDATE
         SET policy = EXCLUDED.policy,
             updated_by = EXCLUDED.updated_by,
             updated_at_ms = EXCLUDED.updated_at_ms",
    )
    .bind(store_id)
    .bind(json)
    .bind(actor_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Compare the reviewed policy atomically. `None` requires an absent row, even
/// though the effective default in that case is also `ManualOnly`.
pub async fn set_invoice_trigger_checked(
    tx: &mut Tx<'_>,
    store: u64,
    actor: u64,
    now_ms: i64,
    expected: Option<&InvoiceDispatchTrigger>,
    next: &InvoiceDispatchTrigger,
) -> Result<(), Error> {
    next.validate()?;
    let query = if let Some(previous) = expected {
        previous.validate()?;
        sqlx::query("UPDATE baskrel_mail.triggers SET policy=$2::text::jsonb, updated_by=$3, updated_at_ms=$4
                     WHERE store=$1 AND policy=$5::text::jsonb")
    } else {
        sqlx::query(
            "INSERT INTO baskrel_mail.triggers (store, policy, updated_by, updated_at_ms)
                     VALUES ($1,$2::text::jsonb,$3,$4) ON CONFLICT (store) DO NOTHING",
        )
    };
    let encode = |trigger| serde_json::to_string(trigger).map_err(|_| Error::Invalid);
    let mut query = query
        .bind(positive_i64(store)?)
        .bind(encode(next)?)
        .bind(positive_i64(actor)?)
        .bind(non_negative_timestamp(now_ms)?);
    if let Some(previous) = expected {
        query = query.bind(encode(previous)?);
    }
    if query.execute(&mut **tx).await?.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Load a store's invoice dispatch trigger policy, defaulting to `ManualOnly`.
pub async fn load_invoice_trigger(
    tx: &mut Tx<'_>,
    store: u64,
) -> Result<InvoiceDispatchTrigger, Error> {
    Ok(read_trigger(tx, store, false).await?.unwrap_or_default())
}

pub(crate) async fn read_trigger(
    tx: &mut Tx<'_>,
    store: u64,
    lock: bool,
) -> Result<Option<InvoiceDispatchTrigger>, Error> {
    let sql = if lock {
        "SELECT policy::text FROM baskrel_mail.triggers WHERE store=$1 FOR UPDATE"
    } else {
        "SELECT policy::text FROM baskrel_mail.triggers WHERE store=$1"
    };
    let json: Option<String> = sqlx::query_scalar(sql)
        .bind(positive_i64(store)?)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(raw) = json else {
        return Ok(None);
    };
    let trigger: InvoiceDispatchTrigger = serde_json::from_str(&raw).map_err(|_| Error::Invalid)?;
    trigger.validate()?;
    Ok(Some(trigger))
}

/// Conditionally enqueue an invoice email when the store's trigger matches `order_status`.
///
/// Triggered invoice emails must include at least one non-empty `application/pdf` attachment.
pub async fn enqueue_invoice_on_status(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    order_status: &str,
    message: &OutboundMessage,
) -> Result<Option<EnqueueReceipt>, Error> {
    let trigger = load_invoice_trigger(tx, store).await?;
    non_negative_timestamp(now_ms)?;
    if !trigger.should_dispatch_for_status(order_status) {
        return Ok(None);
    }
    let has_pdf = message.attachments.iter().any(|att| {
        att.content_type.eq_ignore_ascii_case("application/pdf") && !att.bytes.is_empty()
    });
    if !has_pdf {
        return Err(Error::Invalid);
    }
    enqueue(tx, store, now_ms, message).await.map(Some)
}
