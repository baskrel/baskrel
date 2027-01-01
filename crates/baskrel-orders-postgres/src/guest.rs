//! Private tracking for an online guest. Deliver only after commit; never log
//! destinations, secrets or request bodies. Pass a trusted millisecond clock.
use crate::{Error, OrderStatus, Tx, get_order_summary, summary::validate_positive_u64};
use sha2::{Digest, Sha256};
use std::num::NonZeroU16;

#[derive(Clone, Copy)]
pub struct Guest {
    pub store: u64,
    pub id: i64,
}

#[derive(Clone, Copy)]
pub struct Lifetime(pub NonZeroU16);

impl Default for Lifetime {
    fn default() -> Self {
        Self(NonZeroU16::new(30).unwrap())
    }
}

impl Lifetime {
    fn deadline(self, now: i64) -> Result<i64, Error> {
        now.checked_add(i64::from(self.0.get()) * 86_400_000)
            .ok_or(Error::Invalid)
    }
}

pub struct Delivery {
    destination: String,
    secret: String,
}

impl std::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

impl Delivery {
    fn new(destination: String) -> Result<Self, Error> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| Error::Invalid)?;
        Ok(Self {
            destination,
            secret: hex::encode(bytes),
        })
    }
    pub fn destination(&self) -> &str {
        &self.destination
    }
    pub fn secret(&self) -> &str {
        &self.secret
    }
}

#[derive(Debug, sqlx::FromRow)]
pub struct Item {
    pub name: Option<String>,
    pub variant: Option<String>,
    pub thousandths: i64,
    pub unit_price_minor: i64,
}

#[derive(Debug)]
pub struct Tracking {
    pub items: Vec<Item>,
    pub currency: String,
    pub gross_minor: i64,
    pub tax_minor: i64,
    pub captured_minor: i64,
    pub refunded_minor: i64,
    pub balance_minor: i64,
    pub pending_capture: bool,
    pub pending_refund: bool,
    pub status: OrderStatus,
    pub shipments: i64,
}

