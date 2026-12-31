# Offer a limited-use coupon

Use this Core workflow to give a customer 10% off eligible merchandise once. The application resolves the code, identifies the customer and controls what they see. The starter pickup shop has no coupon-entry screen.

## Ask your assistant

These need the [staff tools](../operations/staff-mcp.md) with the [coupon tools](../../reference/operations/staff-tools.md#coupons) registered by your store. Listing codes needs a separate permission from looking up a known code. Ask to see the coupon first. The original routine tool can save immediately. At adoption both rule upsert routes carry over the stronger protection as Passkey. Check the [current action tier](../../reference/operations/staff-tools.md#adopting-earlier-tools) and keep the separate grants and limits.

```text
Look up coupon WELCOME10 and tell me its discount, minimum spend, expiry and whether it is active.
```

```text
Prepare coupon WELCOME10 with rule ID 101 for 10% off orders of CA$50 or more, one use per customer, and show it to me before anything is saved.
```

```text
Prepare switching off coupon WELCOME10 for me to confirm.
```

## List coupons and check expiry

```text
Which coupons expire this month? Check every page and show each code, discount, usage and expiry. Flag inactive codes.
```

Grant `List` only to staff who may see every code in this store. The [coupons.list tool](../../reference/operations/staff-tools.md#coupons) includes expired and inactive rules. An active flag alone does not guarantee a customer can use a code.

In the application, call `baskrel_coupons_postgres::list_rules(tx, store, None, 50)` with the authenticated store ID. Each pair contains a `StoredRule` and its count of reserved plus committed uses. Released holds do not count. Read the discount from `rule.benefit` and compare `rule.expires_at` in Unix seconds with the month boundaries in the store’s time zone. Skip `None` for this question.

Stop when the page is shorter than the requested limit. Otherwise, pass `page.last().map(|(stored, _)| stored.rule.id)` as the next cursor, using the **unfiltered** page. Each query reads current data, so counts can change between pages.

## Know the limits

A rule can restrict minimum and maximum spend, products, categories, sale items, customer roles, recipient, first order, total uses, uses per customer and number of discounted units. See [which fields match](../../reference/selling/discounts.md#coming-from-woocommerce).

- The PostgreSQL usage store keeps **one coupon per order**.
- A coupon can't make delivery free. Delivery rules are [separate](shipping-rates.md).

## Define the offer

Use a positive rule ID such as 101 and set `currency` to the store’s three-byte currency code. In `baskrel-coupons` build `Rule::new(101, currency, Benefit::Percent(1_000))`. For a promotion limited to the first 100 customers, set these fields.

| Field | Value | Customer effect |
| --- | --- | --- |
| `minimum` | `Some(Money::from_minor(5_000, currency))` | Qualifying spend must reach $50.00. |
| `usage_limit` | `Some(100)` | The campaign has 100 slots including outstanding holds. |
| `per_customer_limit` | `Some(1)` | Require a known customer at redemption. |
| `exclude_sale_items` | `true` | Sale lines receive no reduction. |
| `expires_at` | Exclusive cutoff in UTC seconds | At the cutoff the code has expired. |

Call `validate` before saving. Run the `baskrel-coupons-postgres` migration. In a transaction call `upsert_rule` with the store, code `WELCOME10`, rule, active flag, expected revision, actor and update time in milliseconds. Use `None` for the initial revision. Save the returned `instance_id` and `revision` for edits.

Look up the saved rule with `load_rule_by_code`. The input ` welcome10 ` resolves to `WELCOME10`. Check the active flag before presenting the offer. For subsequent edits, pass the revision the operator saw. If a colleague changed the offer, reload it and review the differences before saving again.

## Preview the reduction

Load the active rule and its revision. Populate `Context` from authenticated evidence, including current time, spend, applied coupons and usage counts. Use `count_active_usage` for the totals. Pass `Rule::quote` one `Line` per item with a stable ID, product, variant, exact amount, quantity and known sale status.

If the store counts all merchandise toward the minimum, $40.00 of regular goods plus $10.00 of sale goods qualifies. Expect reductions of $4.00 and zero, in that order. The tax basis falls to $46.00. At $49.99 qualifying spend the result is `Spend`. A qualifying basket containing only sale items yields `NoEligibleItems`.

Here is the same offer in Rust. It needs no database.

```rust
use baskrel_coupons::{Benefit, Context, Line, Rule};
use baskrel_values::{ExactAmount, Money};

fn main() {
    let cad = *b"CAD";
    let money = |cents| Money::from_minor(cents, cad);
    let exact = |cents| ExactAmount::from(money(cents));

    let mut rule = Rule::new(101, cad, Benefit::Percent(1_000));
    rule.minimum = Some(money(5_000));
    rule.usage_limit = Some(100);
    rule.per_customer_limit = Some(1);
    rule.exclude_sale_items = true;
    rule.expires_at = Some(1_800_086_400); // one day after the quote below
    rule.validate().unwrap();

    let line = |id, cents, on_sale| Line {
        id,
        product: id,
        variant: id,
        categories: Some(&[]),
        on_sale: Some(on_sale),
        quantity_thousandths: 1_000,
        amount: exact(cents),
    };
    let lines = [line(1, 4_000, false), line(2, 1_000, true)];
    let context = |spend| Context {
        now: 1_800_000_000,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: exact(spend),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };

    let quote = rule.quote(&context(5_000), &lines).unwrap();
    let cents: Vec<_> = quote
        .reductions
        .iter()
        .map(|r| r.scaled() / ExactAmount::<[u8; 3]>::SCALE)
        .collect();
    println!("reductions in cents: {cents:?}");
    println!("$49.99: {:?}", rule.quote(&context(4_999), &lines).unwrap_err());
}
```

```text
reductions in cents: [400, 0]
$49.99: Spend
```

## Resolve a competing company price

Use `load_discount_candidates` to read the coupon and schedules for the selected company together. Verify the buyer’s membership before supplying the company ID. Run `select_best_tier` before comparing that result with the valid manual quote through `select_winning_discount`.

Suppose the winning schedule gives 12% off the same $40.00 regular line. The buyer saves $4.80, owes $45.20 before tax and keeps the coupon for another order. If the schedule gives exactly 10%, the manual code wins the tie and uses one slot. Show the buyer which offer won. Compare the exact reductions before rounding either amount for display.

## Claim the use at checkout

1. Recheck the rule, eligible lines and counts when accepting the order. If a [company tier wins](../../reference/selling/discounts.md), skip the manual usage claim.
2. In the order’s PostgreSQL `READ COMMITTED` transaction call `PgCouponUsageStore::reserve_usage` through `CouponUsageStore`. Pass a `CouponUsageRequest` with store, order, coupon, customer, expected rule revision, stable request key and trusted `at_ms`.
3. On success persist the reductions and usage receipt. Call `commit_usage` when the use becomes final, or `release_usage` if the reservation is abandoned. Give each transition its own stable key. A committed redemption cannot be released.
4. After a lost response call `load_usage` and retry the matching operation with its original identity. Changing customer or rule revision on a retry conflicts.

If another buyer won the last slot or the rule changed, roll back and show a fresh total for acceptance. Never silently charge the higher amount.

## Investigate a customer who cannot redeem

For customer 42, call `count_active_usage(tx, store, 101, Some(42))`. Match the count to the orders before releasing anything.

| Returned counts | What to do |
| --- | --- |
| `(99, Some(0))` | One slot remains. Try to reserve it. Another checkout can still win it. |
| `(99, Some(1))` | Check whether the buyer has a pending or completed order with this code. Release only a confirmed abandoned hold. |
| `(100, Some(0))` | The campaign is full even though this buyer has never used the code. |
| `(99, None)` when no customer ID was supplied | Identify the buyer before retrying. An unknown count cannot establish first use. |

If the original submission timed out, check that order first. An exact reserve retry returns the current state even after expiry or a rule edit. A `Released` receipt means the slot is free for a new order. Retrying the old order cannot reopen it.

## Remove expired single-use codes after review

Use this procedure for individually issued codes with `usage_limit = Some(1)`. The 100-slot `WELCOME10` promotion stays out of this cleanup. Any usage row, including a released reservation, preserves the rule for history.

1. Call `load_expired_cleanup_snapshot(tx, store, 50)`. Show the reviewer the store, database cutoff `server_now_sec` and each candidate’s coupon ID, instance ID and revision. Save the approved set and cutoff together.
2. Start a new `READ COMMITTED` transaction. Call `lock_and_verify_cleanup_candidates` with that store, cutoff and exact approved set. Keep the transaction open.
3. For a durable MCP host, reconstruct the command from the verified rows and original cutoff. Consume the matching approval through `baskrel-access-postgres` in this transaction. Keep denial and rollback evidence available if execution fails.
4. Call `cleanup_expired_candidates` with the verified set. Compare `deleted_ids` to the approved IDs. Commit the deletion, approval consumption and successful execution evidence together. The report’s `retained_referenced` counts referenced expired single-use rules across the store at that cutoff.

If a candidate was replaced, edited or acquired a usage row, roll back the whole batch and request review of a fresh snapshot. For example, recreating coupon 102 at revision 1 changes its instance ID even if the code looks identical. The [reviewed cleanup API](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons-postgres/src/cleanup.rs) rejects the old approval target. The background sweeper skips locked rules and cannot guarantee the exact reviewed set.

## Verify a replay

From the Core root with [PostgreSQL tools](../postgres.md), run the [usage lifecycle tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons-postgres/tests/usage.rs).

```sh
cargo +stable test --locked -p baskrel-coupons
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-coupons-postgres --all-features
```

Check the concurrent customer and global limits in `usage`, the replaced-instance rollback in `tiers_and_cleanup` and the approval checks in `mcp`.
