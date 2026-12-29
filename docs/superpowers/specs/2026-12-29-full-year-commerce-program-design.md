# Full-Year Omnichannel Commerce Program — Baskrel Design

**Date:** 2026-12-29
**Status:** Ready for owner approval (reviewed by internal builder check and independent third-party review)
**Repository:** `baskrel` (public Core workspace)

---

## 1. Intent and Why

Baskrel Core already ships 40 Rust domain and PostgreSQL crates covering scaled-integer arithmetic, quoting, tax math, inventory reservations, orders, payments, gift cards, invoices, receipts, emails, reporting, SEO, passkeys, OAuth, and staff MCP. However, running a real omnichannel specialty retailer (web storefront, B2B/office orders, and in-store point of sale) across a full 12-month operating cycle exposes operational workflows that Core does not yet cover—or that stores currently have to hand-roll outside Core.

This program extends `baskrel` with the missing **optional, opt-in crates and Core extensions** needed to support a full year of omnichannel retail operations cleanly, with high confidence that day-one staff operations will not hit missing primitives, and proves that all participating crates compose end-to-end across upgrades via incremental probes and a full 12-month synthetic workload in `tools/store-check`.

**Boundary rule:** `baskrel` stays 100% generic and store-agnostic. Store-specific policies, templates, tax/shipping schedules, merchant credentials, and private parity data live strictly in downstream store applications.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Close every genuine operational capability gap across web checkout, B2B/office manual orders, in-store POS, documents, communications, and storefront operations using modular, opt-in Cargo crates.
- Keep smaller stores unaffected: every new capability (POS, Moneris adapter, forms, marketing automations, search, rate limiting, catalog feeds, sequence generators) is an optional crate or additive feature that stores omit if unused.
- Preserve every Baskrel architectural invariant: pure domain crates with no SQLx dependency, optional `*-postgres` adapters sharing `baskrel_postgres::transaction`, external I/O outside database transactions, scaled-integer arithmetic, zero password code in Core, passkey-authenticated MCP staff operations, and `0012-compatibility` release safety.
- Deliver the program as **eight separately deliverable waves** (Wave 0 → Wave 7) linked by explicit shared contracts, each planned, implemented TDD-first, and verified separately so working context stays small.
- Pair incremental per-wave upgrade probes with a permanent, anonymized **12-month synthetic retail baseline** in `tools/store-check` proving cross-crate composition, idempotent replay, and Core upgrade safety.

### Non-Goals (Explicitly Out of Scope)
To avoid carrying unused complexity, the following capabilities are intentionally excluded from this program:
- **Payment extras:** Saved card tokenization/vaulting, 3DS challenges, Apple Pay / Google Pay wallets, online pay-for-order links for back-office invoices, live semi-integrated POS card-terminal protocols, and non-line amount-only refunds.
- **Promotion extras:** Multi-coupon stacking in one cart, free-shipping waiver coupons, BOGO/free-item promotions, shareable auto-apply URLs, and scheduled sale date windows.
- **B2B extras:** Per-role or per-customer catalog price override tables, request-a-quote negotiation engines, customer tax-exemption certificate workflows, hide-prices-from-guests modes, and per-role catalog visibility rules (beyond simple hidden/archived catalog flags).
- **POS extras:** Multi-store / multi-register mesh topology, mandatory cash-drawer float/drop enforcement (modeled as optional metadata only), POS-originated shipping or fee lines, and weighed/fractional POS scanning (measured quantities stay supported in core/back-office).
- **Content & storefront extras:** Blog publishing, customer product reviews, visual page builders, arbitrary drag-and-drop form builders, navigation menu managers, outbound webhooks, multilingual localization frameworks, downloadable/grouped/external product types, cross-sells, and international (non-domestic) shipping.

### Anti-Goals (Failure Conditions Even If Tests Pass)
- Any reference to a specific merchant, private repository, private dataset, real SKU, real customer, or merchant credential anywhere in `baskrel` source, migrations, docs, tests, or commit messages.
- Editing any previously released or base-branch shared migration file, or breaking public APIs without following [Decision 012](../../decisions/0012-compatibility.md) (`docs/upgrades/X.Y.Z.json`, deprecation rules, `scripts/check-release.py`).
- Executing payment gateway calls, SMTP/SES sends, or external feed uploads inside an open PostgreSQL transaction.
- Storing plaintext bearer gift-card secrets in durable mail-outbox audit logs.
- Introducing password authentication into Core, a runtime plugin system, global feature flags, database triggers/stored procedures for business rules, or a web-based administrative CRUD dashboard.
- Merging multiple unrelated waves into one monolithic change that obscures review or breaks incremental upgrade verification.

