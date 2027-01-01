# Save a cart and recalculate its total

A shopper adds two mugs on a phone, signs in on a laptop and sees an earlier quantity. Use `baskrel-carts-postgres` for shared account selections and `baskrel-cart` for a fresh quote. The starter Storefront’s browser cart ends on restart. This guide requires integrating both crates in your application.

## Ask your assistant

The [guide search](../guide.md) connection can explain how saved carts behave. It cannot read a customer's cart.

```text
Using the Baskrel guide, explain what happens to the total when a customer's cart changes.
```

## Keep personal and company carts separate

Run `baskrel_carts_postgres::migrate(&pool)` during database setup. Derive an `Owner` from the authenticated login. Authorize the account, customer and any company membership in the transaction that reads or writes the cart.

| Cart | Store | Account | Customer | Company | Membership |
| --- | ---: | ---: | ---: | --- | --- |
| Personal | 1 | 20 | 42 | `None` | `None` |
| Company | 1 | 20 | 42 | `Some(7)` | `Some(93)` |

Switching buyer context means loading the other owner’s cart. Supplying a company without its membership is invalid. Discard old quoted prices and private terms when the context changes.

## Save quantities without losing another edit

1. Call `load(tx, owner)`. A new cart has revision zero and no selections.
2. Construct the **complete** desired map of positive variant IDs to positive thousandths. Two mugs of variant 81 and one bag of variant 90 give `BTreeMap::from([(81, 2_000), (90, 1_000)])`.
3. Call `replace(tx, owner, cart.revision, &lines)`. Save the returned revision after commit. Removing variant 90 means omitting it from the next map. An empty map clears the cart and advances its revision.
4. If both devices read revision 1, only the first replacement can advance it to 2. On `Conflict` roll back and reload. Ask the shopper to resolve discrepancies before sending another complete replacement.

This function adds one bag of variant 90. It compiles against the adapter.

```rust
use std::collections::BTreeMap;

use baskrel_carts_postgres::{Error, Owner, load, replace};

async fn add_bag(db: &mut sqlx::PgConnection) -> Result<i64, Error> {
    // Build this from the signed-in session, never from the request body.
    let owner = Owner {
        store: 1,
        account: 20,
        customer: 42,
        company: None,
        membership: None,
    };
    baskrel_postgres::transaction(db, async |tx| {
        let cart = load(tx, owner).await?;
        let mut lines: BTreeMap<i64, i64> = cart.lines;
        *lines.entry(90).or_insert(0) += 1_000;
        Ok(replace(tx, owner, cart.revision, &lines).await?.revision)
    })
    .await
}
```

`baskrel_postgres::transaction` rolls back when the closure returns an error. Roll back the transaction on any failed replacement. For `Invalid`, check that all owner IDs are positive, both company fields are present or both absent, and the expected revision is nonnegative. To remove a variant, omit its entry. A quantity of zero fails validation.

After clearing a cart, reload it before adding items on another device. If the clear advanced revision 2 to 3, the empty map still belongs to revision 3. Attempting to create it again at revision zero causes a conflict.

The map stores one quantity per variant. If a cart contains even one configured line, `load` and `replace` return `Error::SelectionsRequired` at the current revision, including when you try to clear it. Roll back and use the selection APIs below. Keep gift messages under store control.

## Keep two sizes of one SKU separate

Call `load_selected(tx, owner)` for a `SelectedCart` with a revision and ordered `baskrel_cart::selections::Items` under common selling terms. For a new selection, call `prepared.resolve(&input, true)` to fill missing defaults. For a saved selection, call `prepared.resolve(&selection.values, false)` on the current definition. Require the same product and winning variant ID. If a value is missing, the winner changes or a plain line now needs choices, ask the shopper to review it before merging or saving. Save the product, reviewed revision and complete values in `Some(Selection)` on each configured `Item`. Use `None` for plain merchandise. A configured line with an empty choice map still needs `Some(Selection)`.

Save the complete cart with `replace_selected(tx, owner, cart.revision, &items)`. An empty collection clears it. The same revision and rollback rules apply. Preserve the returned line IDs and order across edits. A plain replacement through `replace` assigns the variant ID to each line.

Before upgrading, back up the database and stop older readers and writers. Run the cart migration through `0002_selected_lines.sql` and deploy compatible readers and writers together. Existing lines keep their quantities and become plain lines in variant order with the variant ID as their line ID. The cart revision stays the same.

Validate restored items with `Items::from_lines`. It rejects duplicate IDs and duplicate merchandise. Recheck stale choices against the catalogue before combining lines. Keep distinct prices or other selling terms on separate quote lines.

