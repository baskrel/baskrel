# Connect a staff assistant to store tools

Use this procedure for authenticated staff operations over the Model Context Protocol (MCP). The sample Storefront stock connector reads public stock. [Guide search](../guide.md) reads documentation. Neither one authorizes order access.

## Ask your assistant

With the corresponding [tools](../../reference/operations/staff-tools.md) enabled, try “What does order number 820 owe? Show customer-visible notes separately.” A packer with only `ReadOrder` can see assigned lines. Support also needs `ReadTotals` and `ReadBalance` to see the CAD 45.00 total and CAD 25.00 due in this example. Seeing notes takes another call and grant. See [more prompts](../../reference/prompts.md).

## Check the client before building the integration

Configure [staff OAuth](staff-oauth.md) for a pre-registered confidential client with S256 PKCE. Use the [stateless HTTP contract](../../reference/operations/mcp.md) for discovery and calls. A client requiring the legacy initialization handshake cannot connect. Test form elicitation on the client before assigning Ask. A client without it receives `-32021` for Ask. Never lower the tier automatically.

## Choose the approval for an action

Use the verified owner’s Admin profile. For example, require a prompt before staff replace shipping rates.

1. Call `policy.list` with `{"after":"","limit":50}`. Find the action code in your store’s mapping and match it to the returned row. Check the default, current tier, fixed flag and revision. Continue after the last code if necessary.
2. Preview `policy.set`. In the example store shipping replacement is action 802. Use the code and revision from your own store.
3. Check the old and new tiers. To apply, change `preview` to `false` and supply a new request key. Review and sign the policy change with your passkey on the store site. Recheck the list. A successful change advances the revision and invalidates previous prompts and result references.
4. With `ReadSettings` and `ReplaceSettings`, [preview the new rates](../selling/shipping-rates.md). Decline a real replacement in a disposable store and verify the settings revision is unchanged. To remove the override use `policy.reset` at the current policy revision and sign separately.

```json
{"action":802,"tier":"ask","expected_revision":"1","preview":true,"request_key":""}
```

All configurable actions start at **Routine** in a new store. They run immediately if authorized. **Ask** requires an explicit yes in the client. **Passkey** requires fresh approval by the original person on the trusted website. Changing a tier grants no access. You cannot lower fixed Passkey actions such as refunds or policy changes.

## Let staff manage variations

