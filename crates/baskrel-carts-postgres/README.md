# Private customer cart selections

Use this adapter to resume a customer’s selections across requests. Personal and company purchases have separate carts. Run `migrate(pool)` before enabling the adapter. The [migration](migrations/0001_carts.sql) uses PostgreSQL 15 or newer so a personal cart has a unique owner even when the company and membership IDs are both null.

1. Start a transaction. Reauthorize the signed-in customer and any selected company membership. Derive `Owner` from trusted server records. Keep the identifiers stable, positive and never reused. A new membership after revocation must get a new ID.
2. Call `load`. A missing cart has revision zero. Each distinct variant has one quantity expressed in thousandths. Validate units, eligibility, stock, tiers and current pricing in the application on each use. This adapter stores no prices, grants, offers, stock holds or payment data. Configurable recipes need distinct identities and their own storage.
3. Bind the form to the selected context and revision. Two different carts can have the same revision. Under the same authorization locks, call `replace` with the expected revision and the entire desired selection. Remove an item by omitting it. Submit an empty map to clear the cart. Even an empty cart retains a monotonically increasing revision.
4. Commit before acknowledging a write. On failure roll back. On conflict or uncertain delivery, reauthorize and reload before asking the shopper to retry. Never resubmit stale selections with a newer revision.

The caller owns access checks, expiry and retention policy. Do not delete empty revision records while that owner can still submit a stale form. Never copy a retired membership's selection to a replacement membership.

Run `scripts/check-postgres.sh -p baskrel-carts-postgres` from the workspace root for the [cart tests](tests/carts.rs). The script creates a temporary test cluster.