---

## 3. Constraints and Architectural Invariants

1. **Workspace, toolchain & edition:** Target the latest stable Rust (**Rust 1.101.0**, `rust-version = "1.101"` in `[workspace.package]` with `rust-version.workspace = true` across workspace crates), Rust edition 2024, Cargo resolver 3, MIT license, shared workspace version in root `Cargo.toml`, `publish = false`.
2. **Domain / Postgres separation ([Decision 002](../../decisions/0002-postgres.md)):**
   - Pure domain logic and external-provider contracts (payments, mail transport, POS rules, forms, marketing rules, search queries) live in SQLx-free crates (`baskrel-<domain>`).
   - Persistence lives in opt-in `baskrel-<domain>-postgres` adapters, each owning its own PostgreSQL schema (`baskrel_<domain>`) and embedded migration ledger, participating in caller-managed `baskrel_postgres::transaction` calls.
   - Preserve Decision 002's optionality feature matrix (including `baskrel-orders-postgres --no-default-features` without inventory or payments).
   - No triggers or stored procedures for business logic.
3. **Canonical Lock Ordering ([Decision 002](../../decisions/0002-postgres.md), [Decision 009](../../decisions/0009-durable-passkeys.md)):**
   - Transactions spanning multiple adapters acquire locks strictly in this order:
     1. Staff authority / passkey lock order (`store authority` → `account` → `ceremony clock`, per Decision 009) when executing protected staff commands;
     2. Order row (`baskrel_orders`);
     3. Inventory reservation row (`baskrel_inventory`);
     4. Affected stock balances in sorted key order (`baskrel_inventory`);
     5. Dependent operational rows in fixed crate order: `register session` → `coupon usage` → `gift card` → `payment authorization/capture` → `document sequence` → `mail outbox` / `search index`.
   - Every participating adapter returns a replay indicator; the application must verify all participating receipts agree on retry vs. fresh execution.
4. **External I/O & Recovery ([Decision 003](../../decisions/0003-payment-recovery.md), [Decision 004](../../decisions/0004-refund-recovery.md)):**
   - All network calls (payment gateways, email providers, catalog feed uploads) execute **outside** DB transactions using durable pending/outbox rows and idempotent reconciliation.
   - Gateway expiry never resolves an uncertain in-flight operation; reconciliation requires verified final gateway evidence.
5. **Cancellation & Return Integrity ([Decision 006](../../decisions/0006-cancellations.md)):**
   - Cancellation after physical capture is prohibited across all channels (including POS); post-capture reversals must execute as verified physical returns + refunds.
   - Shipping/fee credits never imply merchandise restocking and must enforce cumulative credit bounds so a later cancellation cannot double-credit a line.
6. **Staff Access & Customer Delegation ([Decision 007](../../decisions/0007-staff-access.md)–[Decision 011](../../decisions/0011-customer-delegation.md)):**
   - Register unlock never confers continuing staff authority across operator handovers; every protected command checks current identity, active grants, and exact transaction-bound approval.
   - Customer account suspension/block immediately bumps account revision and invalidates active delegations, OAuth codes/tokens, and company purchasing access under Decision 011.
7. **Compatibility & Release Discipline ([Decision 012](../../decisions/0012-compatibility.md)):**
   - Base all work on `origin/main` (`acf8eb8`, `0.43.0`), preserving its canonical `scripts/check-release.py` and `tools/store-check`.
   - Port stock-correction and stable-interface commits from `codex/baskrel-95` onto `origin/main` (dropping its superseded earlier release checker), bump to `0.44.0`, and ship a canonical `docs/upgrades/0.44.0.json` documenting migrations, behavior changes, and rollback boundaries.
   - Extensible error/input enums use `#[non_exhaustive]`; state/permission/payment enums remain exhaustive.
   - Every wave must pass `cargo +stable fmt --all -- --check`, `cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo +stable test --workspace --locked`, `scripts/check-postgres.sh --workspace --all-features`, `scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features`, `scripts/check-release.py`, and `scripts/check-store.sh`.