Enable `mcp` on `baskrel-catalog-postgres` and register its [catalogue tools](../products/staff-tools.md). Grant `Read` for product and choice lookup, `Browse` for variant details and `UpsertVariant` separately for writes. Grant `ReplaceVariantChoices` only to staff allowed to propose a full replacement. Check the actor’s access to the product, fields and all current and proposed assignments. Bind the full definition and choice revision to the [approval](../products/staff-tools.md#review-a-choice-change). Recheck under lock before execution.

Register inventory separately for `inventory.get_stock` with `ReadStock`. Verify location scope and derive the channel on the server. Try the [variation prompts](../../reference/prompts.md#manage-product-variations) with a read-only profile first. A direct call to an ungranted tool should return `UnknownTool`.

## Build one registry

Start with the [staff example](../../reference/examples.md#staff-registry). It combines policy, catalogue and stock tools with selected orders, refund, account and shipping operations. Compile only the adapters you need. Follow the [feature list](../../reference/features.md#staff-passkeys-and-tools). Use the registered definitions and keep every domain prerequisite when mapping into one closed command, permission and snapshot type with `Registry::extend_mapped`. Include `baskrel_staff_postgres::policy::registry()`.

Map each business effect to a permanent action code. Keep grants distinct even when two routes change the same thing. Apply the strictest tier and all applicable grant checks. Include filtered fields, calculated inputs and any enabled export or delivery path. In `Operation::in_scope`, check the live store, assignment and records before projecting data. Keep dynamic strings labelled as untrusted in both response formats.

## Upgrade the adapters

**Even if you keep the legacy API**, apply each selected adapter’s migrations before deploying updated binaries. Verify the actual runtime roles. Access reads `policies` and `authorities.policy_digest` and reads and inserts `receipts.independent`. Mail workers read `outbox.digest_guard`. Guarded enqueue also updates it. Schedule readers need `digest_schedules.staff`. Writers insert and update that flag and update `authority`. Digest recorders also need row-lock privileges on `digest_runs` for replay. Unpaid sweeps need to read `baskrel_payments.attempts` order IDs and resolved revisions.

## Activate policy for one store

1. Rehearse on a disposable copy. Read all intervening [upgrade notes](https://github.com/baskrel/baskrel/tree/main/docs/upgrades). Never install a candidate. Obtain approval before migrating real data. Back up and stop old staff, payment, digest and mail workers.
2. Run each selected adapter’s embedded migrations on a dedicated connection, including access, passkeys and OAuth. Follow the release order. The staff additions are access `0002_staff_policy.sql`, mail `0004_digest_guard.sql`, reports `0003_digest_authority.sql` and orders `0018_payment_inquiries.sql`. Migrate payments for payment history and recovery. Finish order backfill before serving reads. Review runtime grants on the new tables and columns.
3. Provision [profiles](staff-access.md) and [passkeys](passkeys.md). Independently verify the store owner and bind that person with a current Admin assignment. Even a sole owner can do this without changing fixed Admin grants. Never infer ownership from the first administrator.
4. Set `StoredOperation::catalogue()` identically on every worker. Include exactly one `PolicyList` and one `PolicyChange` code. Use `Policy::new` for a new store. On adoption, pass `Policy::from_legacy` an explicit mapping for every configurable effect, including custom actions. Merge aliases at their strongest previous protection. Carry `Protection::Confirm` over as Passkey. Preserve stricter overrides.
5. In a trusted provisioning transaction call `baskrel_access_postgres::policy::adopt(tx, store, &policy)` once. Migration alone leaves the policy inactive. Discard old business proposals and application handoffs. Switch every equivalent staff route together. Keep old routes disabled. Refuse traffic on missing or inconsistent policy state.

## Wire the gateway

Build one `Gateway<C>` per store and implement [`StaffHost`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-staff-postgres/README.md) in trusted code. Use `mcp_with_policy` for adopted stores. The two-level `mcp` route remains for legacy stores. Never retry a failure through the other route.

Lock the store authority first. Derive record scope, prices, stock mappings, deadlines and provider evidence on the server. Put private terms in expiring restricted storage. Bind their immutable versions in the command. Release locks before waiting for a person. Rebuild under lock for review, execution and result delivery. Commit the receipt, approval consumption, local effect and queued work together. Call providers only after commit.

In the isolated example database, run `staff::install_private_inputs` once after Core migrations. Limit the application to insert, select and delete on that table. Run `staff::expire_private_inputs` regularly, even while idle. In this example protected inputs expire at session end or after 120 seconds, whichever comes first. A successful write removes its staged input immediately. Supply trusted scope resolvers with `Store::new(...).with_commerce(...)`. Use `Store::approve` for the post-commit refund dispatch identity. The payment ID differs from the staff command ID. The example has no provider connection or payment inquiry handler.

For grouped offerings, register `catalog.get_grouped`, `catalog.replace_grouped` and `catalog.pause_grouped` only with handlers that enforce the complete current scope. Grant catalogue Read separately from ReplaceGrouped and DeactivateBundle; replacement and pause also require Read. Map grouped replacement to the same policy effect as the equivalent bundle edit, and grouped pause to the bundle deactivation effect. Preserve the highest protection across aliases during adoption. Bind the submitted definition, every referenced revision and the observed parent revision to review; rebuild them after waiting. The example restricts physical locations and stock variants as well as catalogue variants. A host with different stock keys must resolve and authorize those keys itself.

For a lost reply, retry the original mutation and request key. The gateway returns its existing receipt only after current authority and scope checks; it does not repeat the edit or pause. A paused offering is readable but not sellable. Reopening it requires a separately designed authorized route; these tools do not reactivate it. See [grouped offerings](../products/bundles.md#manage-a-grouped-offering-through-staff-mcp).

The example binds the entire resolved product and location assignment to grouped requests. If any assignment changes, even an unrelated one, it denies receipt recovery rather than assuming the original scope still applies. Reconcile the saved operation through an authorized administrative process. Stores can use a narrower binding only if they can recheck every original resource without disclosing restricted terms.

## Review a change and recover a lost reply

A preview uses the real permissions and revisions without a business write. If a balance is protected, ask to show the change without including the amount. Approving that read only permits disclosure. Present the exact terms for a separate write decision where required.

For Ask, [answer the form](../../reference/operations/mcp.md#answer-an-ask-prompt) with a new RPC ID. For Passkey, [review independently](passkeys.md). After a Passkey disclosure for a mutation, retry the original call unchanged with its original key to advance to the write. For an approved standalone read use `requests.result` once.

After a lost reply use the same client, session, arguments and request key. Expect the pending decision or original permitted receipt. A changed, declined or expired proposal cannot run under that key. Reconcile the outcome before starting a new operation. A local `committed` receipt does not establish payment settlement.

For a tool that accepts a selected file, use the [single-use attachment workflow](agent-uploads.md). It requires a trusted client and a separate staging handler.

## Check a denial and an approval

```sh
cargo +stable test --locked -p baskrel-mcp --all-features --test tools
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-staff-postgres --all-features --test http
```

Sign in with a support profile. Verify the refund tool is absent and direct invocation is denied. Switch to a returns profile and repeat. Expect `approval_required` and an unchanged payment balance. Complete confirmation separately. If discovery changes but the old client still works, verify rotation and live authority checks before enabling staff traffic.

Verify that another Admin cannot discover or call the owner tools. Try replacing rates without full visibility, using a stale order preview after a new authorization, and retrieving a protected note after erasure. All must fail without disclosing protected data. Test actual client form support, passkey devices, consent and recovery before rollout.

## Roll back with traffic stopped

Keep staff, payment, mail and digest traffic stopped. Older workers cannot enforce active policy, guard scheduled deliveries or handle pending inquiries. Preserve later writes and reconcile receipts, pending provider attempts, inquiries and queued messages. Restore compatible schema, policy, workers and credentials together following the release notes. Invalidate stale sessions and approvals, verify access and only then resume. Never clear the policy row to enable legacy dispatch.