For [product 41](../products/variants.md#match-a-size-to-a-variant), start with these two lines at choice revision 1. Save and reload the cart. Expect both rows in order.

| Line ID | Variant | Complete values | Thousandths |
| --- | --- | --- | ---: |
| 10 | 4101 | red, S | 1,000 |
| 11 | 4101 | red, M | 1,000 |

Before merging, pass the full proposed basket to [`review_items`](../../reference/products/catalogue.md#read-offers-for-a-sale). Give an addition a fresh ID. Each line must pass the selling increment. Both sizes together must meet the minimum and maximum for 4101. If you set a maximum of two, a third shirt exceeds it even when every line passes individually.

With the example’s original unrestricted maximum, try adding another red S with `put`. The quantity on line 10 increases, even if S came from the default. To edit line 11, pass ID 11 and its new total. If the shopper switches M to S, resolve it first. The quantities combine on line 10, `put` returns 10 and `remove(11)` now fails. Use the returned ID. Start again with the original two lines for the [checkout example](checkout.md#try-two-sizes-on-one-stock-balance).

## Review grouped recipes with loose merchandise

In a custom Rust integration, use `baskrel_cart::grouped_basket::Basket`
for in-memory grouped selections. This does not save the cart or enable
grouped checkout. Configure each recipe with
[`PreparedGrouped`](../products/bundles.md#define-a-nested-grouped-product-in-rust)
and obtain the current authorized commercial terms in your application.

1. Record definition and offer revisions, charge quantities and prices,
   tax treatments and rates, discounts, fixed component weights and rounding
   in `AcceptedTerms`. Give each composition a distinct line ID. These values
   are internal evidence; project only fields the reader may see.
2. Call `put_authorized` with the proposed line and an independently obtained
   `Authorization` for the **final** composition and quantity. If it merges,
   retain the returned destination ID. On `Stale`, show the changed terms and
   obtain explicit acceptance before using the `reaccept` flag. A confirmed
   discount needs fresh acceptance when the quantity changes.
3. Requote with `review` using current terms for every grouped line. Supply
   current channel eligibility and physical stock after holds. `receipt`
   includes loose product lines and checks their shared demand. The host
   supplies the authorized loose prices, tax treatments and physical mappings.
   This receipt accepts line-level tax rounding only; it does not include
   shipping, fees or loose-line promotions. The result is a quote, not a
   stock reservation or an order.
4. Distinct compositions stay on separate financial lines by default. For
   compatible fixed parents, `receipt_with_sharing` can explicitly combine
   them. It keeps each unit's selection, stock demand and original allocation.
   Sharing requires the same parent, charge terms, revisions, discounts and
   rounding; component weights may differ by recipe. Only a fixed parent with
   one charge can be shared. Confirmed discounts must reconcile across the
   shared line. A changed destination definition is rejected as stale; review
   it and rebuild that line before trying again.

For example, two different five-cent fixed kits taxed at 10% each produce
two cents of tax when rounded separately. Sharing the fixed financial line
rounds the ten-cent taxable amount once to one cent of tax. The two original
recipes and their allocated unit amounts remain distinct. Compare the displayed
receipt before the shopper accepts this different rounding choice.

These APIs do not save accepted orders or execute credits. Recheck authority,
offers, eligibility and stock under the host's checkout transaction; do not
treat the earlier quote as a reservation. Use the original accepted
allocations for any later credit, rather than today's catalogue.

## Rebuild the quote

Resolve current catalogue prices, units, stock and [customer discounts](coupons.md). Assign distinct row IDs and a tax treatment to each `Line`. Use tax-exclusive prices. A `Kind::Product` bears stock. A `Kind::Custom` can be discountable or returnable but carries no stock. Use separate `Shipping` and `Fee` rows for charges.

Use `RoundAt::Subtotal` as the default for new quotes. Choose the quoting function according to how the shipping charge was calculated.

- For a fixed delivery charge in whole cents, call `quote(&lines, promotion, RoundAt::Subtotal)`.
- For a [calculated shipping offer](shipping-rates.md#preserve-fractional-delivery-charges-through-tax), put the displayed charge on the shipping line and call `quote_with_shipping(&lines, promotion, RoundAt::Subtotal, shipping_line_id, offer.amount)`. Keep the original exact amount for tax even when two offers display the same price.

After removing the bag, mark both $18.00 mugs eligible for a $2.00 fixed discount. Add $4.00 shipping and apply a single 5% exclusive tax to both rows. Add `baskrel-cart`, `baskrel-tax` and `baskrel-values` to run this.

```rust
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cad;

fn main() {
    let cents = |amount| Money::from_minor(amount, Cad);
    let rates = [Rate { revision_id: 7, code: None, ppm: 50_000, compound: false }];
    let lines = [
        Line {
            id: 1,
            kind: Kind::Product {
                unit_price: cents(1_800).per("mug"),
                quantity: Quantity::from_thousandths(2_000, "mug"),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 2,
            kind: Kind::Shipping(cents(400)),
            treatment: Treatment::Taxable(&rates),
        },
    ];
    let promotion = Promotion::Fixed(cents(200));
    let cart = quote(&lines, promotion, RoundAt::Subtotal).unwrap();
    println!(
        "discount {} net {} tax {} gross {}",
        cart.totals.discount.minor,
        cart.totals.net.minor,
        cart.totals.tax.minor,
        cart.totals.gross.minor,
    );
}
```

```text
discount 200 net 3800 tax 190 gross 3990
```

The amounts are in cents.

| Row | Before discount | Discount | Net | Tax | Gross |
| --- | ---: | ---: | ---: | ---: | ---: |
| Two mugs | $36.00 | $2.00 | $34.00 | $1.70 | $35.70 |
| Shipping | $4.00 | $0.00 | $4.00 | $0.20 | $4.20 |
| Cart total | $40.00 | $2.00 | $38.00 | $1.90 | $39.90 |

Verify that the shipping discount is zero and that the sum of the line assessments matches `totals.gross`. Present the new total for [checkout](checkout.md).

## Check concurrent updates and pricing

Run from Core with [PostgreSQL tools](../postgres.md).

```sh
cargo +stable test --locked -p baskrel-cart --test quote
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-carts-postgres --test carts
```

Compare the saved revision with the [selection adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-carts-postgres/src/lib.rs). A successful cart save neither reserves inventory nor guarantees a price.
