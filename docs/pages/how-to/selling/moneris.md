# Connect a Canadian Moneris payment adapter

Use `baskrel-payments-moneris` when your Rust store supplies an HTTP transport and a browser checkout. The crate constructs requests, validates receipts and implements `PaymentGateway`. It does not create a merchant account or send requests without the host’s transport. Keep the local pickup demo separate from provider testing.

## Prove the adapter offline first

From the Core root, use the bundled synthetic exchange.

```sh
cargo +stable test --locked -p baskrel-payments-moneris --test moneris
```

The [fixtures](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-moneris/tests/moneris.rs) check hosted tokenization, request formatting, response validation and the gateway interface. A 105-cent preauthorization is serialized as `1.05`. A mismatched gateway account must fail before the mock receives a request.

## Configure the store boundary

1. Select `Environment::Sandbox` for an isolated test account. Build `Credentials` at runtime with the store ID, API token, environment and the receipt time offset in minutes east of UTC. For UTC−05:00 use `-300`. Supply the appropriate offset for the receipt date.
2. Validate with `MonerisCodec::new`. It rejects blank credentials, control characters and offsets outside −840 to +840 minutes. Keep credentials, XML bodies and temporary tokens out of source, analytics, logs and support records.
3. Implement `HttpExchange::execute` in the store. Accept the codec’s byte request and return the status, headers and response bytes. Treat a transport interruption as uncertain after a possible dispatch.
4. Construct `MonerisGateway::new(codec, exchange, account, currency)` with the same opaque account and currency used by the order integration. Keep the sandbox and production identities distinct.

Use `Environment::gateway_url()` for the gateway and `hosted_tokenization_origin()` for the browser message check. The sandbox host is `esqa.moneris.com` and the production host is `www3.moneris.com`. The codec posts XML to `/gateway2/servlet/MpgRequest`. Keep the transport from automatically retrying a payment POST after a disconnect.

## Obtain a temporary payment token

Use `HostedTokenizationConfig::new` and `hosted_tokenization_url` with the selected environment and profile. Display the provider frame on the store’s trusted checkout page. Check the message source against the expected frame. Use the actual event origin and the environment’s `hosted_tokenization_origin()` as the two origin arguments to `parse_tokenization_message`.

The profile accepts 1 to 64 ASCII letters, digits, hyphens or underscores and rejects `null` in any letter case. `pmmsg` starts enabled. Set `enable_exp`, `enable_cvd` and `display_labels` as required by the profile. All three start disabled. Use the URL builder to encode any `css_params`, such as `css_body` with `background:#fff`.

Pass the JSON payload unchanged. A synthetic success message looks like this.

```json
{"responseCode":["001"],"errorMessage":"","dataKey":"ot-demo_701"}
```

The parser accepts the single string `"001"` or a one-element array containing that string. It rejects payloads over 4,096 bytes, duplicate keys and nonempty error messages. A temporary token starts with `ot-`, has a nonempty suffix of ASCII letters, digits, hyphens or underscores and fits in 128 bytes total.

Reject a mismatched origin, error response or malformed message. The expected origin comes from trusted configuration. A valid temporary token enables an authorization request. It provides no evidence that money moved.

## Put the pieces together

This program uses fictional values and sends nothing. It builds the frame address, reads a sample browser message, builds a preauthorization request and creates the gateway. Add `baskrel-payments`, `baskrel-payments-moneris` and `http = "1"`.

```rust
use baskrel_payments::gateway::GatewayError;
use baskrel_payments_moneris::{
    Credentials, Environment, HostedTokenizationConfig, HttpExchange, MonerisCodec,
    MonerisGateway, hosted_tokenization_url, parse_tokenization_message,
};
use http::{Request, Response};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cad;

/// Replace the body with your HTTP client. Turn off its automatic retries.
struct Offline;

impl HttpExchange for Offline {
    async fn execute(
        &self,
        _request: Request<Vec<u8>>,
    ) -> Result<Response<Vec<u8>>, GatewayError> {
        Err(GatewayError::Transport("offline example".into()))
    }
}

fn main() -> Result<(), baskrel_payments_moneris::Error> {
    let environment = Environment::Sandbox;
    let config = HostedTokenizationConfig::new(environment, "htDEMO01");
    println!("{}", hosted_tokenization_url(&config)?);

    // In your app, the origin and payload come from the browser message event.
    let origin = environment.hosted_tokenization_origin();
    let payload = r#"{"responseCode":["001"],"errorMessage":"","dataKey":"ot-demo_701"}"#;
    let token = parse_tokenization_message(origin, origin, payload)?;
    println!("{token:?}");

    let codec = MonerisCodec::new(Credentials {
        store_id: std::env::var("MONERIS_STORE_ID").unwrap_or("store-demo".into()),
        api_token: std::env::var("MONERIS_API_TOKEN").unwrap_or("not-a-token".into()),
        environment,
        timezone_offset_minutes: -300,
    })?;
    let request = codec.build_preauth(&token, "ord-1001", 1_250, false)?;
    println!("{} {}", request.method(), request.uri());

    let gateway = MonerisGateway::new(codec, Offline, "sandbox-shop-ca", Cad)?;
    println!("gateway for {}", gateway.account());
    Ok(())
}
```

