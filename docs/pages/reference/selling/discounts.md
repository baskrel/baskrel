# Discount selection and limits

The [coupon engine](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons/src/quote.rs) returns exact pre-tax reductions in the input line order. The selected benefit, qualifying spend and discountable merchandise are separate inputs. The store defines how spend is accumulated.

## Benefit types

| `Benefit` | Basis and result |
| --- | --- |
| `Percent(bps)` | 1–10,000 basis points on each eligible line. 1,500 means 15%. |
| `FixedCart(money)` | Up to the specified amount across eligible merchandise. A smaller explicit cap wins. |
| `FixedProduct(money)` | Fixed amount per unit times qualifying quantity, limited by the eligible line value. |
| `StoreCredit` | Requires separate [card authorization](../../how-to/selling/gift-cards.md). `Rule::quote` returns `Unsupported`. |

A cap limits the **total** reduction. A fixed $6.00 cart discount on eligible lines of $10.00 and $20.00 allocates $2.00 and $4.00. A $6.00 per-product discount on one unit of each allocates $6.00 to each before any cap.

For `StoreCredit`, `Rule::credit_limit` returns the smallest of the eligible amount rounded down to whole minor units, the outstanding amount due, the available card balance and any rule cap. A zero result gives `Insufficient`. The rule ID must match the card ID. The calculation places no hold.

## Coming from WooCommerce

| WooCommerce coupon setting | `Rule` field |
| --- | --- |
| Percentage, fixed cart, fixed product | `benefit` |
| Minimum and maximum spend | `minimum`, `maximum` |
| Individual use only | `individual_use` |
| Exclude sale items | `exclude_sale_items` |
| Products and excluded products | `products`, `excluded_products` |
| Categories and excluded categories | `categories`, `excluded_categories` |
| Allowed emails | `recipient_required`. Your application decides whether the shopper matches. |
| Usage limit per coupon and per user | `usage_limit`, `per_customer_limit` |
| Limit usage to X items | `item_limit` |
| Coupon expiry date | `expires_at`, an instant in UTC seconds |
| Allow free shipping | No field |
| Brand restrictions | No brand field. |

