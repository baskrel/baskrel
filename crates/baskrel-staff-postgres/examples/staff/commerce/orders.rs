use super::*;

// Never interpolate untrusted prose into a confirmation prompt.
pub(super) fn selector(args: &Arguments) -> Result<String, Error> {
    let id = args.text("id").map_err(|_| Error::Invalid)?;
    if !id.is_empty() {
        let id = id.parse::<u64>().map_err(|_| Error::Invalid)?;
        return Ok(format!("order ID {id}"));
    }
    let number = args.text("number").map_err(|_| Error::Invalid)?;
    Ok(if number.is_empty() {
        "assigned orders".into()
    } else if number.bytes().all(|b| b.is_ascii_digit()) {
        format!("order number {number}")
    } else {
        format!("order number (UTF-8 hex) {:02x?}", number.as_bytes())
    })
}

pub(super) struct Sale<'a> {
    pub scope: &'a CommerceScope,
    pub context: Context<'a>,
    pub binding: Binding,
    pub payment: Option<u64>,
}
impl Sale<'_> {
    pub(super) async fn load(
        self,
        tx: &mut Tx<'_>,
        name: &str,
        args: &Arguments,
        original: Option<&Command>,
    ) -> Result<(OrderSnapshot, OrderCommand), Error> {
        let tool = orders::tools()
            .into_iter()
            .find(|t| t.name == name)
            .ok_or(Error::Missing)?;
        let actor = self.context.scope.actor;
        let grants = self.context.grants;
        let command_id = self.binding.command_id;
        let snapshot = match tool.permission {
            CancelCommitted => {
                let (order_id, claim, locations) =
                    self.scope.reservation.as_ref().ok_or(Error::Missing)?;
                let review = cancellation::Review {
                    order_id: *order_id,
                    claim,
                    locations,
                    command_id,
                    currency: CAD,
                };
                cancellation::load(tx, self.context, review, name, args).await
            }
            Refund => {
                let tender = self.scope.tender.as_ref().ok_or(Error::Missing)?;
                let review = payments::Review {
                    command_id,
                    order_id: tender.order_id,
                    payment_id: self.payment.ok_or(Error::Missing)?,
                    currency: CAD,
                    tender: tender.alias.clone(),
                    instrument: tender.instrument,
                    route: payments::Route::Refund {
                        capture_id: tender.capture_id,
                        account: Some(tender.account.clone()),
                    },
                };
                payments::load(tx, self.context, review, name, args, self.binding.now_ms).await
            }
            _ => {
                let context = read::Context {
                    scope: self.context.scope,
                    grants,
                    currency: CAD,
                    key: self.context.key,
                    progress: None,
                };
                match original {
                    Some(c) => read::reload(tx, context, name, args, &c.terms).await,
                    None => read::load(tx, context, name, args).await,
                }
            }
        }
        .map_err(|_| Error::Missing)?;
        let command = checked(tool, &snapshot, args, actor, grants)?;
        Ok((snapshot, command))
    }
}

impl Snapshot {
    pub(super) async fn apply_order(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        store: &mut Store<'_>,
        s: &OrderSnapshot,
        cmd: &OrderCommand,
    ) -> Result<Output<Grant>, ToolError> {
        let context = Context {
            scope: OrderScope {
                actor,
                allowed_ids: &self.order_ids,
            },
            key: store.key,
            grants: &self.grants,
            at_ms: self.command.at_ms,
        };
        match cmd {
            OrderCommand::Cancel(_) => cancellation::apply(tx, s, context, cmd.clone())
                .await
                .map(|fields| project(fields, Grant::Orders))
                .map_err(|_| ToolError::Unavailable),
            OrderCommand::Payment(_) => {
                let id = payments::apply(tx, s, context, cmd.clone(), self.now_ms)
                    .await
                    .map_err(|_| ToolError::Unavailable)?
                    .ok_or(ToolError::Unavailable)?;
                if Some(id) != self.command.payment {
                    return Err(ToolError::Unavailable);
                }
                store.refund = Some(id);
                Ok(Output::new())
            }
            _ => Err(ToolError::Unavailable),
        }
    }
}

