# Register hardware and receipt contracts

Baskrel Core provides register identities, basket decisions, settlement records and printable HTML. The host application handles scanner events, cash drawer control, terminal communication, printer drivers and physical delivery. The local Storefront preview has no register device interface.

## Register and scanner

| Interface | Required facts |
| --- | --- |
| `RegisterConfig` | Positive store, register and stock location IDs, nonblank code and label, three uppercase ASCII currency letters. |
| `BarcodeLookup::lookup(store, code)` | Synchronous lookup by store and barcode or SKU. A known item returns `Some(CatalogLookupItem)`, an unknown item returns `None`, and lookup failure returns an error. |
| `CatalogLookupItem` | Store, product and variant IDs, SKU, display text, price in minor units, tax class, category IDs, sale and eligibility flags, and unit ID. |

A scan identifies a proposed line. A basket can be parked before inventory is reserved. The [basket contract](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos/src/basket.rs) separates catalogue lookup from database transactions.

## Terminal and drawer

The tender catalogue supports `Cash`, `ExternalTerminal`, `GiftCard`, `Promo` and `ManualOther`. Each `TenderSpec` has a stable code, label, enabled flag, change and rounding settings, reclassification flag and refund priority. A terminal reference identifies an external payment. It carries no card details.

The cash movement types are `FloatOpen`, `CashIn`, `CashDrop` and `CashOut`. Each movement has its own ID, positive amount, reason, actor and timestamp. Cash sales and refunds have separate totals. A cash sale adds the net cash collected after change, including the configured rounding adjustment.

## Thermal output

[`baskrel-receipts`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-receipts/src/lib.rs) exposes `render` for an HTML document, `fragment` for embedded output and `CSS` for its layout.

| Input | Accepted values |
| --- | --- |
| `Template.paper_mm` | 58 or 80 |
| `Template.font_px` | 10 through 16 |
| `Template.hide_prices` | Price-free gift receipt when enabled |
| `Snapshot.logo` | Optional root-level local image, such as `/logo.png` |
| `Snapshot.items` | 1–1,024 settled rows with display quantities and original line amounts |
| Adjustments and tenders | Up to 64 rows each, in one two-decimal currency |
| Decimal separator | Period or comma |

`InvalidLayout` denotes a template problem. `InvalidSnapshot` denotes malformed sale data. `Unbalanced` means an arithmetic check failed. Line amounts must sum to subtotal, subtotal plus adjustments must equal total, and tenders less change must equal total.

A reprint uses the saved template and original settled snapshot with `copy = true`. It never initiates a second sale. See [split tender](../../how-to/selling/pos.md), [drawer reconciliation](../../how-to/selling/register-close.md) and the [thermal fixtures](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-receipts/tests/thermal.rs).
