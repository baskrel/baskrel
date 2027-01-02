# Authorize a payment and capture the final total

Use a separate authorization when the final amount depends on what staff can pack. A store might authorize $100.00, then capture $85.00 after a shortage. The sample pickup checkout simulates an order without payment. This workflow requires a provider integration, `baskrel-payments-postgres` and the `payments` feature of `baskrel-orders-postgres`.

## Request a staff payment

Ask for the current balance and the original payment history separately. All [staff payment writes](../../reference/operations/staff-tools.md#orders-and-payments) require `ReadOrder`, `ReadBalance`, `ReadPaymentHistory`, the action grant and a separate passkey. Verify the order, amount, currency, destination account and tender in the trusted review. Never supply card data in chat.

1. Preview `payments.authorize` for a hold. After approval wait for the verified result.
2. Preview `payments.capture` with the exact authorization ID and final amount. Use an empty authorization ID only for an intentional direct charge.
3. Use `payments.record_manual` only for independently verified money already received. Supply the transfer or cheque `reference`, or empty text. The review shows `reference_used_before` when this store already saved the same reference. It never calls a provider.

Only a fresh commit may start the provider request. Check history after a local receipt. If uncertain, [recover the original attempt](payment-recovery.md).

## Prepare the payment method

Choose a [permitted method](company-methods.md) for the buyer’s current company tier and account standing. Keep provider credentials and payment details inside the store’s trusted payment flow. The application supplies a gateway implementing `PaymentGateway` and handles network requests outside database transactions. The [Moneris adapter](moneris.md) includes Canadian gateway and hosted tokenization support.

Assign a stable account key scoped to provider, merchant and environment. Keep test and live accounts distinct. Use a provider order ID the gateway can look up later.

## Assign the identifiers

For a pickup order with $100.00 due, keep the following example values together in the store's payment history. Generate fresh IDs in your application.

| Field | Example | Where it goes |
| --- | --- | --- |
| Order ID | `701` | Order transaction and support lookup |
| Account | `sandbox-shop-ca` | Gateway, authorization and every linked attempt |
| Provider order ID | `pickup-701-a` | Authorization request and subsequent status inquiries |
| Authorization operation ID | `8101` | Authorization request, gateway attempt ID and approved authorization |
| Authorized amount | `10_000` cents | Request and verified receipt |
| Provider authorization reference | `pickup-701-a:AUTH1` | Original order and transaction number returned by the gateway |

## Record the authorization

1. Load the accepted open order and obtain approval for the amount. Use `request_authorize` in the order transaction with a fresh operation ID, account, amount, provider order ID, trusted request time and expiry in milliseconds.
2. Check the result of `baskrel_orders_postgres::request_authorize`. The function snapshots the current order gross and revision. Commit before dispatch. Only `Ok(true)` followed by a confirmed commit permits the first gateway call. An identical replay returns `Ok(false)`. A competing pending request on this order and account or a changed snapshot on retry can return a conflict. Recover the original operation.
3. Send `AuthorizeRequest` through `PaymentGateway::authorize` with attempt ID `8101`, the same account, provider order ID, amount and the temporary token. Verify the outcome. In a new transaction call `baskrel_payments_postgres::resolve_authorize` with the operation ID, currency code, currency marker and final evidence. An approval must have occurred before expiry. Commit the result.
4. An approval returns `Some(authorization)`. A verified decline returns `None`. For an uncertain result, leave the operation pending and [investigate it](payment-recovery.md#recover-an-authorization-or-void). After approval, use `load_authorization` to verify that authorization `8101` is open. The order still shows $100.00 due.

The following code compiles against the adapters. It is not a complete program. You supply the connection, the gateway, the clock and the IDs.

```rust
use baskrel_orders::payments::{Attempt, Outcome, Payment, Kind, Resolution};
use baskrel_orders::{Action, Stamp};
use baskrel_orders_postgres::{
    Command, Currency, Error, apply, load, reconcile, request_authorize,
    request_capture_from_authorization,
};
use baskrel_payments::OverCapturePolicy;
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayOutcome, PaymentGateway,
};
use baskrel_payments_postgres::{load_authorization, resolve_authorize};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::PgConnection;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cad;
impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

const ORDER: i64 = 701;
const ACCOUNT: &str = "sandbox-shop-ca";

/// Hold $100.00 on the buyer's card.
async fn hold<G: PaymentGateway<Cad>>(
    db: &mut PgConnection,
    gateway: &G,
    token: String,
    now_ms: i64,
) -> Result<(), String> {
    let amount = Money::from_minor(10_000, Cad);
    let fresh = transaction(db, async |tx| {
        let expires_ms = now_ms + 6 * 24 * 3_600_000; // your provider's limit
        request_authorize::<Cad, i64>(
            tx, ORDER, Cad, 8101, ACCOUNT, amount, "pickup-701-a", now_ms, expires_ms,
        )
        .await
    })
    .await
    .map_err(|e| format!("{e:?}"))?;
    if !fresh {
        return Err("already requested: look it up, do not send again".into());
    }

    let outcome = gateway
        .authorize(AuthorizeRequest {
            attempt_id: 8101,
            account: ACCOUNT.into(),
            provider_order_id: "pickup-701-a".into(),
            amount,
            token,
        })
        .await
        .map_err(|e| e.to_string())?; // still pending
    if outcome == GatewayOutcome::Uncertain {
        return Err("still pending: recover it".into());
    }

    transaction(db, async |tx| {
        resolve_authorize(tx, 8101, "CAD", Cad, &outcome).await
    })
    .await
    .map_err(|e| format!("{e:?}"))?;
    Ok(())
}
```

`resolve_authorize` returns `Ok(None)` for a decline, and `Ok(Some(authorization))` for an approval. The function above ignores which one it got, so load the authorization before you pack. To enable the order functions, turn on the `payments` feature of `baskrel-orders-postgres`.

## Capture after packing

Apply any approved [order edits](edits.md) first. For $85.00 due, create an `Action::RequestCapture` for 8,500 cents with a fresh payment ID. Supply the current expected order revision, command ID, actor, authorization ID and explicit `OverCapturePolicy` to `request_capture_from_authorization`.

1. Construct an `Attempt` with ID `8102`, account `sandbox-shop-ca` and 8,500 cents. Pass authorization ID `8101` and `OverCapturePolicy::none()` for this order. If the command returns `Stale`, reload the order and confirm the amount again.
2. Check `Receipt.replayed` and commit. Dispatch only for a fresh, committed request. An identical replay verifies the link to the original authorization.
3. Send a `CaptureRequest` with attempt ID `8102`, the same account and amount, and the authorization reference `pickup-701-a:AUTH1`. Look for a distinct transaction number on approval, for example `CAP1`.
4. Match the [final evidence](../../reference/selling/payment-states.md#final-evidence) to the pending attempt. In a new transaction use `reconcile` with a fresh order command ID and commit. Reload the order and authorization.

```rust
/// Collect $85.00 of the hold after packing.
/// Save `approved_revision` with the approval and pass the same value on a retry.
async fn capture<G: PaymentGateway<Cad>>(
    db: &mut PgConnection,
    gateway: &G,
    approved_revision: usize, // the history length staff reviewed
    clock: impl Fn() -> i64, // trusted time in milliseconds
) -> Result<(), String> {
    let attempt = Attempt {
        id: 8102,
        account: ACCOUNT.into(),
        amount: Money::from_minor(8_500, Cad),
    };
    let stamp = Stamp { actor: 11, at_ms: clock() };
    let (fresh, authorization) = transaction(db, async |tx| {
        let command = Command::<Cad, i64> {
            id: 21,
            expected: approved_revision,
            stamp,
            action: Action::RequestCapture(attempt.clone()),
        };
        let receipt = request_capture_from_authorization(
            tx, ORDER, Cad, 8101, OverCapturePolicy::none(), command,
        )
        .await?;
        let authorization = load_authorization(tx, 8101, "CAD", Cad)
            .await
            .map_err(Error::Payment)?;
        Ok::<_, Error>((!receipt.replayed, authorization))
    })
    .await
    .map_err(|e| format!("{e:?}"))?;
    if !fresh {
        return Err("already requested: recover it".into());
    }

    let outcome = gateway
        .capture(CaptureRequest {
            attempt_id: attempt.id,
            account: ACCOUNT.into(),
            authorization: authorization.provider_ref,
            amount: attempt.amount,
        })
        .await
        .map_err(|e| e.to_string())?;
    let (outcome, occurred_ms) = match outcome {
        GatewayOutcome::Approved { provider_ref, occurred_ms } => {
            let reference = provider_ref.encode();
            (Outcome::Captured { reference }, occurred_ms)
        }
        GatewayOutcome::Declined { occurred_ms, .. } => (Outcome::Declined, occurred_ms),
        GatewayOutcome::Uncertain => return Err("still pending: recover it".into()),
    };

    let result = Resolution { attempt, outcome, occurred_ms };
    transaction(db, async |tx| {
        // Lock the order first, so the stamp is not older than its latest change.
        load::<Cad, i64>(tx, ORDER, Cad).await?;
        let stamp = Stamp { actor: 11, at_ms: clock() };
        reconcile::<Cad, i64>(tx, ORDER, 22, stamp, result).await
    })
    .await
    .map_err(|e: Error| format!("{e:?}"))?;
    Ok(())
}
```

The function returns `Ok(())` for a recorded decline too, so reload the order. After an approval, expect `order.balance()` to be `Settled`, net captured to be $85.00 and authorization `8101` to be `Captured`. The unused $15.00 creates no order credit. A second capture against this authorization will fail. If packing stops before any capture, [void the unused hold](voids.md).

`PaymentGateway` has no one-step sale: its `capture` always needs an authorization. If your provider integration sells in one step through its own call, record `RequestCapture` through `apply` instead. Arrange a separate status lookup for direct captures. The generic worker cannot infer a provider reference for them. Use sequential attempts for split tenders. Check [capture limits and states](../../reference/selling/payment-states.md) before requesting more than the original authorization.

## Take a bank transfer or cheque

A bank transfer, a cheque or cash on delivery involves no gateway. The store defines each method, checkout saves the buyer’s choice, and staff record the money when it arrives. The order stays open with a balance due until then. A saved method is never proof of payment.

Enable the `payments` feature of `baskrel-orders-postgres`. Run its migrations through `0028_grouped_returns.sql` and all `baskrel-payments-postgres` migrations. Roles that retry order acceptance or additions need SELECT on `baskrel_orders.purchase_labels` even without labels. Grant INSERT to roles that save labels. All acceptance retries need SELECT on `baskrel_orders.buyer_assignments` and `baskrel_orders.grouped_sales`, including for ordinary and guest purchases. Reductions, replacements and returns need SELECT on `baskrel_orders.grouped_lines` even for ordinary orders. For [grouped credits](grouped-returns.md), replay also needs SELECT on `grouped_sales`, `grouped_lines` and `grouped_returns`.

Roles that list orders or run the unpaid-order check need SELECT on `baskrel_orders.offline_methods`. A role that saves the choice also needs INSERT and UPDATE, and DELETE to clear it. A role that records references needs SELECT and INSERT on `baskrel_orders.payment_references`, and SELECT on `baskrel_payments.events` and `baskrel_payments.attempts`.

### Offer the method and save the choice

```rust
use baskrel_orders::Stamp;
use baskrel_orders_postgres::{Error, choose_offline_method};
use baskrel_payments::offline::OfflineMethod;
use sqlx::{Postgres, Transaction};

/// Cheques only for pickup, shipping service 30.
fn cheque() -> Result<OfflineMethod, baskrel_payments::Error> {
    OfflineMethod::new(
        "cheque",
        "Cheque",
        "Bring a cheque for the full amount when you collect your order.",
        Some([30].into()),
    )
}

/// Call in the transaction where `accept` returned true.
async fn save_choice(
    tx: &mut Transaction<'_, Postgres>,
    method: &OfflineMethod,
    service: Option<u64>,
    stamp: Stamp,
) -> Result<(), Error> {
    choose_offline_method(tx, 1, 702, method, service, stamp).await
}
```

1. Show only methods that pass both your [customer tier rules](company-methods.md) and `method.check(service)`, where `service` is the chosen [shipping service](shipping-rates.md) ID. Pass `None` for an order without delivery. A method defined with `None` services accepts any choice. Check the tier rule again before accepting the order.
2. Save the choice only when `accept` returns `true`. A retry then cannot undo a later change by staff. A cheque chosen with courier service 10 returns `Error::Payment`, so roll back the order.
3. On the confirmation page and in the email, show `label()` and `instructions()`. Later, read the code with `load_offline_method` and find its definition. The order keeps only the code, so new bank details appear on every order. Core does not record the wording a buyer saw. Keep the definition of a method you stop offering while any order uses it.

Staff can call `choose_offline_method` for an order they created, or to change the method while the order is open. If the buyer will pay by card instead, call `clear_offline_method`. Check staff access first.

The [unpaid-order timeout](cancellations.md#cancel-unpaid-orders-after-a-timeout) skips an order with an offline method, so staff must cancel it if the money never comes. The stock hold still ends at its own expiry. Choose one that covers the usual wait.

### Find orders waiting for the money

**Which orders are waiting for a bank transfer?** Call `list_orders` with `offline_method: Some("bank_transfer".into())`, `balance: Some(BalanceFilter::Due)` and `status: Some(OrderStatus::Open)`. Staff can ask `orders.list` with the same three filters.

### Record the receipt

When the money has actually arrived, record it with `Action::Payment`, then attach its reference in the same transaction.

```rust
use baskrel_orders_postgres::record_payment_reference;

/// Record money that has already arrived, such as a bank transfer.
/// `reviewed_revision` is the history length staff saw. Reuse it on a retry.
async fn record_transfer(
    db: &mut PgConnection,
    reviewed_revision: usize,
    now_ms: i64,
) -> Result<(), Error> {
    transaction(db, async |tx| {
        let payment = Payment {
            id: 9001,
            kind: Kind::Capture,
            amount: Money::from_minor(3_990, Cad),
        };
        let command = Command::<Cad, i64> {
            id: 31,
            expected: reviewed_revision,
            stamp: Stamp { actor: 11, at_ms: now_ms },
            action: Action::Payment(payment),
        };
        apply(tx, 702, Cad, command).await?;
        record_payment_reference(tx, 702, 9001, "TRF-88").await?;
        Ok(())
    })
    .await
}
```

The payment ID must be unused in the whole database, including by other stores that share it. The reference is 1–64 bytes without control characters or surrounding spaces. The literal `[redacted]` is reserved for erasure and returns `Invalid`. Never put bank account details in it. Skip the call if there is no reference. An exact retry returns `false`. A different reference for the same payment returns `Conflict`, and so does a retry after erasure. Read saved references with `list_payment_references`.

Call `payment_reference_used` first and warn staff if it returns `true`. Core does not refuse a repeat, because one transfer can pay several orders and two buyers can have the same cheque number. The check compares exact text and cannot find a reference that erasure has redacted. Customer data [export, erasure and retention sweeps](../operations/profile-retention.md#export-erase-and-retain-personal-data-across-adapters) cover references.

Never use `Action::Payment` to record a card charge that a gateway request is still waiting on. Core refuses it with `Error::Order(baskrel_orders::Error::State)`.

## Handle a refusal or timeout

A verified decline and a timeout require different next steps. For a decline, reload the order and obtain fresh approval before using a new payment identity. For an ambiguous result, [recover the original attempt](payment-recovery.md). Never mark an order paid on a browser redirect alone.

See [how payments work](../../explanation/payments.md) to choose a flow, or [write a gateway adapter](gateway.md) for your provider.

The [offline payment tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/offline.rs) follow a transfer from checkout to a settled order. Run the [capture bounds](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments/tests/authorization.rs) and [durable authorization tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-postgres/tests/authorizations.rs) from Core.

```sh
cargo +stable test --locked -p baskrel-payments --test authorization
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres --test authorizations
```