impl Guest {
    async fn lock_original_mailbox(self, tx: &mut Tx<'_>) -> Result<Option<String>, Error> {
        let locked = sqlx::query_scalar::<_, i64>(
            "SELECT order_id FROM baskrel_orders.orders
             WHERE order_id=$1 AND store_id=$2 AND channel='online' FOR UPDATE",
        )
        .bind(self.id)
        .bind(validate_positive_u64(self.store)?)
        .fetch_optional(&mut **tx)
        .await?;
        if locked.is_none() {
            return Ok(None);
        }
        Ok(sqlx::query_scalar(
            "SELECT email FROM baskrel_orders.order_contact_revisions r
             WHERE order_id=$1 AND revision=0 AND scrubbed_at_ms IS NULL
             AND NOT EXISTS (SELECT 1 FROM baskrel_orders.purchase_buyers WHERE order_id=r.order_id)")
            .bind(self.id).fetch_optional(&mut **tx).await?)
    }

    /// Call once in the checkout transaction, after recording the guest contact.
    pub async fn issue(
        self,
        tx: &mut Tx<'_>,
        lifetime: Lifetime,
        now: impl FnOnce() -> i64,
    ) -> Result<Option<Delivery>, Error> {
        let Some(destination) = self.lock_original_mailbox(tx).await? else {
            return Ok(None);
        };
        let link = Delivery::new(destination)?;
        let result = sqlx::query(
            "INSERT INTO baskrel_orders.guest_tracking(order_id,access_hash,expires_ms)
             VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
        )
        .bind(self.id)
        .bind(Sha256::digest(link.secret()).to_vec())
        .bind(lifetime.deadline(now())?)
        .execute(&mut **tx)
        .await?;
        Ok((result.rows_affected() == 1).then_some(link))
    }

    /// Send a 15-minute verification challenge to the original mailbox only.
    /// The caller must give the same public acknowledgement for every outcome.
    pub async fn challenge(
        self,
        tx: &mut Tx<'_>,
        email: &str,
        now: impl FnOnce() -> i64,
    ) -> Result<Option<Delivery>, Error> {
        let Some(destination) = self.lock_original_mailbox(tx).await? else {
            return Ok(None);
        };
        if !destination.eq_ignore_ascii_case(email.trim()) {
            return Ok(None);
        }
        let proof = Delivery::new(destination)?;
        let result = sqlx::query(
            "UPDATE baskrel_orders.guest_tracking SET proof_hash=$2,proof_expires_ms=$3
             WHERE order_id=$1 AND access_hash IS NOT NULL",
        )
        .bind(self.id)
        .bind(Sha256::digest(proof.secret()).to_vec())
        .bind(now().checked_add(900_000).ok_or(Error::Invalid)?)
        .execute(&mut **tx)
        .await?;
        Ok((result.rows_affected() == 1).then_some(proof))
    }

    /// Consume the latest proof once, invalidating the previous access link.
    pub async fn replace(
        self,
        tx: &mut Tx<'_>,
        proof: &str,
        lifetime: Lifetime,
        now: impl FnOnce() -> i64,
    ) -> Result<Option<Delivery>, Error> {
        let Some(destination) = self.lock_original_mailbox(tx).await? else {
            return Ok(None);
        };
        let now = now();
        let link = Delivery::new(destination)?;
        let result = sqlx::query(
            "UPDATE baskrel_orders.guest_tracking SET access_hash=$3,expires_ms=$4,
             proof_hash=NULL,proof_expires_ms=NULL
             WHERE order_id=$1 AND proof_hash=$2 AND proof_expires_ms>$5 AND access_hash IS NOT NULL")
            .bind(self.id).bind(Sha256::digest(proof).to_vec())
            .bind(Sha256::digest(link.secret()).to_vec()).bind(lifetime.deadline(now)?).bind(now)
            .execute(&mut **tx).await?;
        Ok((result.rows_affected() == 1).then_some(link))
    }

    /// Original merchandise and current financial and fulfilment progress.
    pub async fn track(
        self,
        tx: &mut Tx<'_>,
        secret: &str,
        now: impl FnOnce() -> i64,
    ) -> Result<Option<Tracking>, Error> {
        if secret.len() != 64 || self.lock_original_mailbox(tx).await?.is_none() {
            return Ok(None);
        }
        let expires:Option<i64> = sqlx::query_scalar(
            "SELECT expires_ms FROM baskrel_orders.guest_tracking WHERE order_id=$1 AND access_hash=$2")
            .bind(self.id).bind(Sha256::digest(secret).to_vec()).fetch_optional(&mut **tx).await?;
        if expires.is_none_or(|deadline| now() >= deadline) {
            return Ok(None);
        }
        let s = get_order_summary(tx, self.store, self.id)
            .await?
            .ok_or(Error::Invalid)?;
        let items = sqlx::query_as(
            "SELECT name,variant,thousandths,price AS unit_price_minor
             FROM baskrel_orders.quote_lines LEFT JOIN baskrel_orders.purchase_labels
             USING(order_id,revision,line_id) WHERE order_id=$1 AND revision=0
             AND thousandths IS NOT NULL ORDER BY line_index",
        )
        .bind(self.id)
        .fetch_all(&mut **tx)
        .await?;
        let shipments =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.shipments WHERE order_id=$1")
                .bind(self.id)
                .fetch_one(&mut **tx)
                .await?;
        Ok(Some(Tracking {
            items,
            currency: s.currency,
            gross_minor: s.gross_minor,
            tax_minor: s.tax_minor,
            captured_minor: s.captured_minor,
            refunded_minor: s.refunded_minor,
            balance_minor: s.balance_minor,
            pending_capture: s.has_pending_capture,
            pending_refund: s.has_pending_refund,
            status: s.status,
            shipments,
        }))
    }
}