---

## 4. Approaches Considered

| Approach | Summary | Trade-Offs | Outcome |
| --- | --- | --- | --- |
| **1. Full Evidence Audit → Slice-by-Slice Build** | Audit all operational slices read-only first, produce a clean generic backlog, then design and build each missing opt-in crate one wave at a time with per-crate tests. | Eliminates blind spots and unused bloat up front, keeps each build small, but relies on isolated crate tests rather than proving full-year cross-crate composition. | Not chosen |
| **2. Vertical Slice Loop (Audit + Build per Area)** | Audit and implement one operational domain end-to-end before inspecting the next. | Reaches first code fastest, but risks rework on shared contracts (`baskrel-orders`, `baskrel-payments-postgres`, `baskrel-cart`) and hides forgotten workflows until late slices. | Not chosen |
| **3. Full Evidence Audit → Wave-by-Wave Build → Incremental & 1-Year Synthetic Replay Proof** | Run the full multi-slice operational audit first to isolate only actually-used workflows, deliver missing opt-in crates cleanly across ordered waves with explicit shared contracts and incremental upgrade probes, and prove full-year composition in `tools/store-check` using an anonymized synthetic 12-month retail baseline. | Adds capstone harness effort in Wave 7, but prevents blind spots, keeps every wave small and reviewable, and leaves permanent automated proof inside `baskrel` that all opt-in crates work together across a full year and across Core upgrades. | **Chosen** |

---

## 5. Settled Decisions & Technical Calls

### Owner-Approved Decisions
1. **Crate boundary:** Optional opt-in crates live in `baskrel` (including reusable concrete adapters such as `baskrel-pos` and `baskrel-payments-moneris`), with zero store-specific references.
2. **Backorders & counter shortfalls (Wave 0):** Keep `baskrel-inventory`'s `on_hand >= reserved >= 0` invariant intact. Track backorders in a separate *unmet fulfillment obligation* ledger (opt-in per offer/channel; default strict), and handle a walk-in counter sale of a physically-present unit already reserved online as an audited `+1` found-stock count + `-1` sale capture so web holds remain protected.
3. **Pick-N fixed-price bundles (Wave 4):** Model as **one parent order line** taxed under the bundle's own tax class, with child SKUs tracked strictly as linked inventory components for atomic reservation/capture/restock (whole-bundle returns only).
4. **Auto-apply tier discount vs. manual coupon precedence (Wave 4):** Explicit numeric priority across multiple matching tiers, and **best single discount wins** between auto-apply tier discount and a manual coupon (tie-breaking to manual coupon).
5. **Gift card cardinality (Waves 2 & 4):** Expand `baskrel-gift-cards-postgres` via additive migration to support both **multi-unit gift card issuance** on one order and **multiple gift cards redeemed** on one order.
6. **Document sequences, cash rounding & store configurability:** Independent sequential counters per document kind (`order`, `invoice`, `credit_note`); opt-in cash rounding policy (e.g. 5¢ rounding, default exact pennies); declarative fail-closed per-tier payment/shipping method eligibility; configurable invoice PDF email triggers; optional crates for inquiry forms, marketing consent/lifecycle triggers, report digests, IPv6 rate limiting, and catalog feeds.

