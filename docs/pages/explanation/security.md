# How a store stays secure and what you must supply

Baskrel is a set of libraries. It controls who may do what and records money and stock carefully. It does not run your website, so much of a store's security is still yours. Use this page to see the line between the two.

The starter Storefront is a local preview with a demo checkout. It has no staff accounts and takes no payment. Do not put it on the internet as it is.

## What Core does

| Risk | What Core provides | Learn more |
| --- | --- | --- |
| Guessed or stolen staff passwords | No staff passwords. Staff sign in with [passkeys](../how-to/operations/passkeys.md). | [Passkeys](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-passkeys/README.md) |
| Too much staff access | One active [profile](../how-to/operations/staff-access.md) per session, checked again on each call. | [Permissions](permissions.md) |
| An assistant acting on its own | Ask relies on a registered client to present the decision. Passkey requires separate approval on the trusted site. | [Staff tools](../how-to/operations/staff-mcp.md) |
| Long-lived API keys | Short [OAuth](../how-to/operations/staff-oauth.md) tokens with rotation and revocation. | [OAuth](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-oauth/README.md) |
| Charging or shipping twice | Command IDs, revisions and locked transactions. | [Transactions](../reference/transactions.md) |
| Card numbers on your server | The Moneris adapter takes a temporary token from the provider's hosted field, not a card number. | [Moneris](../how-to/selling/moneris.md) |
| Personal data export, erasure and retention | Per-adapter export and scrub helpers plus optional `baskrel-privacy-postgres` (`export_personal_data`, `erase_personal_data`, `save_retention_policy`, `enforce_retention`) that scrub eligible records while keeping immutable accounting rows and reporting retained records. | [Privacy and retention](../how-to/operations/profile-retention.md) |
| Bursts of checkout or form requests | An in-memory [rate limiter](../how-to/operations/rate-limits.md) and [form checks](../how-to/operations/forms.md). | [Limiter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-rate-limit/src/lib.rs) |

These protections apply only where your application uses them. A route that changes data without calling the access check is not protected by it.

## Why a prompt can expire

A prompt binds one person, client, session, action, policy and set of reviewed terms. The store releases database locks while someone decides. It checks again on return. A new payment hold can change the required cancellation permission. Erasing a note can invalidate a read. Neither requires a new commercial order revision.

Keep the public result reference separate from private review state and passkey evidence. Expire abandoned staged content. Exclude credentials, prompts, customer data and raw tool arguments from logs. See [approval and retry rules](../reference/operations/mcp.md).

## What you must supply

- **HTTPS and a trusted front door.** Core validates HTTPS origins. Your host terminates TLS, rejects unknown host names and sets the client address the rate limiter sees.
- **Web pages.** Sign-in, consent, approval and preview pages need protection against cross-site requests and framing.
- **Customer sign-in.** Core does not authenticate shoppers.
- **Secrets.** Keep provider credentials, OAuth client secrets and database passwords out of source, logs and tool results.
- **Database accounts.** Run the application with a restricted role that does not own the schemas. Keep migration rights separate.
- **Backups and recovery.** Test a [restore](../how-to/backup.md). Arrange how you recover if the only administrator loses their passkey.
- **Audit storage.** The PostgreSQL access adapter saves staff decisions in `baskrel_access.audit`. You restrict who can read it and decide how long to keep it. With in-memory `Access`, drain `take_audit` yourself. Once it is full, requests are refused with `AuditFull`, except signing out and rejecting a proposal.
- **Cleanup.** [Run background work](../how-to/operations/scheduled-work.md) so expired records do not pile up.
- **Email identity.** Set up SPF, DKIM and DMARC for your sending domain with your mail provider.
- **Legal duties.** Privacy notices, cookie consent, card-industry (PCI) scope, requester identity verification, scheduled retention sweeps and cleanup of backups or external systems are yours. To answer "What personal data do we hold for this customer?", call `baskrel_privacy_postgres::export_personal_data` (or the per-adapter `export_*` functions for the adapters your store uses) inside an authorized transaction.

## Card testing

Card testing is a burst of small payment attempts with stolen numbers. Limit checkout attempts by network address and session, and refuse before you reserve stock or contact the provider. Core has no CAPTCHA. Use your provider's fraud controls as well. See [how to limit card testing](../how-to/selling/card-testing.md). If an attack is under way, pause checkout and reconcile unresolved attempts before you resume.

## If something looks wrong

| What you see | First check |
| --- | --- |
| An unexpected staff change | Read the access audit and the record's history. Revoke the person's profile, then their passkey. |
| A lost or stolen staff device | Follow [passkey recovery](../how-to/operations/passkeys.md#recover-safely). |
| Many `RateLimited` denials | Look for a looping client before you raise the limit. |
| `Denied::Proof` or `Denied::Mismatch` | The proof or the reviewed terms did not match. Review the current record again. |
| A suspected flaw in Baskrel | [Report it privately](https://github.com/baskrel/baskrel/blob/main/SECURITY.md). |
