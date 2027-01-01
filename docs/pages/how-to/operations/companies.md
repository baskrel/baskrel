# Give a buyer separate personal and company baskets

A buyer works for two companies and also orders for home. Keep all three baskets separate when the buyer switches accounts. This guide uses `baskrel-companies` and `baskrel-companies-postgres` in a custom store. The starter Storefront does not supply a company selector. Your application supplies authentication, private account choices, commercial rules and basket storage.

## Record the agreement

1. Run `baskrel_companies_postgres::migrate` on the migration connection. Choose stable company IDs within the store.
2. In a [transaction](../../reference/transactions.md), build an `Agreement` with a positive ID, revision and validity period. Set `CompanyInput.standing` to `Standing::Active` and `terms` to `Some(agreement)`. Call `upsert_company` with `None` for the first expected revision. Keep the corresponding price and fulfilment rules in your application.
3. [Approve the buyer](company-approval.md) with `Permission::Buy`. A profile field containing a business name establishes no buying rights. Check `ViewInvoices` for invoices, `ApproveOrders` for order approvals and `ManageMembers` for managing members. Each permission is independent.

Use trusted UTC milliseconds. The start of a `Period` is inclusive and its optional end is exclusive. For example, at exactly 14:00 a member valid until 17:00 may still pass `authorize` for `Buy` while `purchase` rejects an agreement ending at 14:00. Use `purchase` to decide whether to offer the terms.

## Review company orders

Run the companies migrator through `0002_company_orders.sql` before granting `Permission::ViewCompanyOrders`. Existing memberships and pending requests keep their permissions. Buying, managing members, approving orders and reading invoices never grant this access.

For [order history](accounts.md#choose-a-company), use the customer ID as the company person ID. Pass `session.company_orders(company_id, membership_id)` to `list_buyer_orders`, `buyer_order`, `buyer_detail` or `buyer_status` for a reviewer. Start a fresh read-committed transaction for each page or lookup. Core checks the account, active company, active membership and explicit permission each time. Commit before returning results. Discard cursors on a context change or denial.

Reviewers can find purchases assigned to the selected company even after the buyer leaves. They cannot see personal orders or another company's orders in that view. Use `session.company` for the member's own purchases, even if they also have review permission.

## Partition the baskets

1. Check [account standing](accounts.md#review-and-resume) and map the authenticated person to `Buyer { store: 3, person: 24 }`. Resolve this mapping on the server. For example, account 11 can identify customer 24 in store 3. Use customer ID 24 for membership lookups and keep the account and customer IDs for account checks and delegation.
2. Offer a deliberate personal choice and the buyer’s eligible companies. Call `list_memberships_for_buyer(tx, 3, 24)` for candidates. It returns revoked and future memberships too. Group them by company so a rejoining buyer sees one choice per company. Check each company with `purchase` before displaying private terms.
3. On every switch, call `purchase(tx, 3, buyer, choice, now_ms)` again. Use the complete `Purchase::scope()` as the private basket key. Retrieve that basket without copying the old basket or prices.

For example, put different quantities of the same item in the three baskets. Switching back should recover the amounts below.

| Selection | Choice | Membership in scope | Quantity |
| --- | --- | --- | --- |
| Home | `Personal` | `None` | 1 |
| Workshop | `Company(7)` | `Some(71)` | 12 |
| Co-op | `Company(8)` | `Some(82)` | 6 |

The scope includes the buyer and choice as well as the membership ID. A colleague in company 7 gets a different basket. If buyer 24 leaves and rejoins under membership 93, open a separate basket. Keep basket contents and private prices out of public listings and shared caches.

Use `Purchase::commercial()` to resolve the agreement and company and membership revisions. Personal purchases return `None`. Recalculate prices, discounts and fulfilment for the selected basket. For new quotes, set [`RoundAt::Subtotal`](../../reference/selling/tax-calculation.md) explicitly.

This program has a company record but no approved membership for the buyer. It needs no database.

```rust
use baskrel_companies::{Agreement, Buyer, Choice, Company, Directory, Period, Standing};

fn main() {
    let terms = Agreement {
        id: 5,
        revision: 1,
        validity: Period { from_ms: 0, until_ms: Some(2_000) },
    };
    let workshop = [Company {
        store: 3,
        id: 7,
        revision: 1,
        standing: Standing::Active,
        terms: Some(terms),
    }];
    let buyer = Buyer { store: 3, person: 24 };
    // No approved membership has been loaded.
    let directory = Directory::new(&workshop, &[], 1_000);

    let home = directory.purchase(buyer, Choice::Personal).unwrap();
    println!("personal scope: {:?}", home.scope().membership);
    let company = directory.purchase(buyer, Choice::Company(7));
    println!("company without membership: {:?}", company.unwrap_err());
}
```

```text
personal scope: None
company without membership: Access
```

The buyer can still shop for home. The company choice is refused and Core never switches to personal checkout for them.

## Reject an out-of-date review

Keep the reviewed `Purchase` server-side alongside the basket and quote the buyer accepted. At order acceptance, verify the session first and call `checkout(tx, 3, buyer, choice, reviewed, now_ms)` in the transaction committing the order. For company purchases, `checkout` takes shared locks on the company and its memberships. The earlier `purchase` call reads a snapshot without holding those locks. The supplied `now_ms` stays fixed during a wait. After waiting, repeat the check with a fresh trusted time before accepting the order. Verify basket contents, quote, stock, required approvals and payment rules separately.

For example, use `load_company` and then `upsert_company` with the current expected revision to change Workshop’s terms after the buyer reviews a price. Even though the basket key stays the same, the old review fails. Keep past orders and their original terms intact.

| Internal result | Safe next step |
| --- | --- |
| `Denied::Changed` | The current purchase is valid but differs from the review. Reload the basket and terms, show the recalculated total and ask again. |
| `Denied::Terms` | Check whether the agreement exists and covers this time. Renew it through an authorized edit before offering those prices again. |
| `Denied::Access` | Check the store, company standing and a single current membership with `Buy`. Suspended companies, revoked access and ambiguous records must fail closed. |

The PostgreSQL adapter wraps these reasons in `Error::Denied`. Keep denial details private. Ask the buyer to choose again without revealing unknown companies or silently switching to personal checkout.

## Check isolation

From the Core repository root, run the [company tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-companies/tests/accounts.rs).

```sh
cargo +stable test --locked -p baskrel-companies --test accounts
```

These check scope separation, conflicting memberships and expired terms. In your application, try the three quantities above, then revoke Workshop access. The old Workshop review must fail and the personal and Co-op baskets should remain separate.