The calculation accepts a list of coupons already applied. The PostgreSQL [usage store](#postgresql-edits-and-reservations) records only one per order.

## Rule and customer evidence

[`Rule::new`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons/src/lib.rs) starts with empty lists, no limits and all switches off. A rule needs a positive ID. Fixed benefits and caps must be positive and use the rule currency. Unknown evidence is represented by `None`.

| Rule field | Matching input in `Context` | Condition |
| --- | --- | --- |
| `minimum`, `maximum` | `spend` | Inclusive bounds in the rule currency. Spend and bounds cannot be negative. |
| `expires_at` | `now` | Current UTC seconds must precede the cutoff. |
| `allowed_roles`, `excluded_roles` | `roles` | Any excluded role vetoes a match. A nonempty allow list requires at least one exact match. `Some(&[])` is a known guest. |
| `recipient_required` | `recipient_matches` | Requires `Some(true)` when enabled. |
| `first_order_only` | `first_order` | Requires `Some(true)` when enabled. A customer’s first use of a coupon says nothing about prior orders. |
| `usage_limit`, `per_customer_limit` | `used`, `used_by_customer` | Each configured limit must be positive. Its count must be known and below the limit. |
| `individual_use` | `applied` | Rejects any existing coupon. An existing individual-use coupon also blocks a new one. The same ID cannot appear twice. |

## Which items qualify

Each `Line` requires a unique positive line ID, positive product and variant IDs, a positive quantity in thousandths and a nonnegative exact amount after prior reductions. A quantity of `1500` represents 1.5 units. The amount covers the entire line.

- Product lists match either product or variant ID. An explicit exclusion wins. Category filters use the membership supplied on each line, including any applicable ancestors.
- `exclude_sale_items` requires sale evidence on lines reaching that check. `None` represents unknown evidence. For categories, `Some(&[])` represents known empty membership.
- `item_limit` counts whole units in input order. Eligible fractional quantities with a whole-unit limit return `Unsupported`. A partial share that cannot be represented exactly returns `Arithmetic`.
- `qualifying_bases` includes the item limit but omits the per-product discount clamp. `quote` includes that clamp and returns `NoEligibleItems` for a zero total.

With `item_limit = Some(3)`, two units worth $12.00 together and another two worth $8.00 together give qualifying bases of $12.00 and $4.00. A $5.00 fixed-product rule reduces those lines by $10.00 and $4.00. Changing the row order changes which unit misses the discount.

## Company schedules versus a manual code

A `TierDiscountRule` requires positive schedule, revision and company IDs. The first tier starts at zero. Later thresholds increase strictly in minor units. Each rate is 0–10,000 basis points. The highest threshold at or below the supplied spend determines the rate. A threshold of 10,000 cents at 5% applies at exactly $100.00.

The PostgreSQL `load_discount_candidates` call takes an optional manual coupon ID and an optional company ID. One database snapshot returns the manual rule with its active flag and revision, plus active schedules for that company and currency. A manual currency mismatch gives `UsageError::Conflict`. Membership verification belongs to the host.

[`select_best_tier`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons/src/tier.rs) ranks applicable, positive company discounts by highest priority, then largest exact reduction, then lowest schedule ID. A zero-rate match does not displace a positive discount.

For $100.00, priority 20 at 5% beats priority 10 at 15%. The resulting company reduction is $5.00. `select_winning_discount` compares it with a valid manual quote. A $6.00 code wins. A $5.00 code also wins because **the manual quote wins an exact tie**. Only one winner applies.

## Reasons a code fails

| Error | Evidence to inspect |
| --- | --- |
| `Expired` | Current UTC seconds at or beyond `expires_at`. |
| `Audience` | Roles, exclusions, recipient match and first-order status. Unknown required facts fail. |
| `Spend` | Qualifying spend outside the inclusive minimum and maximum. |
| `Usage` | Missing required count or exhausted limit. |
| `Stacking` | Duplicate use or conflicting individual-use restrictions. |
| `InvalidEvidence` | Currency, duplicate line IDs, quantity or missing classification. |
| `InvalidRule` | Invalid benefit, negative or reversed bounds, zero limit, blank role or zero identifier. |
| `NoEligibleItems` | All merchandise is excluded or reductions sum to zero. |
| `Unsupported` | A stored-value benefit entered the discount path or fractional units met a whole-item limit. |
| `Arithmetic` | A calculation overflowed or a required exact share exceeded the supported precision. |

## PostgreSQL edits and reservations

[`StoredRule`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons-postgres/src/rules.rs) includes the store, instance ID, normalized code, rule, active flag, revision, updating actor and update time in milliseconds. Codes reject control characters. After trimming, the code must occupy 1–64 bytes. ASCII letters are uppercased.

| Operation | Guard |
| --- | --- |
| `upsert_rule` | A new rule takes no expected revision. An edit requires the current revision. |
| `upsert_rule_unexhausted` | Also rejects a changed active global limit at or below the current reserved and committed count. |
| `upsert_rule_checked` | A reviewed edit checks both revision and instance ID. Both must be absent for creation. |
| `deactivate_rule_checked` | Checks both identifiers, switches off the rule and advances its revision. |

[`PgCouponUsageStore`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons-postgres/src/usage_store.rs) binds one reservation to a store and order. A request key contains 1–128 bytes with no control characters or surrounding whitespace. The timestamp `at_ms` is positive and measured in milliseconds.

| State | Counts toward usage | Allowed next action |
| --- | --- | --- |
| `Reserved` | Yes | Commit or release |
| `Committed` | Yes | Replay the matching commit |
| `Released` | No | Replay the matching release |

Reserve replay requires the original store, order, coupon, customer, expected revision and request key. It returns the current state with `replayed = true`. A changed identity gives `Conflict`. A new request can fail with `CustomerRequired`, `UsageLimitExceeded`, `RuleChanged`, `Expired` or `Missing` even after a successful quote.

## Expired rule cleanup

Only rules with a global limit of one, an expiry at or before the cutoff and no usage history qualify. The [reviewed procedure](../../how-to/selling/coupons.md#remove-expired-single-use-codes-after-review) checks all three identifiers in each `CleanupCandidate` and waits for locked rows. It rejects a future cutoff or duplicate coupon IDs.

The background functions skip locked rows. `cleanup_expired_single_use` considers the store. `cleanup_expired_single_use_in_set` restricts the search to supplied coupon and instance pairs with unique coupon IDs. `cleanup_expired_single_use_pairs` accepts distinct instances of one coupon ID and returns the full deleted identities. The two restricted functions count retained references only within the allowed pairs.

See [limited-use coupons](../../how-to/selling/coupons.md) for reservation and release. The [selection tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons/tests/tier_selection.rs) include fractional ties.