```text
https://esqa.moneris.com/HPPtoken/index.php?id=htDEMO01&pmmsg=true
TemporaryToken(<redacted>)
POST https://esqa.moneris.com/gateway2/servlet/MpgRequest
gateway for sandbox-shop-ca
```

In production, `Offline` becomes your HTTPS client, and `gateway` is what you pass to the [payment steps](payments.md). The adapter supports authorize, capture, void, refund and status checks. It has no one-step sale.

## Match each operation to its receipt

| Store action | Gateway operation | XML action and receipt type | Identity to preserve |
| --- | --- | --- | --- |
| Reserve funds | `authorize` | `res_preauth_cc`, `01` | Provider order ID and local authorization operation |
| Collect the final amount | `capture` | `completion`, `02` | Original authorization reference and new payment ID |
| Release an open authorization | [`void`](voids.md) | `completion`, `02`, amount `0.00` | Original authorization reference and new void operation ID |
| Return captured money | [`refund`](refunds.md) | `refund`, `04` | Capture reference and new refund ID |

Follow [durable request recording](payments.md) before dispatch. A verified approval includes a provider reference and occurrence time. An uncertain response or `PendingOrUnknown` leaves the attempt unresolved. Use `inquire_status` and the [timeout procedure](payment-recovery.md) before collecting again.

The codec also exposes `build_purchase_correction` for a same-day correction against a completed transaction. It builds `purchasecorrection` (type `11`). The gateway trait has no corresponding operation. Keep this separate from the open-hold void workflow.

## Prove a receipt against the original request

Use the [receipt fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-moneris/tests/moneris.rs) for order `ord-1001`. The preauthorization expects `TransType` of `01`, `TransAmount` of `12.50` and no parent. The fixture returns code `027`, `Complete=true`, `TimedOut=false` and `TransID=2001-0_1`. With local receipt time `1970-01-01 00:00:00` and offset `-300`, expect `occurred_ms = 18_000_000` and reference `ord-1001:2001-0_1`.

For another operation on that authorization, verify that the returned transaction number differs from `2001-0_1`. The receipt's `ReferenceNum` does not replace `TransID`.

| Result in the adapter | What to do |
| --- | --- |
| `000` through `049`, complete, matching receipt, valid timestamp and transaction ID | Apply the approval with the verified reference. |
| `050`, `051` or `055` through `059`, complete, matching receipt and valid timestamp | Record a final decline. Missing or invalid decline time leaves the result uncertain. |
| Timeout, incomplete receipt, missing or malformed response code, or another code such as `983` | Leave pending. A status inquiry maps uncertainty to `PendingOrUnknown`. |
| HTTP status other than 200, invalid XML, conflicting amount or parent number echoed as the new transaction ID | Investigate the protocol error. Preserve the pending request if dispatch was possible. |

The [XML reader](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-moneris/src/xml.rs) limits the receipt body to 64 KiB and rejects invalid UTF-8, duplicated fields, nested receipt values and trailing content. Keep raw bodies out of logs even when decoding fails.

## Check recovery in the sandbox

For a status check, the gateway reconstructs the original operation with status checking enabled. Authorization requires the original token and amount. Capture and void need the authorization transaction number. A refund needs the capture transaction number and amount. The XML does not carry the local refund attempt ID, so [repeated refunds for the same amount](refunds.md#investigate-two-refunds-for-the-same-amount) may require manual evidence.

Before enabling real transactions, reconcile a sandbox approval, decline, delayed status check and partial refund against the store ledger. The offline tests cannot verify the host’s credentials, transport or provider account settings.
