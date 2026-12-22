# Coupon and gift card decisions

When importing existing offers, distinguish automatic rebates, manual promotions and outstanding stored value. A discount lowers the merchandise price. A gift card pays part or all of the balance due. Keep raw codes and recipient identifiers outside Core. Use stable positive internal identifiers. A product and its variants share an identifier namespace.

## Merchandise reductions

1. Translate only reviewed terms to a [Rule](src/lib.rs). Quarantine ambiguous amounts, expiry boundaries, identities, unsupported restrictions and issuance templates. Choose the candidate and any automatic priority in the application. Supply UTC seconds, a trusted qualifying spend, approved roles, verified recipient and first-order facts, current redemption counts including competing holds and every previously applied promotion. Unavailable evidence for a required check prevents use.
2. Rebuild a [quote](src/quote.rs) after identity, price, time or basket changes. Both spend bounds are inclusive. Expiry is exclusive. Include each product line once with its original quantity in thousandths and exact remaining merchandise value after previous reductions. Provide complete category ancestry for the store's rules. Each nonempty inclusion list must match. Exclusions win. Individual use prevents stacking in either direction. The item limit consumes eligible whole units in input order. Measured lines with a whole-unit limit require review.
3. Apply each reduction in input order before tax. Percentages use basis points. A fixed product reduction scales with quantity and stops at the remaining value. A fixed basket amount is divided proportionally across eligible lines. A cap is divided proportionally over the calculated reductions. Preserve each exact amount through assessment. Use the tax crate's allocated calculation for a fixed settled total. Reconcile settlement and tax treatment in the consuming store.
4. Lock the usage records and revalidate before committing an order. Persist the redemption with the order in one transaction using a store-scoped idempotency key. The pure quote cannot serialize competing checkouts.

## Stored credit

Initialize a [GiftCard](src/card.rs) once with reconciled current value and a stable internal identity, never the face value of an already used instrument. Match that identity and currency to the stored credit rule. Keep access to the ledger inside the trusted payment adapter.

Under the card lock, replay persisted transitions in order with their original timestamps. For a new payment, verify the credential and current eligibility, then call `Rule::credit_limit` on remaining eligible lines and the outstanding amount due. Reserve only the approved amount, up to that limit. Stored credit here is a payment and leaves merchandise tax bases unchanged. A store that treats a source credit as a discount needs separate policy review.

Persist the request key, order binding, amount, time and state transition atomically with order changes. On retry, load that binding before calculating a new limit. The same reservation key and amount return the existing state, including a terminal release. Only held funds can be captured or released. Never reissue a released key. Existing holds outlive expiry and require explicit resolution. Never reconstruct an active ledger from a net balance alone.

[Decision tests](tests/coupons.rs) and [reservation tests](tests/cards.rs) use synthetic data. The crate provides no credential store, gateway, database, delivery job or automatic issuer.

## Restore a captured payment

Use `GiftCard::refund` with the original reservation key, a stable refund ID, a positive amount in the same currency and the current time. A new refund requires an unexpired card. Cumulative credits cannot exceed that payment. The original reservation remains captured. An exact retry reports the current cumulative credit and `replayed = true`, even after expiry. See the [refund tests](tests/refund.rs).

For new, non-expiring cards run [the PostgreSQL adapter](../baskrel-gift-cards-postgres/src/lib.rs) migration 0002 through `baskrel_gift_cards_postgres::migrate` before accepting refunds. Upgrade every writer and reader before enabling credits. Older adapters cannot replay restored balances. Lock the order, verify the original allocation with `redeemed` and call `refund` in the same transaction as the order change. The refund ID must be unique per store across cards and orders. Supply only the approved gift share of a split payment. Roll back the transaction on error.