// Match the accepted revision and action after private inputs expire.
// The payment attempt's later resolution is a separate revision.
pub(super) fn receipt_binding(
    key: &[u8; 32],
    id: u64,
    grant: Grant,
    args: &Arguments,
) -> Result<Option<[u8; 32]>, Error> {
    let field = |name| args.text(name).map_err(|_| Error::Invalid);
    let number = |name| field(name)?.parse::<i64>().map_err(|_| Error::Invalid);
    let (kind, label, amount) = match grant {
        Grant::Orders(CancelCommitted) => {
            let reason = match field("reason")? {
                "customer_request" => "customer",
                "out_of_stock" => "missing",
                "correction" => "correction",
                _ => return Err(Error::Invalid),
            };
            ("cancel", reason, number("stock_revision")?)
        }
        Grant::Orders(Refund) => (
            "request_refund",
            field("currency")?,
            number("amount_minor")?,
        ),
        _ => return Ok(None),
    };
    let revision = number("revision")?.checked_add(1).ok_or(Error::Invalid)?;
    mac(key, (id, (revision, kind, label, amount))).map(Some)
}

impl Command {
    // The original proposal is gone after execution. Match the authenticated
    // command and its paired records, never a newly prepared operation.
    pub(super) async fn order_receipt(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        scope: &CommerceScope,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        let id = i64::try_from(self.target)?;
        OrderScope {
            actor,
            allowed_ids: &scope.orders,
        }
        .lock_ordinary(tx, id)
        .await
        .map_err(|_| Error::Missing)?;
        let matched: Option<(i64, String, String, i64)> = if let Some(payment) = self.payment {
            let tender = scope.tender.as_ref().ok_or(Error::Missing)?;
            sqlx::query_as("SELECT a.requested_revision,r.kind,a.currency,a.amount_minor
                FROM baskrel_orders.revisions r
                JOIN baskrel_payments.attempts a ON a.order_id=r.order_id AND a.requested_revision=r.revision
                WHERE r.order_id=$1 AND r.command_id=$2 AND r.actor=$3
                AND a.payment_id=$4::text::numeric AND a.capture_id=$5::text::numeric AND a.account=$6")
                .bind(id).bind(i64::try_from(self.id)?).bind(i64::try_from(actor.person)?)
                .bind(payment.to_string()).bind(tender.capture_id.to_string()).bind(&tender.account)
                .fetch_optional(&mut **tx).await?
        } else {
            let (_, claim, _) = scope.reservation.as_ref().ok_or(Error::Missing)?;
            sqlx::query_as(
                "SELECT r.revision,r.kind,r.reason,c.stock_revision
                FROM baskrel_orders.revisions r
                JOIN baskrel_orders.cancellations c USING(order_id,revision)
                WHERE r.order_id=$1 AND r.command_id=$2 AND r.actor=$3 AND c.request_key=$4",
            )
            .bind(id)
            .bind(i64::try_from(self.id)?)
            .bind(i64::try_from(actor.person)?)
            .bind(claim)
            .fetch_optional(&mut **tx)
            .await?
        };
        let recorded = matched.ok_or(Error::Conflict)?;
        if self.receipt != Some(mac(key, (self.id, recorded))?) {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(in super::super) async fn provider_pending(&self, tx: &mut Tx<'_>) -> Result<bool, Error> {
        let Some(id) = self.payment else {
            return Ok(false);
        };
        Ok(sqlx::query_scalar(
            "SELECT resolved_revision IS NULL FROM baskrel_payments.attempts
             WHERE order_id=$1 AND payment_id=$2::text::numeric",
        )
        .bind(i64::try_from(self.target)?)
        .bind(id.to_string())
        .fetch_one(&mut **tx)
        .await?)
    }
}
