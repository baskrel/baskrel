# Issue, spend and refund gift cards

Use `baskrel-gift-cards-postgres` when a store accepts stored value at checkout. A gift card pays part of the **post-tax** total. Do not apply its value as a [coupon](coupons.md) before tax. Your application supplies the claim flow, order authorization and evidence of the original payment.

## Issue from a verified settlement

1. Run the adapter migrations. For each card create a `Card` with store ID, currency bytes and a 32-byte digest supplied by your application. Keep redeemable codes and claim links out of logs.
2. Match the issued amounts to the verified payment. For a $50.00 purchase funding two gifts, prepare two `IssuanceItem` records for 3,000 and 2,000 cents. Give each card its own identity. An optional expiry is in UTC seconds.
3. Call `issue_batch` inside a `READ COMMITTED` transaction using one stable, provider-scoped, nonsecret `paid_reference`. Keep the item order, amounts, expiry and optional recipient references for replay. A claim reference allows 1–128 ASCII letters, digits or `:._-`.
4. If you promise delivery by email, queue both messages before committing. Save the issuance and message IDs with the order. Roll back if either enqueue fails.
5. On a lost acknowledgement repeat the same batch. Expect current balances, which may have changed since issuance. A different batch under the same reference conflicts. Never replace that reference just to get a successful retry.

Before retrying, check that every item belongs to the same store and has a unique digest, positive amount and positive expiry if supplied. Keep the paid reference between 1 and 256 bytes, with no control characters or surrounding whitespace. Use `card_metadata` to check the issuance count, position and expiry. Only the application can confirm that the settlement really funded the requested amounts.

## Email each recipient a claim link

Enable the `mail` feature on `baskrel-gift-cards-postgres` and run `baskrel_mail_postgres::migrate` before issuing cards. Have the application create a separate claim URL bound to each authorized recipient. The delivery helper formats a message from the fields you supply. Check the recipient and amount against each original issuance item, even when a replay returns a lower current balance.

For the first gift, build a `GiftCardDeliveryRequest` with these values.

| Field | Example or source |
| --- | --- |
| `idempotency_key` | `gift:872:1:delivery` for the first gift. Use `gift:872:2:delivery` for the second. |
| `event_key` | `gift_card.issued` |
| `from_email`, `to_email` | Verified sender and recipient addresses |
| `subject` | `Your gift card is ready`. Keep URLs and credentials out of the subject. |
| `claim_link` | Pass the HTTPS claim URL through `ClaimTokenLink::new`. |
| `amount_minor`, `currency`, `currency_scale` | For $30.00, use `3000`, the card’s three currency bytes and `2`. The email shows `30.00` followed by the currency code. Valid scales are 0–4. |
| `expires_at`, `message_note` | Optional expiry in UTC seconds and optional gift message |

Call `enqueue_gift_card_delivery(tx, store, now_ms, &request)` once per card in the issuance transaction. Expect a pending receipt on first enqueue. Repeating the same payload and key returns the same `outbox_id`. A changed amount under the same key gives `Conflict`.

After commit, run the [mail worker](../operations/mail.md#commit-and-deliver). The helper uses transactional mail with `RedactedAudit`. The pending text body holds the claim link, so restrict access to it. After a successful send, look for `Sent`, a populated `scrubbed_at_ms`, an empty body and no subject preview in the audit.

**If a recipient reports missing mail**, look up the outbox ID before resending. Reconcile uncertain sends with the provider. If a scrubbed message needs replacement, verify the recipient, revoke the old claim in the application and issue a fresh link with a new delivery key for the same card. Leave the payment and funded balance intact.

## Split a purchase between two cards

On a $38.00 order, allocate $30.00 from the first card and $8.00 from the second. Check that these shares plus any other tender equal the settled order total.

Use `PgGiftCardAllocator` through `GiftCardAllocator`. Pass the order identity, store, currency, request key and allocation items to `reserve_allocations` within the checkout transaction. Reading `balance` alone cannot authorize spending. If either card fails, propagate the error and discard the tentative split.

Call `capture_allocations` to consume the holds or `release_allocations` to abandon them. A captured purchase leaves zero and $12.00 respectively. Use `load_allocations` or `redeemed_all` for multi-card review. Match by digest because the returned order may differ from the entry order. The single-card `redeemed` call conflicts when several cards are bound.

Compare the ledger with these expected balances when no other order touches either card.

| Step | First balance | First available | Second balance | Second available |
| --- | ---: | ---: | ---: | ---: |
| Issue both cards | $30.00 | $30.00 | $20.00 | $20.00 |
| Reserve the split | $30.00 | $0.00 | $20.00 | $12.00 |
| Release instead of capturing | $30.00 | $30.00 | $20.00 | $20.00 |
| Capture instead of releasing | $0.00 | $0.00 | $12.00 | $12.00 |

The last two rows are alternative outcomes. Send the full original set of digests and amounts on either transition. Use a separate request key per operation and keep it for retries. If the process stops between payment and order confirmation, check the allocation state and the [payment outcome](payment-recovery.md) before choosing a transition.

This function places both holds in your checkout transaction. `first` and `second` are the digests your application computed for the two codes.

```rust
use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationItem, GiftCardAllocationReceipt, GiftCardAllocationRequest,
    GiftCardAllocator,
};
use baskrel_gift_cards_postgres::PgGiftCardAllocator;
use sqlx::{Postgres, Transaction};

/// Hold $30.00 on one card and $8.00 on another for order 872.
pub async fn hold_split(
    tx: &mut Transaction<'_, Postgres>,
    first: [u8; 32],
    second: [u8; 32],
    at_ms: i64,
) -> Result<GiftCardAllocationReceipt, AllocationError> {
    let request = GiftCardAllocationRequest {
        store: 3,
        order_id: 872,
        currency: *b"CAD",
        request_key: "order:872:gift-hold".into(),
        items: vec![
            GiftCardAllocationItem { digest: first, amount_minor: 3_000 },
            GiftCardAllocationItem { digest: second, amount_minor: 800 },
        ],
        at_ms,
    };
    PgGiftCardAllocator.reserve_allocations(tx, &request).await
}
```

## Return value to the correct card

For a $5.00 credit assigned to the second card, authorize the original order and tender, then use `refund_allocation` with a stable refund identity in the same transaction as the order refund. Expect $17.00 on that card and no change on the first. The original capture stays in history. A replay under the same terms must leave the balance at $17.00.

Use a `GiftCardRefundItem` with the second digest, a unique positive `refund_id` in the store and `amount_minor = 500`. Preserve the request key on retry. Only $3.00 of that order’s second-card capture remains refundable. A subsequent $4.00 credit to that card exceeds the capture even though the order total was $38.00. Review the [refund split](refunds.md) across tenders before submitting another credit.

If a card expires, the allocator can still settle a prior hold or replay a prior refund. New reservations and new refunds are refused. Escalate a new credit under the store’s expired-card policy. Avoid generating a second card or compensating payment without reviewing the ledger.

## Test partial failure

From Core with [disposable PostgreSQL](../postgres.md), run the [allocator scenarios](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-gift-cards-postgres/tests/allocator.rs).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres --all-features
```

Confirm that failure on a later card rolls back the earlier hold, and that a repeated settlement never issues extra value. The [delivery test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-gift-cards-postgres/tests/mail_delivery.rs) uses a recording transport to check the amount, replay behavior and removal of the claim URL after sending.
