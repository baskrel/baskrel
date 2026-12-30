# Private customer cart selections

Use this adapter to resume a customer’s selections across requests. Personal and company purchases have separate carts. Run `migrate(pool)` before enabling the adapter. The [migration](migrations/0001_carts.sql) uses PostgreSQL 15 or newer so a personal cart has a unique owner even when the company and membership IDs are both null.

Before upgrading, back up the database and stop older readers and writers. Run `migrate(pool)` through [migration 0002](migrations/0002_selected_lines.sql) and deploy compatible readers and writers together. Old lines keep their quantities and use the variant ID as their line ID.

1. Start a transaction. Reauthorize the signed-in customer and any selected company membership. Derive `Owner` from trusted server records. Keep the identifiers stable, positive and never reused. A new membership after revocation must get a new ID.
2. Call `load` for plain carts with one quantity per variant. Use `load_selected` for configured or mixed carts. It preserves line IDs, order and complete choices even when two sizes share a variant. Quantities are in thousandths. A missing cart has revision zero. Validate choices, units, eligibility, stock, tiers and current pricing in the application on each use. This adapter stores no prices, grants, offers, stock holds or payment data.
3. Bind the form to the selected context and revision. Two different carts can have the same revision. Under the same authorization locks, pass the expected revision and the complete new cart to `replace` for plain maps or `replace_selected` for ordered items. Omit an item to remove it. An empty replacement clears the cart and advances its revision. If any line has choices, `load` and a current-revision `replace` return `Error::SelectionsRequired`, even on a clear. Roll back and use `load_selected` and `replace_selected`.
4. Commit before acknowledging a write. On failure roll back. On conflict or uncertain delivery, reauthorize and reload before asking the shopper to retry. Never resubmit stale selections with a newer revision.

The caller owns access checks, expiry and retention policy. Do not delete empty revision records while that owner can still submit a stale form. Never copy a retired membership's selection to a replacement membership.

Run `scripts/check-postgres.sh -p baskrel-carts-postgres` from the workspace root for the [cart tests](tests/carts.rs). The script creates a temporary test cluster.
