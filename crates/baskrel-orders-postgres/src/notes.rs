//! Append-only, audited notes attached to an order.
use crate::{Error, Tx, lock_order};
use baskrel_orders::{NoteVisibility, OrderNote, Stamp};
use sqlx::{Row, postgres::PgRow};

fn visibility_name(visibility: NoteVisibility) -> &'static str {
    match visibility {
        NoteVisibility::Internal => "internal",
        NoteVisibility::CustomerVisible => "customer_visible",
    }
}

fn decode_note(row: &PgRow) -> Result<OrderNote, Error> {
    let id = row
        .try_get::<&str, _>("note_id_text")?
        .parse()
        .map_err(|_| Error::Invalid)?;
    let visibility = match row.try_get::<&str, _>("visibility")? {
        "internal" => NoteVisibility::Internal,
        "customer_visible" => NoteVisibility::CustomerVisible,
        _ => return Err(Error::Invalid),
    };
    let actor = u64::try_from(row.try_get::<i64, _>("actor")?).map_err(|_| Error::Invalid)?;
    let at_ms = row.try_get::<i64, _>("recorded_ms")?;
    let body = row.try_get::<String, _>("body")?;
    OrderNote::new(id, visibility, Stamp { actor, at_ms }, body).map_err(|_| Error::Invalid)
}

pub async fn append_note(tx: &mut Tx<'_>, order_id: i64, note: &OrderNote) -> Result<bool, Error> {
    OrderNote::new(note.id, note.visibility, note.stamp, note.body.clone())?;
    let actor = i64::try_from(note.stamp.actor).map_err(|_| Error::Invalid)?;

    lock_order(tx, order_id).await?;

    let result = sqlx::query(
        "INSERT INTO baskrel_orders.notes
        (order_id, note_id, visibility, actor, recorded_ms, body)
        VALUES ($1, $2::text::numeric, $3, $4, $5, $6)
        ON CONFLICT (order_id, note_id) DO NOTHING",
    )
    .bind(order_id)
    .bind(note.id.to_string())
    .bind(visibility_name(note.visibility))
    .bind(actor)
    .bind(note.stamp.at_ms)
    .bind(&note.body)
    .execute(&mut **tx)
    .await?;

    if result.rows_affected() == 1 {
        return Ok(true);
    }

    let row = sqlx::query(
        "SELECT note_id::text AS note_id_text, visibility, actor, recorded_ms, body
        FROM baskrel_orders.notes
        WHERE order_id=$1 AND note_id=$2::text::numeric",
    )
    .bind(order_id)
    .bind(note.id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    let stored = decode_note(&row)?;
    if stored != *note {
        return Err(Error::Conflict);
    }
    Ok(false)
}

pub async fn list_notes(tx: &mut Tx<'_>, order_id: i64) -> Result<Vec<OrderNote>, Error> {
    let rows = sqlx::query(
        "SELECT note_id::text AS note_id_text, visibility, actor, recorded_ms, body
        FROM baskrel_orders.notes
        WHERE order_id=$1
        ORDER BY note_id",
    )
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_note).collect()
}

#[cfg(feature = "mcp")]
pub(crate) async fn page(
    tx: &mut Tx<'_>,
    order_id: i64,
    visibility: NoteVisibility,
    after: u64,
    limit: u32,
) -> Result<Vec<OrderNote>, Error> {
    let rows = sqlx::query(
        "SELECT note_id::text AS note_id_text, visibility, actor, recorded_ms, body
         FROM baskrel_orders.notes
         WHERE order_id=$1 AND visibility=$2 AND scrubbed_at_ms IS NULL
           AND note_id > $3::text::numeric
         ORDER BY note_id LIMIT $4",
    )
    .bind(order_id)
    .bind(visibility_name(visibility))
    .bind(after.to_string())
    .bind(i64::from(limit) + 1)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_note).collect()
}
