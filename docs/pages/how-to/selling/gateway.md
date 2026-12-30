# Write a payment gateway adapter

Connect a provider that Baskrel does not ship an adapter for. An adapter translates the five calls of `PaymentGateway` into the provider's API and translates the answers back. The [Moneris adapter](moneris.md) is a full example. You need stable Rust and your provider's API documentation.

## Know the five calls

The [trait](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments/src/gateway.rs) is generic over your currency type.

| Call | Meaning | Request carries |
| --- | --- | --- |
| `authorize` | Hold funds against a temporary card token | Attempt ID, account, your provider order ID, amount, token |
| `capture` | Collect from a hold | Attempt ID, account, authorization reference, amount |
| `void` | Release a hold | Attempt ID, account, authorization reference |
| `refund` | Return collected money | Attempt ID, account, capture reference, amount |
| `inquire_status` | Ask what happened to an earlier attempt | Operation, attempt ID, account, order ID, parent transaction, amount, token |

All five are required. There are no capability flags and no one-step sale.

## Follow these rules

- Refuse a request for another account or currency before sending anything.
- Use the attempt ID as the provider's idempotency key, if it has one. Never retry a payment call on your own.
- Answer `Approved` only for a verified answer to this request. Build the reference with `ProviderReference::new`. Colons, spaces, control characters and `null` are refused.
- Give a capture, void or refund its own transaction number. Do not echo the parent's number.
- Put the provider's time, in milliseconds, in `occurred_ms`.
- Answer `Declined` only for a final refusal.
- Answer `Uncertain` when you cannot tell. From `inquire_status`, answer `PendingOrUnknown`.
- Return `GatewayError::InvalidRequest`, `Transport` or `Protocol` for a bad request, a network failure or a bad reply. A transport failure after sending does not mean the payment failed.
- Keep tokens, credentials and raw replies out of logs. The request types hide the token when printed.

Core calls the gateway outside database transactions. Your adapter must not assume it runs inside one.

## Start with a pretend provider

This adapter keeps its answers in memory. It shows the shape of the trait and lets you test your order code. Add `baskrel-payments`, `baskrel-values` and `tokio` with the `macros` and `rt-multi-thread` features.

```rust
use std::collections::HashMap;
use std::sync::Mutex;

use baskrel_payments::ProviderReference;
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use baskrel_values::Money;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cad;

/// A pretend provider that remembers what it answered for each attempt.
struct Sandbox {
    account: String,
    results: Mutex<HashMap<u64, GatewayOutcome>>,
}

impl Sandbox {
    fn answer(
        &self,
        attempt_id: u64,
        account: &str,
        provider_order_id: &str,
    ) -> Result<GatewayOutcome, GatewayError> {
        if account != self.account {
            return Err(GatewayError::InvalidRequest);
        }
        let mut results = self.results.lock().unwrap();
        if let Some(prior) = results.get(&attempt_id) {
            return Ok(prior.clone());
        }
        let provider_ref =
            ProviderReference::new(provider_order_id, format!("T{attempt_id}"))
                .map_err(|_| GatewayError::InvalidRequest)?;
        let outcome = GatewayOutcome::Approved { provider_ref, occurred_ms: 1_000 };
        results.insert(attempt_id, outcome.clone());
        Ok(outcome)
    }
}

impl PaymentGateway<Cad> for Sandbox {
    async fn authorize(
        &self,
        r: AuthorizeRequest<Cad>,
    ) -> Result<GatewayOutcome, GatewayError> {
        self.answer(r.attempt_id, &r.account, &r.provider_order_id)
    }

    async fn capture(&self, r: CaptureRequest<Cad>) -> Result<GatewayOutcome, GatewayError> {
        self.answer(r.attempt_id, &r.account, &r.authorization.order_id)
    }

    async fn void(&self, r: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        self.answer(r.attempt_id, &r.account, &r.authorization.order_id)
    }

    async fn refund(&self, r: RefundRequest<Cad>) -> Result<GatewayOutcome, GatewayError> {
        self.answer(r.attempt_id, &r.account, &r.capture.order_id)
    }

    async fn inquire_status(
        &self,
        r: StatusInquiryRequest<Cad>,
    ) -> Result<StatusResult, GatewayError> {
        if r.account != self.account {
            return Err(GatewayError::InvalidRequest);
        }
        Ok(match self.results.lock().unwrap().get(&r.attempt_id) {
            Some(outcome) => StatusResult::Final(outcome.clone()),
            None => StatusResult::PendingOrUnknown,
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), GatewayError> {
    let gateway = Sandbox {
        account: "sandbox-shop-ca".into(),
        results: Mutex::new(HashMap::new()),
    };
    let request = AuthorizeRequest {
        attempt_id: 8101,
        account: "sandbox-shop-ca".into(),
        provider_order_id: "pickup-701-a".into(),
        amount: Money::from_minor(10_000, Cad),
        token: "demo-token".into(),
    };
    println!("{request:?}");

    let first = gateway.authorize(request.clone()).await?;
    let again = gateway.authorize(request).await?;
    println!("same answer twice: {}", first == again);

    let inquiry = |attempt_id| StatusInquiryRequest {
        attempt_id,
        account: "sandbox-shop-ca".into(),
        operation: GatewayOperation::Authorize,
        provider_order_id: "pickup-701-a".into(),
        parent_txn_number: None,
        amount: Some(Money::from_minor(10_000, Cad)),
        token: None,
    };
    println!("never sent: {:?}", gateway.inquire_status(inquiry(9999)).await?);
    Ok(())
}
```

```text
AuthorizeRequest { attempt_id: 8101, account: "sandbox-shop-ca", provider_order_id: "pickup-701-a", amount: Money { minor: 10000, currency: Cad }, token: "<redacted>" }
same answer twice: true
never sent: PendingOrUnknown
```

The pretend provider approves everything. A real one reads the account, sends the request over HTTPS and checks that the reply matches the amount and order ID. Split the request building from the HTTP client, as Moneris does with `HttpExchange`, so you can test with recorded replies.

## Prove it before real money

Test each case against the provider's sandbox.

| Case | Expected |
| --- | --- |
| Approval | `Approved` with a new reference |
| Decline | `Declined` |
| Connection lost after sending | `Uncertain` or a transport error, then `inquire_status` finds the result or returns `PendingOrUnknown`. Keep the attempt pending until you know. |
| Inquiry about a request never sent | `PendingOrUnknown` |
| Wrong account or currency | `InvalidRequest`, and nothing is sent |
| Same amount refunded twice after a decline | The provider can tell the two apart, or staff review it |

Then follow the [authorize and capture steps](payments.md) and [recover a timeout](payment-recovery.md).
