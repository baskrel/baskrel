# ADR 0001 · Use scaled integers and explicit rounding for commerce

**Accepted on 2026-12-16** · Applies to all stores consuming Baskrel Core

## Context

A quantity of 100 g at 99 cents per kilogram costs 9.9 cents. At 5%, the tax is 0.495 cents, which rounds to zero under a half-up line policy. Rounding the price to 10 cents first makes the tax 0.5 cents, which rounds to one cent. Run `cargo test --locked -p baskrel-tax --test measured` to reproduce this [rounding boundary](../../crates/baskrel-tax/tests/measured.rs).

## Decision

Use scaled integers for commercial values in Core and for new persisted monetary amounts. Give each amount a currency and scale, each quantity a unit, and each rate an explicit denominator. Keep intermediate results exact with checked wider integers or integer ratios until a specified rounding step. Never pass commercial calculations through binary floating point.

| Value | Representation in the current APIs |
| --- | --- |
| Settled money | Signed integer minor units with currency. CAD 3.99 is 399 cents. Each currency identity fixes its minor-unit scale. |
| Measured quantity | Integer thousandths of the named unit. 100 g is 100 thousandths of a kilogram. |
| Pricing percentage | Integer basis points. 15% is 1,500. |
| Tax rate | Integer parts per million. 9.975% is 99,750. |
| Fractional tax base | A nonnegative whole minor amount plus a remainder in millionths of a minor unit. 9.9 cents is 9 cents plus 900,000 millionths. |

Parse decimal inputs exactly. Reject overflow, incompatible units or currencies and unsupported precision unless an explicit conversion policy applies. Existing exact decimal sources can remain in place when adapters preserve their scale without loss. Include units and scales in database and API contracts. Ensure large integers survive the transport exactly.

## Settlement and history

The store chooses which rules apply and when to round. Core implements the named calculation and rounding policy. Record the original basis, applied revisions, rounding policy, allocated adjustments and settled components when accepting an order. Require the components to reconcile to the amount charged. Allocate residual units deterministically. Issue credits against the original amounts and track cumulative credits to prevent repeat refunds.

Display formatting renders settled amounts in the shopper's locale. The invoice, payment, staff explanation and refunds use the same stored amounts. Preserve issued records when rules change.

## Consequences

Stores can share arithmetic while choosing different commercial policies. Higher precision has a cost in range and requires checked conversions at every boundary. A currency's minor unit and an intermediate calculation's scale can differ.

[Single-line tax](../../crates/baskrel-tax/src/lib.rs) accepts a fractional remainder. [Measured price totals](../../crates/baskrel-values/src/lib.rs) return whole minor units or an error, [tier pricing](../../crates/baskrel-pricing/src/lib.rs) accepts whole amounts and multi-line tax takes whole bases. Preserve unresolved fractions or decline the quote until the complete path has an explicit policy. This decision does not change existing schemas or authorize new rounding rules.

## Fractional tax calculations

Core carries exact measured values through percentage pricing into multi-line tax. The integer scale is 10¹⁰ per minor unit. This allows six input decimals and one basis-point reduction without loss. Further reductions must fit exactly. The caller chooses independent discounted line settlement or reconciliation of a confirmed fixed discount across lines. Tax rounding is selected separately.
