# Staff MCP tools and owner approval policy

Proposed design for [#60](https://github.com/baskrel/baskrel/issues/60), [#49](https://github.com/baskrel/baskrel/issues/49), [#72](https://github.com/baskrel/baskrel/issues/72) and [#81](https://github.com/baskrel/baskrel/issues/81). [#36](https://github.com/baskrel/baskrel/issues/36) supplies the catalogue and inventory precedent. Baseline `59e2e7c`.

## Intent

Staff should be able to do their daily work through an authenticated assistant without a separate administration dashboard. A store owner chooses when staff need an extra prompt. Core keeps the same limits on who can act, what they can see and which decisions require a passkey across all routes to a business effect.

Start with the shared approval policy and the order and payment workflows. Extend that same contract to tax and shipping, accounts and order mail, then reports. These are independently testable additions to the Core libraries. The store supplies its trusted browser, registered client, assignment rules, providers and business data. Keep public shopping, customer delegation, the starter stock connector and guide search separate.

## Approaches

| Decision | Options considered | Choice and reason |
| --- | --- | --- |
| Owner policy | A file is easy to deploy with a single worker. PostgreSQL supports live changes and a common audit history across workers. | PostgreSQL overrides with Rust defaults. The owner can change one action without deploying the store. |
| Reading an order | Splitting every field group into a tool costs extra calls. A single filtered order tool makes it hard to distinguish an omitted history from an empty one. | Hybrid. Filter everyday fields on the order and require separate tools and grants for payment history and internal notes. |
| Confirmation | Requiring a passkey for every change slows routine work. A yes/no prompt alone cannot independently verify a financial action. | Three tiers, with a mandatory Passkey minimum for protected actions. |
| Order credits | A stricter rule could require Passkey whenever a change creates a refund obligation. | A credit changes the order. Returning money requires a separate Passkey operation. Owners can raise the tier on commercial edits. |

## Authority and policy

A grant answers **who may do this**. The tier answers **what must happen before it runs**. Both apply on every call, including retries. The same person can hold several profiles but uses one at a time. Preserve [Decisions 007](../../decisions/0007-staff-access.md), [008](../../decisions/0008-staff-integration.md), [009](../../decisions/0009-durable-passkeys.md) and [010](../../decisions/0010-staff-oauth.md).

| Tier | Staff experience | Execution rule |
| --- | --- | --- |
| Routine | The requested action runs immediately. | Check live grants, scope, terms and revisions under lock. |
| Ask | The MCP client asks the person whether to proceed with the exact action. | Only an explicit affirmative answer can resume it once. A negative answer, dismissal or expiry leaves business state unchanged. |
| Passkey | The store asks the original staff member to review and sign with their passkey outside MCP. | MCP can only propose. Verify fresh, single-use evidence against the exact current command. |

The proposed names replace Confirm with Ask and Auth with Passkey. Existing Rust `Protection::Confirm` retains its meaning of independent approval.

**Defaults for new stores**

In a new store, every configurable action starts at Routine, including reads, note writes, fulfilment, editing a paid order, creating a credit, unpaid cancellation, resending mail, changing tax and shipping settings and running reports. Owners may select Routine, Ask or Passkey per action. The Routine default grants no permission.

**Mandatory Passkey actions**

Moving or recording money, managing payment attempts (including recovery), customer deletion or erasure and security policy changes always require Passkey. This includes granting access and changing approval policy itself. Preserve the existing independent ceremonies for sign-in, profile switches and recovery. Read-only balances, payment history and simulations do not manage attempts. Every refund needs its own approval, even immediately after a cancellation or return.

Keep distinct `CancelUnpaid` and `CancelCommitted` grants. This design retains the earlier Passkey requirement for financially committed cancellations. Unpaid cancellations follow the later default of Routine. A normal order edit that creates the same amount of credit stays configurable. A cancellation cannot be encoded as an edit that bypasses its checks.

### Owner changes and upgrades

The following implementation choices are proposed for review. They preserve the agreed approval rules for both new and existing stores.

- In the authenticated staff integration, use a closed catalogue of stable business action codes. Every registered path maps to one or more actions in trusted Rust. Use the strongest applicable tier and require every grant for compound effects. Detect unknown codes, conflicting aliases and missing definitions before serving traffic. Reject unclassified actions.
- Store a policy revision per store and only non-default overrides keyed by store and action, with changes audited by actor, time, old value, new value and revision. Serialize under the existing store authority lock. Missing overrides use the defaults only for an initialized policy. An unreadable, inconsistent or uninitialized policy blocks protected staff traffic.
- Proposed owner tools are `policy.list`, `policy.set` and `policy.reset`. List effective tiers, defaults, fixed status and revision. Use Passkey for changes and resets. Set or reset one action at the reviewed revision. Treat policy management as a structural administration operation like directory management. Require both the active Admin profile and an independently verified store-owner binding. Check both on discovery, invocation, review and execution. Provision the binding explicitly at installation or adoption through the store’s verified owner process. A sole administrator can complete this step without self-assigning a new grant. Never infer ownership from the first Admin record or change fixed Admin business grants. Reject changes to fixed actions. Altering policy never grants a business permission.
- Bind the policy revision to all pending business requests. On a policy write, consume its own approval and atomically invalidate competing proposals and prompts under the old revision. Reject stale retries even when the new tier is lower. A fresh request uses the new policy. Retain completed receipts.
- Keep the current two-level API compatible. Introduce an explicit three-tier decision for participating staff hosts. At adoption, map existing protected effects to Passkey overrides before switching traffic, preserving stricter store rules. Require an explicit mapping for custom actions. Do not infer new grants. Keep existing paths on their original protection until the host switches them together. Disable any parallel route that would skip the shared policy.

## Shared implementation contract

Keep the pure decision in `baskrel-access` and persistence in `baskrel-access-postgres`. Extend admission and execution for a trusted, versioned policy. Apply the decision inside the authority before releasing a permit. A check only in `tools/list` or a wrapper around a routine handler would leave other dispatch paths inconsistent. Maintain the existing legacy API for callers outside this opt-in staff surface.

Follow the existing optional MCP modules. Use one closed staff command and permission mapping per store, with stable durable codes and versioned command terms. `Registry<C, S>` and `Gateway<C>` require compatible types. Provide a working composition example and test that adapts at least two domain tool sets into a single registry, authority and session. Reuse the domain preparers, prerequisite checks, scope checks and projections. A host can select only the modules it uses. Do not require a new OAuth scope, parallel sessions or a universal administrator grant.

1. Authenticate store, person, client and active profile. Check discovery and direct invocation independently, including prerequisite grants through `Registry::require`. Unknown and hidden tools have the same result before record loading. Validate bounded arguments and reject unknown or duplicate keys. The model cannot supply a trusted identity, grants, tier, proof, provider outcome or clock.
2. Lock the store authority, then the business records in domain order. For a passkey submission, acquire the store authority, passkey account and ceremony clock locks in that order before locking business records, as in Decision 009. Recheck time, current access, ownership, field scope and version after acquiring locks. Missing and inaccessible records have the same public error.
3. Build the exact typed intent from trusted data. Include the store, action, target, expected revisions, material terms and stable command identity. Stage sensitive text in restricted, expiring storage if it must survive a round trip. Bind an immutable versioned reference, keep raw content out of access snapshots, receipts and logs, and discard abandoned material.
4. A read-only preview is available for changes. Use the same preparation, action grant and disclosure rules as execution, including any raised protection on the data read. A preview creates no business request, reservation, payment, mail or execution permit. Routine can execute directly. Ask and Passkey always show the material consequences before execution. Refuse if required terms cannot be disclosed to the reviewer.
5. Commit execution, approval consumption where applicable, idempotent receipt, audit and any queued effect together. Make external calls only after commit. On an uncertain result reconcile by the original business identity, rechecking current access before disclosing a receipt. Never repeat a financial dispatch on an MCP retry. Retain denial evidence across rollback without recording arguments or customer content.

**Retry identity.** Require a bounded, opaque `request_key` for each new business mutation, chosen by the client before submission and retained across retries. Keep it separate from the RPC ID and the store-wide command ID. Under the store lock bind the key to the originating actor, client, session, action, canonical input and server-issued command identity. Preserve this association across approval steps. Check it before allocating a second ID or applying ordinary stale-version checks. A matching retry after a lost reply returns the pending state or original permitted receipt. Changed terms or a different binding fail. A deliberate second operation needs a new key. A key conveys no authority. Do not re-execute an expired pending request on retry.

### Ask through the MCP client

Extend [the existing HTTP subset](../../../crates/baskrel-mcp-http/README.md) with [form elicitation](https://modelcontextprotocol.io/specification/2026-07-28/client/elicitation) for [multi-round tool calls](https://modelcontextprotocol.io/specification/2026-07-28/server/tools). Check the advertised capability on each request. A client without form support cannot run an Ask action. Explain that requirement without executing or silently reducing protection.

Return `input_required` with a server-written summary and a required boolean question without a positive default. Return an opaque `requestState` for a short-lived server record. Release all locks. The client retries the same call with a new RPC ID, the state and `inputResponses`. Require acceptance **and** true. A model-supplied tool argument such as `confirmed=true` is invalid.

Bind the one-use response to the original store, session, person, client, tool, typed arguments, command, policy revision and deadline. Reload and compare under lock. Reject changed terms, switched profiles, replay and cross-worker double submission. Discard a declined request. Expire abandoned prompts within the existing request limits. Ask relies on the registered client presenting the question to the user. It can never satisfy Passkey.

**Prompt disclosure.** Ask to read a protected field before revealing its value. For example, “Show the balance change for order 820?” contains no balance. If a write review needs that field, obtain the required read approval first, then show the exact proposed change and ask for the separate write decision. Bind the preview to the same session, command and versions. Invalidate it on change. Never use a read approval to execute a write or insert untrusted note text as instructions.

### Passkey on the store site

Return `approval_required` after saving the pending binding. Keep the challenge and proof private. The trusted host resolves an independent one-use reference, authenticates the original reviewer, rebuilds the command for `review_for_approval`, shows the current allowed terms and obtains WebAuthn proof. Release locks while the person considers the request. Claim the ceremony separately, then revalidate and execute under the [shared transaction protocol](../../../crates/baskrel-access-postgres/README.md). A declined, expired or changed proposal has no effect.

When the owner requires a passkey for a read, the requesting session must still be able to receive the permitted result. Use an opaque correlation reference distinct from the challenge for a session-bound result lookup. The lookup reveals only status until approved. Recheck scope, policy and the reviewed data version on delivery and release a protected read once. Discard stale results. Never cache a transferable permit. A committed payment request can still be pending at the provider.

## Orders and payments (#60)

### Read grants

A warehouse worker asking for order 820 can see the three items to pack. A support worker with `ReadTotals` and `ReadBalance` also sees the CAD 45.00 total and CAD 25.00 due. Neither gets notes or payment history from that lookup, even if separately authorized. Answer “Show order 820 with its balance and notes” by combining only the permitted calls. Never describe omitted data as absent, paid, zero or empty.

| Proposed tool | Required grants | Permitted result |
| --- | --- | --- |
| `orders.list` | `ListOrders` | Scoped headers, number, status, dates, channel, revision, line count and next cursor. Optional amounts follow field grants. |
| `orders.get` | `ReadOrder` | One scoped order, line IDs, product labels, choices, quantities, status and fulfilment progress. Optional groups below. |
| `orders.list_notes` | `ReadOrder` and `ReadCustomerNotes` | Only notes marked customer-visible. |
| `orders.list_internal_notes` | `ReadOrder` and `ReadInternalNotes` | Internal notes only. Do not disclose their existence or count elsewhere. |
| `payments.get_balance` | `ReadOrder` and `ReadBalance` | Currency, amount due, settled or refundable and pending indicators. |
| `payments.list` | `ReadOrder` and `ReadPaymentHistory` | Scoped attempts, authorizations, original capture links, amounts, currency, times and states. No credentials, payment instruments, raw provider references or messages. |

- `ReadTotals` adds unit prices, charges, discounts, tax and order totals. `ReadBalance` adds the balance summary. Expose captured and refunded transaction details only in payment history. `ReadCustomer`, `ReadShippingAddress` and `ReadBillingAddress` independently add the relevant current order snapshot groups on detail. Exclude erased fields, address history and staff identity. No fallbacks to the customer's current profile. Require the same grant and tier for each use of the same data across tools.
- Resolve by an explicit ID or order number, never by guessing the meaning of digits. Use [store-scoped queries](../../../crates/baskrel-orders-postgres/src/query.rs) and the locked order for changes. Check the parent before reaching ID-only notes, lines or payment APIs. Apply assignment and location constraints before counting or paging. Supply a scoped query when `list_orders` alone cannot enforce those predicates. Bind cursors to the store, profile, filters and ordering.
- Omit unauthorized optional fields. Reject explicit requests for unauthorized fields, including filters for customer, balance or pending payment, before querying. A dedicated grant never grants access to the underlying order by itself. Scope, filter and project each row before serialization. Use `Field::Restricted` for individual gated fields and `Field::Untrusted` for dynamic strings. The current output is flat. Use bounded, prefiltered JSON text for row collections following the catalogue precedent. Generate structured content and text from the same projection.
- Keep the registry's closed, required scalar schemas. Use bounded decimal text for revisions including zero, large identifiers and cursors. Use exact scaled amounts and quantities, named currencies and units. Page multi-row results and reject oversized inputs. Treat all stored text as data, including apparent instructions in notes.

### Mutations and preview

The names below are proposed. Each listed operation has a distinct grant unless explicitly shared. Existing-order actions require order access plus the fields needed to evaluate their consequences. Scope creation to the destination store and authorized channel. Keep tool permission fixed at registration, as required by `Call::decide`. Supply distinct cancellation tools and verify eligibility server-side.

| Operation | Grant | Terms and effects |
| --- | --- | --- |
| `orders.create` | `CreateOrder` | Server-priced reviewed quote, customer scope, choices, channel and allocation. Accept and reserve together where applicable. No collection. |
| `orders.add_note`, `orders.add_internal_note` | `AddCustomerNote`, `AddInternalNote` | Fixed audience per tool, immutable text and note ID. Check reviewed order revision. Append once without dispatching mail. |
| `orders.edit`, `orders.credit_charge` | `EditOrder`, `CreditCharge` | Typed add, reduce or substitute using reviewed line IDs, choices, prices and stock links. Credit a shipping or fee line separately. Show quantity, stock, tax, total and balance changes. |
| `orders.advance`, `orders.complete` | `AdvanceFulfilment` plus the configured transition grant, or `CompleteOrder` respectively | Check policy and progress revision for a stage change. Completion uses the commercial order rules, including a settled balance and no outstanding payment. |
| `orders.return` | `ReturnOrder` | Completed order, exact line, received quantity, disposition, stock revision and verified physical evidence. Honour bundle and POS constraints. Never infer restock or refund from a credit. |
| `orders.cancel_unpaid`, `orders.cancel_committed` | `CancelUnpaid`, `CancelCommitted` | Check the classification below. Show reason, released holds, credits and any unresolved payment. No implicit void, refund or notification. |
| `payments.record_manual`, `payments.authorize`, `payments.capture`, `payments.void` | `RecordManualPayment`, `AuthorizePayment`, `CapturePayment`, `VoidPayment` | Passkey for each. Bind reviewed amount, currency, tender, account and applicable authorization. A void targets the exact unused hold. |
| `payments.refund`, `payments.recover` | `Refund`, `RecoverPayment` | Passkey for each. Refund an exact amount against one original tender. Recovery requests an inquiry against one original attempt. |

Keep register sales on the [existing POS return and partial-sale paths](../../pages/how-to/selling/pos-returns.md) so tender allocation, gift cards and drawer accounting stay together. Reject register-specific mutations through ordinary order tools. Authorized order reads and register reconciliation still cover counter sales.

Use a read-only preview mode for proposed changes with the specific tool's terms. Use `Order::preview` where applicable and show stock or provider effects separately. A change request carries the reviewed revisions. Derive prices, server IDs, actor, timestamps, trusted reservation mapping and policy from the host. A replay of a command must use the same business ID. A changed request under the same ID is a conflict.

For cancellation, reuse the financial checks in [unpaid expiry](../../../crates/baskrel-orders-postgres/src/unpaid.rs) without its age or reason restrictions. An eligible open order with no recorded money, open authorization or pending payment operation is unpaid. Any prior payment, even fully refunded, open hold or unresolved attempt selects committed. If evidence is incomplete, stop. Reclassify under lock at preview, request, independent review and execution. A new hold or payment invalidates the prior terms even if the order revision is unchanged. Never switch the requested grant automatically. Use [paired cancellation](../../decisions/0006-cancellations.md) for held stock. Abort on inconsistent allocations or prior physical capture. Require appropriate store coordination for multiple reservations.

A CAD 45.00 order with CAD 20.00 collected leaves CAD 20.00 refundable after a committed cancellation. A fully paid CAD 45.00 order reduced to CAD 30.00 instead creates CAD 15.00 credit under the ordinary edit tier. Neither operation sends money. Refund requires the original capture, outstanding credit, remaining tender capacity, destination and independent approval. Respect [capture](../../decisions/0003-payment-recovery.md) and [refund recovery](../../decisions/0004-refund-recovery.md). Only trusted provider evidence can resolve an attempt. A timeout stays pending. A late success cannot reopen stock or trigger another charge. Existing background reconciliation of approved attempts remains separate from staff-initiated recovery.

## Applying the same rules elsewhere

### Catalogue and stock (#36)

Reuse the shipped `catalog.list_products`, `catalog.list_variants`, `catalog.get_variant`, `catalog.list_categories` and `inventory.get_stock`. Preserve `Browse`, single-product `Read`, independent `ReadStock` and location restrictions. Include existing tools in the policy mapping without duplicating them. Check the inventory, catalogue, SEO, coupon, account and template registrations for aliases with the same effect. Never remove a domain prerequisite to make an operation Routine.

### Tax and shipping (#49)

- Give tax schedule listing and resolution a read grant. Separate grants for defining, retiring, deleting future schedules and CSV import and export. Preview the normalized jurisdiction, class, effective window, codes, rates and changed rows. Compare the reviewed schedule under the tax scope lock. Retire and define a replacement atomically. Keep accepted order tax snapshots intact.
- Tax schedules currently have no store key. Follow [Decision 002](../../decisions/0002-postgres.md) and use the isolated store database in the staff transaction. Leave tax tools unavailable for shared unscoped tax data until an adapter can enforce store separation. Never infer it from the caller's tax class.
- Give shipping settings separate read and replace grants. Use the existing per-store `load` and `save` revision over currency, ordered zones, services, rates and exclusions. A full replacement requires full visibility. Show what disappears. Allow creation only against known absence. Reject stale revisions.

### Accounts and order mail (#72, shared with #60)

- Extend the six account tools with registration, profile editing, tier definition and profile field definition. Grant each separately. Validate active definitions, scope profile fields, retain registration idempotency and compare the current account revision. Apply permitted edits to the complete locked profile so omitted fields survive. Stop if retaining an inactive value requires review. Show changes to tier rules without silently reassigning existing customers.
- Proposed boundary for customer standing follows the distinction between applying a rule and changing it. Registration, approval, blocking, unblocking and assigning an existing tier apply the current policy and are configurable. A change to the rules for access, such as enabling or removing a tier’s approval requirement, requires Passkey. Preserve existing stricter settings at adoption. If a host exposes customer erasure it requires Passkey. A general deletion engine is outside these issues.
- Separate `mail.status`, `mail.delivery_audit`, `mail.requeue`, `mail.resend`, `mail.get_invoice_trigger` and `mail.set_invoice_trigger` with individual grants. Order entry points share the exact mail policy and command. Require a trusted store/order/outbox association for “Did the receipt for order 820 send?” and recheck it against the scoped outbox record. No guessing from subject text or recipient. Return timestamps and safe delivery states without bodies, addresses, attachments, provider payloads or links.
- Requeue only an eligible, unscrubbed dead letter. A second copy after successful delivery requires a new, idempotent enqueue to a verified destination. Never duplicate a live attempt. Verify that the original state, intended document and recipient have not changed. Use a checked compare-and-write for trigger updates including first creation. Dispatch through the worker after commit.

### Reports and exports (#81)

- Separate listing, running a named saved report, saving a revision, CSV export, managing digest schedules, stock availability, catalogue feed export and register reconciliation. Require source grants in addition to task grants. A report grant cannot reveal otherwise restricted information.
- Resolve saved keys and revisions in the authenticated store, with periods and currency from trusted store rules. Revalidate the definition against current field access before fetching facts. Use `Schema::validate` and `Schema::run` with the same allowlist for display, grouping, hidden filters, sort keys and calculation operands. Deny the whole request if any referenced field is forbidden. Apply record scope before aggregation. Keep internal notes and payment history out of general reports.
- Build CSV from the same authorized table. Use scoped expiry for downloadable artifacts. Check feed price and stock visibility, inventory location and channel, and full register/day scope before reconciliation. Preserve discrepancies. Reconciliation reads do not authorize archival or financial operations.
- The host supplies datasets, schedule-to-report bindings and authorized recipients. Bind each schedule version to the staff member and profile that authorized that version. Before each run and delivery check the current assignment, scope, relevant grants, report revision and access of every recipient. Use a durable schedule authorization without retaining a session or bearer. Pause on revocation, changed terms or missing evidence until an authorized operator reviews and saves a new version. A schedule cannot substitute for an interactive approval on a future action requiring one.

## Delivery and verification

The builder chooses final tool names, Rust types, grant numbers, bounded page sizes and module layout. Preserve the distinctions, fixed minimums and failure behaviour above. Keep deployments opt-in. Update the compatibility record and versioned upgrade note with shipped changes under [Decision 012](../../decisions/0012-compatibility.md). Use additive migrations and a new minor version. Stop old workers before activation, invalidate outstanding old requests and verify policy mappings. An older worker cannot enforce the new policy. Keep staff traffic stopped during rollback until compatible policy and schema are restored and pending effects are reconciled.

### Dedicated documentation subagent

The implementation plan must assign a **separate documentation subagent** once tool contracts stabilize. Give it the agreed policy, final schemas, compatibility mapping and observed success, denial and stale-request examples. It owns the user-facing Markdown and navigation. Implementation owners retain Rust tool descriptions, behavioural fixtures, migrations and the shared upgrade note. The documentation subagent checks those inputs for consistency and reports discrepancies to their owners.

- Amend or link the staff decisions, root and affected crate READMEs. Update the staff MCP, access, OAuth and passkey guides, the permissions explanation, tool and HTTP references, prompt catalogue and WooCommerce map. Replace synthetic examples where real tools ship. Explain legacy `Protection::Confirm`, owner upgrades and unsupported clients.
- Update the affected selling, product, operations and reporting guides linked by the issues, plus the [public guide](../../guide/public/staff-and-shopping-agents.md). Check Storefront wording without suggesting the starter exposes authenticated staff tools. Keep the guide server read-only.
- Exercise one natural-language question per workflow through [guide search and read](../../../tools/guide-mcp/README.md), verify examples against disposable fixtures, run the guide checks and documentation build, and return the changed paths and verification results. The integration owner waits for this agent, resolves findings and checks the combined change before completion.

### Acceptance examples

Use failing behavioural tests first with synthetic records, two workers and disposable PostgreSQL as appropriate. Keep cases bounded. Do not test prose.

1. Verify identical scope in discovery and direct calls, cross-store denial, no unauthorized record loading, matching redaction in both output formats and refusal of hidden filters and calculated fields. Show that a warehouse lookup cannot leak an internal note, customer address or payment history.
2. Have the owner elevate shipping replacement to Ask and change an account profile under Ask. Exercise yes, no, timeout, unsupported client, stale revision, changed policy and two competing responses. Only one valid affirmative response can write. Reject attempts to downgrade fixed Passkey actions.
3. Read order 820, preview a cancellation and require independent approval with no change before commit. Race it against a new authorization, stock capture and profile revocation. Verify ordinary credit creation, a separately approved refund, duplicate delivery and uncertain provider outcomes. Include a protected read and a migrated legacy action.
4. Show a tax rate, preview an owner-elevated change and detect a competing edit. Check shipping replacements, preserved hidden profile fields, cross-store mail IDs, duplicate resend and dead-letter eligibility. Run yesterday's saved report, then revoke a hidden input field and refuse the report, CSV and digest.
5. Test a sole owner adopting the policy, an Admin without ownership, a read protected independently from a write, a lost Routine creation reply, register return refusal, customer standing versus security rules and a digest whose authorizing profile was revoked.
6. Check release notes, guide examples, workspace and disposable database suites and the unrounded CI coverage threshold. Before rollout the host validates its actual MCP client, consent UI, passkey devices and recovery procedures.