### Engineering Calls Settled After Builder & Third-Party Review (Check While Reading)
- **`baskrel-cart` stays pure numeric and `Copy`:** Custom lines (`Kind::Custom`), bundle parent lines, and manual shipping lines keep pure numeric fields with explicit capability flags (`quantity_bearing`, `discountable`, `returnable`, `stock_bearing`) inside `baskrel-cart`; free-text descriptions/SKUs/labels live in a companion metadata structure/table in `baskrel-orders-postgres` so `Copy` is not broken workspace-wide.
- **Exact per-line coupon reductions flow directly into `baskrel-cart`:** Cart quoting accepts per-line reduction allocations from `baskrel-coupons` directly (rather than redistributing a flat cart total) so taxable line bases and partial refunds stay exact. Authoritative calculation order: quantity/unit price (or bundle fixed price) → single winning promotion (best of tier schedule vs. manual coupon, or audited manual discount override) → taxable fees & shipping → line/subtotal tax → post-tax settlement & opt-in cash rounding (applied solely to the cash tender portion on mixed tenders, leaving `order.totals().gross` exact pennies).
- **Pre-authorization lives in `baskrel-payments` / `baskrel-payments-postgres`:** Durable `Authorization` (`Open | Captured | Voided | Expired`) with pending-request recovery semantics sits alongside captures in the payment layer; `baskrel-orders` retains `net_captured <= order.totals().gross`, so policy-gated over-capture is permitted only after an order revision raises `gross` (within the configured over-capture tolerance). One capture (full or under-capture) closes the authorization.
- **Sans-IO Moneris Gateway XML adapter:** Payment provider trait lives in SQLx-free `baskrel-payments`; `baskrel-payments-moneris` is sans-IO (`http::Request<Vec<u8>>` / `http::Response<Vec<u8>>`, matching `baskrel-oauth` and `baskrel-mcp-http`), targets Canadian Moneris Gateway XML (`ht/index.php` Hosted Tokenization + XML `preauth`, `completion`, `purchasecorrection`, `refund`, and status inquiry), and persists composite `order_id` + `txn_number` provider references.
- **POS settlement, returns & tender reclassification:** POS orders commit atomically on full settlement (holding `Open` with partial capture if split tender #1 succeeds and tender #2 fails, allowing second tender retry or refund of tender #1 before completion). Once physically captured and completed, reversal follows Decision 006 (verified return + refund). Post-sale tender reclassification is strictly an append-only audit/reporting event for manual/cash/external-terminal tenders, preserving original capture identity and refund capacity. Parked counter carts hold **no** inventory reservations until checkout commit.
- **`NoRestock` returns & standalone shipping/fee credits:** `NoRestock` records `Adjustment::Return` with `Disposition::Discard` (or `Quarantine`) in `baskrel-inventory-postgres` rather than skipping inventory history. Standalone shipping/fee credits allow partial or full line-targeted credits bounded by remaining uncredited line amount.
- **Pure `baskrel-mail` + `baskrel-mail-postgres` separation & delivery guarantees:** Mail transport trait and outbox contract live in SQLx-free `baskrel-mail`; outbox persistence lives in `baskrel-mail-postgres`. Delivery guarantee is **at-least-once with caller-supplied idempotency key** (deduplicated where the transport supports it), with **mandatory fresh consent re-check immediately before dispatch** for marketing messages. Gift-card deliveries use one-time claim tokens/URLs or scrubbed/envelope-encrypted payloads so plaintext bearer codes never enter durable audit logs.
- **Auth-agnostic customer accounts & checkout-signup semantics:** `baskrel-customer-accounts-postgres` stores zero passwords or browser sessions; it owns registration profile metadata, tier assignments, approval state, and suspension flags, bumping `account.revision` on block to revoke host sessions and Decision 011 delegations immediately. When a buyer registers into an approval-required tier during checkout, the `Pending` account commits so staff see the request while order acceptance is rejected before inventory reservation or payment capture.
- **Coupon usage lifecycle:** Limited-use coupon reservations lock at order acceptance, commit on completion, and release on cancellation or payment failure (never consumed by parked/abandoned carts).
- **Decoupled search index:** `baskrel-search-postgres` owns an independent denormalized index table updated inside `baskrel_postgres::transaction` (no cross-schema joins to catalog/inventory), supporting configurable PostgreSQL FTS dictionaries (`simple` default; store-selectable e.g. `french`/`english`) and non-superuser extension schemas.

---

## 6. Program Wave Breakdown & Shared Contracts

Waves are separately deliverable increments sharing explicit contracts. Each wave adds its own unit tests, PostgreSQL feature-matrix tests, `docs/upgrades/<version>.json` note, and incremental `store-check` probe where applicable.

### Wave 0 — Foundation, Inventory Backorder Ledger & Core Order Primitives
*Prerequisite wave: establishes the canonical release baseline and shared line/inventory/sequence contracts.*

- **Release baseline & `codex/baskrel-95` port:** Reconcile `main` with `origin/main` (`acf8eb8`), port `codex/baskrel-95`'s stock counts (`load_opening`, `correct`, `stock_history`, `set_channel_blocked`), `#[non_exhaustive]` errors, and stable-interface tests onto `origin/main`'s canonical release checker (`0.44.0` + `docs/upgrades/0.44.0.json`). Ensure `stock_history` corrections never count as sales.
- **Backorder obligation ledger & counter shortfall (`baskrel-inventory`, `baskrel-inventory-postgres`):**
  - Preserve `CHECK (on_hand >= 0)` and `on_hand >= reserved` unconditionally.
  - Add per-offer/channel oversell policy (`Strict` default vs. `AllowBackorder`) backed by a separate `unmet_obligations` ledger that records backordered quantities and allocates incoming restocks explicitly.
  - Add audited counter-shortfall capture (`+N` found-stock count + `-N` sale capture in one atomic movement) so selling a physically present item never steals reserved web stock.
- **Line identity, `Kind::Custom`, manual shipping & per-line coupon allocation (`baskrel-cart`, `baskrel-orders`, `baskrel-orders-postgres`):**
  - Add immutable line IDs, explicit capability flags (`quantity_bearing`, `discountable`, `returnable`, `stock_bearing`), `Kind::Custom` (keeping `baskrel-cart` pure numeric and `Copy`), companion free-text line metadata (`description`, `sku`, `label`) in `baskrel-orders-postgres`, ad-hoc manual freight lines, and multi-component stock-mapping support (preparing for Wave 4 bundles without assuming 1 stock key per line).
  - Accept exact per-line coupon reductions from `baskrel-coupons` directly into `baskrel-cart::quote`.
- **Append-only order notes (`baskrel-orders`, `baskrel-orders-postgres`):** Immutable `Internal` / `CustomerVisible` order note timeline with actor ID and timestamp.
- **Sequential document numbering (`baskrel-sequences-postgres`):** Transactional named counters (`order`, `invoice`, `credit_note`, etc.) with prefix/padding/display formatting, monotonic non-reuse, and migration high-water-mark initialization.
- **Done when:** All workspace, Postgres (`--all-features` and `--no-default-features`), `check-release.py`, and `check-store.sh` checks pass against `origin/main`.

### Wave 1 — Card Authorization Lifecycle, Sans-IO Moneris Adapter & Multi-Jurisdiction Tax
- **Payment provider contracts & durable authorization (`baskrel-payments`, `baskrel-payments-postgres`, `baskrel-orders`):**
  - Introduce SQLx-free `baskrel-payments` containing the provider-agnostic gateway contract (`authorize`, `capture`, `void`, `refund`, `inquire_status`) and composite provider reference type.
  - Add durable `Authorization` records (`Open | Captured | Voided | Expired`) with Decision 003 pending-request/reconciliation semantics in `baskrel-payments-postgres`.
  - Support `CaptureFromAuthorization` (exact, under-capture, and policy-bounded over-capture up to revised `order.totals().gross`), `VoidAuthorization`, expiry alerting (without auto-resolving uncertain captures), and an out-of-transaction status-inquiry reconciliation worker.
- **Sans-IO Moneris Canada adapter (`baskrel-payments-moneris`):** Hosted Tokenization iframe URL/config builder (including cross-window postMessage flags) + Moneris Gateway XML request/response codecs for `preauth`, `completion`, `purchasecorrection`, `refund`, and status inquiry, accepting runtime merchant configuration only.
- **Standalone shipping/fee credits & restock orchestration (`baskrel-orders`, `baskrel-orders-postgres`):** Line-targeted partial/full shipping and fee credits with cumulative credit protection against later cancellation, exact tax credits via `baskrel-tax::Credit`, and atomic `Restock` vs. `NoRestock` (`Disposition::Discard`/`Quarantine`) inventory transitions.
- **Multi-jurisdiction tax schedules (`baskrel-tax-postgres`):** Effective-dated PostgreSQL tax rate schedules keyed by destination jurisdiction (country, province/state, optional postal prefix) and tax class feeding `baskrel-tax`.
- **Done when:** Delayed/under/over-capture, uncertain-capture recovery, void, shipping refund + `NoRestock` audit, multi-province tax resolution, and sans-IO Moneris XML golden tests pass under full workspace and Postgres checks.

### Wave 2 — Packing Slips, Extended Invoices, Mail Outbox & Report Digests
- **Packing slips & extended invoice snapshots (`baskrel-invoices`):** Offline PDF packing-slip renderer plus optional `shipping_phone`, frozen pre-issuance `invoice_note`, and non-sensitive `payment_summary` (card brand + last-4) fields on invoice snapshots.
- **Pure mail contract & PostgreSQL outbox (`baskrel-mail`, `baskrel-mail-postgres`):**
  - `baskrel-mail`: SQLx-free `MailTransport` trait, idempotency-key contract, immutable attachment binding, fresh-consent check hook, and sensitive-payload redaction/claim-token policy.
  - `baskrel-mail-postgres`: transactional outbox written inside `baskrel_postgres::transaction`, consumed post-commit by an idempotent delivery worker with backoff, dead-letter state, delivery audit (scrubbing sensitive payloads), and configurable store triggers (manual on-demand or status-driven PDF invoice dispatch). Ensure order notification contexts support customer tier labels and parent SKU display.
- **Scheduled report digests (`baskrel-reports`, `baskrel-reports-postgres`):** Deterministic period digest scheduler (idempotent period keys) enqueuing rendered report emails into `baskrel-mail-postgres`.
- **Done when:** Packing slip and extended invoice PDFs render deterministically; transactional outbox commits atomically with order actions, respects fresh consent checks, scrubs sensitive payloads from logs, and survives duplicate worker polls cleanly.

### Wave 3 — Point of Sale, Register Sessions & Daily Close Reconciliation
*Prerequisite contract note: before finalizing Wave 3, define the shared coupon-usage reservation and gift-card allocation interfaces (implemented in persistence in Wave 4) so POS counter checkout binds to stable traits.*

- **Register & session lifecycle (`baskrel-pos`, `baskrel-pos-postgres`):**
  - Register/device registry, operator shift state (enforcing Decision 007–010 current-actor verification on every protected command), and register sessions (`Open | Closed`, operator attribution, overdue/multi-day session detection across midnight/DST, optional float & cash movements, optional closing notes, counted vs. expected cash variance).
  - Extend `baskrel-evidence-postgres` key space (or register-scoped close keys) to distinguish register session Z-closes from store business-day closes; post-close adjustments surface as explicit variance entries without mutating archived Z-closes.
- **Counter basket, parked carts, coupons & custom items (`baskrel-pos`, `baskrel-pos-postgres`):**
  - Durable unreserved counter carts (active + parked), barcode/SKU lookup hook, optional customer binding, server-authoritative quoting wired to `baskrel-coupons` (customer-eligible + cashier-authorized codes), `Kind::Custom` items, and audited manual line/cart discount overrides.
- **Multi-tender settlement, cash rounding & reclassification (`baskrel-pos`, `baskrel-payments-postgres`):**
  - Arbitrary N-way tender splits against configurable external-terminal/cash/gift-card/promo tender catalogs, partial split-tender failure recovery (holding order `Open` until settled or first tender refunded), opt-in cash rounding settlement adjustment (cash portion only, default exact pennies), and append-only audit/reporting tender reclassification events.
  - Post-capture reversal strictly executes Decision 006 return + refund with configurable refund tender priority.
- **Gift receipts & Z-close reconciliation (`baskrel-receipts`, `baskrel-reports`):** Price-free `hide_prices` gift-receipt mode in `baskrel-receipts`; register Z-close vs. daily completion/payment report reconciliation dataset contract in `baskrel-reports::close`.
- **Done when:** Full register shift lifecycle (open → barcode + custom item + coupon + split tender + partial failure recovery + cash rounding → park/resume → close across DST/midnight → post-close variance detection → Z-close vs. daily report reconciliation) passes PostgreSQL tests.

### Wave 4 — Persisted Coupons, Multi-Card Gift Cards, Catalog Persistence, Bundles & Add-ons
- **Persisted coupons & administration (`baskrel-coupons-postgres`):**
  - Persist `baskrel-coupons` rules, code lookup, atomic per-user/global usage reservations (reserve at order acceptance, commit on completion, release on cancel/payment failure), auto-apply tier-schedule selector linked to `baskrel-companies` with explicit multi-tier priority and best-single-discount precedence over manual coupons (tie-break to manual), expired single-use coupon cleanup, and staff MCP CRUD.
- **Multi-card gift cards (`baskrel-gift-cards-postgres`):**
  - Additive migration relaxing single-instrument-per-reference and single-reservation-per-order constraints to support multi-unit issuance and multi-card redemption on one order, explicit tax-exempt issuance marker, post-tax tender policy, optional expiry, and secure recipient delivery via `baskrel-mail-postgres` (one-time claim token or scrubbed payload).
- **Catalog persistence, pick-N bundles, fee add-ons & media store (`baskrel-catalog-postgres`, `baskrel-media-store`):**
  - PostgreSQL catalog tables: products, variants, taxonomy attributes, shipping classes, regular/sale prices (`on_sale` strictly `sale_price < regular_price`), curated upsell links, galleries, per-offer selling units & min/max/step bounds (with audited back-office staff override), and optimistic-revision staff MCP CRUD.
  - **Fixed-price pick-N bundles:** Generic bundle definition (`min..=max` total slots, allowed child variants, fixed parent price taxed under parent tax class, atomic child stock reservation/capture/restock across both web and POS channels).
  - **Option-choice fee add-ons & conditional file attachments:** Category/product option groups with per-product fee overrides (emitted as `baskrel-cart::Kind::Fee` with product tax treatment) and conditional attachment binding backed by `baskrel-media-store` (content-addressed local/S3 storage with MIME/size validation and keyed private retrieval).
- **Done when:** Concurrent coupon limit races, tier-vs-manual precedence, multi-unit gift card issuance & multi-card redemption, pick-N bundle concurrent child-stock contention, fee add-on + conditional upload, and staff catalog CRUD pass under `check-postgres.sh`.

### Wave 5 — Customer Accounts, B2B Policy, Inquiry Forms & Lifecycle Automations
- **Customer directory, approval & companies persistence (`baskrel-companies-postgres`, `baskrel-customer-accounts-postgres`):**
  - Persist `baskrel-companies` memberships, invites, and approvals in PostgreSQL (`baskrel-companies-postgres`).
  - Auth-agnostic `baskrel-customer-accounts-postgres`: configurable registration profile fields, tier assignments, approval state machine (`Exempt | Pending | Approved | Disapproved | Unknown`) enforced at login and checkout-signup (committing `Pending` account while blocking order acceptance), account block/unblock with immediate `account.revision` bump revoking host sessions and Decision 011 OAuth/company delegations, and staff MCP directory/approval tools.
- **Declarative per-tier payment & shipping eligibility policy (`baskrel-shipping`, `baskrel-payments`):** Fail-closed eligibility filter mapping customer tier/standing to allowed payment and shipping methods—never bypassing when `<= 1` method remains.
- **Storefront inquiry & lead forms (`baskrel-forms`, `baskrel-forms-postgres`):** Typed inquiry schemas (contact, event, B2B inquiry), pluggable anti-abuse/rate-limit check, persistent triage store (`New | InProgress | Closed`), and mandatory immediate email forwarding via `baskrel-mail-postgres`.
- **Marketing consent & lifecycle automations (`baskrel-marketing`, `baskrel-marketing-postgres`):** Opt-in/unsubscribe consent ledger, idempotent trigger runners for **abandoned cart** (delay + cooldown + conversion attribution), **lapsed-buyer win-back** (inactivity window + weekday schedule), and **recurring anniversary** (single-use coupon minting + expiry cleanup), verified with fresh-consent suppression when unsubscribed between enqueue and dispatch.
- **Done when:** Checkout-signup approval block, immediate suspension revocation across Decision 011 delegations, fail-closed single-method restriction, atomic form store + mail enqueue, and unsubscribe-before-dispatch suppression all pass automated tests.

### Wave 6 — Shipping Zones, Search/Facets, Pattern Redirects, Rate Limiting, CMS & Feeds
- **Multi-zone shipping resolver & pickup (`baskrel-shipping`):** Ordered zone matching (postal wildcard prefix → province/state → country fallback), percentage/clamped flat-rate formulas, local pickup service option, and stateless item/parent shipping-class free-shipping exclusion rules.
- **Decoupled catalog search & facets (`baskrel-search`, `baskrel-search-postgres`):** Independent denormalized PostgreSQL FTS (`unaccent` + configurable dictionary, default `simple`) + trigram fuzzy index updated inside `baskrel_postgres::transaction`, visibility-aware filtering, and multi-facet attribute/tag/availability filtering.
- **Pattern redirects, editorial SEO & sitemap index (`baskrel-seo`, `baskrel-seo-postgres`):** Exact, prefix, and bounded safe-regex redirects (301/302/410) with deterministic precedence and hit counts, editorial SEO/robots/primary-category overrides, and split XML sitemap index generation.
- **Storefront content blocks & scheduled banners/popups (`baskrel-template-mcp`, `baskrel-templates-postgres`):** Storefront page-block and scheduled announcement/popup document kinds with `start_at`/`end_at` windows and draft preview (`baskrel-previews`).
- **Checkout rate limiting & catalog feeds (`baskrel-rate-limit`, `baskrel-feeds`):** IPv6-safe sliding-window rate limiter (bounded buckets, per-IP and per-session keys, audit metrics) and consent-gated storefront analytics hooks + scheduled merchant catalog feed exporter (CSV/XML/API payload generator with job tracking).
- **Done when:** Overlapping postal-zone precedence, stateless class-exclusion free shipping, decoupled multi-facet search, exact/prefix/regex 301 precedence, scheduled popup windows, IPv6 rate-limit bursts, and catalog feed generation pass all checks.

### Wave 7 — Capstone: Full-Year Synthetic Replay Baseline (`tools/store-check`)
- Maintain **two complementary `store-check` verification tracks** (accounting for `scripts/check-store.sh` building one probe against both compared revisions):
  1. **Continuous historical upgrade track:** Preserve existing `0.43.0`-compatible scenarios plus incremental wave probes across every wave release to verify backward compatibility and migration safety.
  2. **Feature-complete 12-month synthetic baseline:** Establish an anonymized, 100% store-agnostic 12-month specialty-retail workload (invented merchant, SKUs, customers, and staff) composing all participating opt-in crates end-to-end with controlled clocks, durable simulated external effects, crash-between-dispatch-and-ack recovery, and fresh-authorization replay:
     - Web checkout (guest + B2B, checkout-signup approval block, multi-province tax & shipping zones, class-excluded free shipping, tier vs. manual coupon precedence, pick-N bundle, fee add-on with attachment, pre-auth → delayed/under/over capture → partial refund with shipping credit & `NoRestock`/restock, lifecycle triggers with unsubscribe suppression, inquiry forms, pattern 301 redirects, IPv6 rate limiting).
     - Back-office manual orders (mixed catalog + `Kind::Custom` lines, manual freight, internal notes, independent sequential invoice numbering, packing slips, deferred transfer payment, mail outbox dispatch).
     - In-store POS (multi-shift & overnight/DST sessions, barcode + custom items + cashier coupons + split tenders + partial split recovery + cash rounding, audited counter shortfall, tender reclassification audit, gift receipt, immutable Z-close, Z-close vs. daily completion report reconciliation).
     - Compare subsequent candidate revisions against this feature-complete baseline to guarantee zero regressions and zero duplicated side effects on replay.
- **Done when:** Both `store-check` tracks pass cleanly, Decision 002's full Postgres feature matrix passes, and a workspace hygiene scan confirms zero merchant-specific or legacy-platform references anywhere in `baskrel`.

---

## 7. Left to the Builder

Unless overridden during individual wave planning, the builder decides:
- Exact SQL schema names, table/column names, and migration file numbers within each new `baskrel-*-postgres` crate (following [Decision 002](../../decisions/0002-postgres.md)).
- Exact Rust module layout, struct/trait names, error enum variants (`#[non_exhaustive]`), and helper constructors inside each crate.
- Exact MCP tool names and JSON parameter schemas (following `baskrel-mcp` and `baskrel-access` conventions).
- Concrete `MailTransport`, S3 storage, and HTTP test doubles for `baskrel-payments-moneris` and `baskrel-mail-postgres`.
- Invented synthetic merchant identity, product catalog, and calendar timeline for the Wave 7 `tools/store-check` baseline (subject to the zero-merchant-reference rule).
