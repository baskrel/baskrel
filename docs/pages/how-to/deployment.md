# Prepare a store for deployment

Keep the Storefront preview local. The native server listens on `127.0.0.1:4317`. The [Podman and Docker setup](storefront/start.md) publishes only that host address. Preserve the loopback mapping even though the app also checks the request host. GitHub Pages can serve these docs, but it cannot run Rust checkout or PostgreSQL. To serve customers, deploy a store application with its own hosting, authentication and operational controls.

## Define what will go live

List the public routes, staff actions, fulfilment options and external providers. Assign an owner to each. If the goal is a catalogue only, leave checkout disabled until it has passed a full rehearsal.

Review the [Core components](../reference/crates.md) used by the application. Remove demo stock assumptions and sample prices. Verify currency, tax policy, stock holds and pickup capacity against the store’s own rules. Compare a sample of imported SKUs with the source system.

Read [what you must supply to keep a store secure](../explanation/security.md), and plan who will [run background work](operations/scheduled-work.md). Both are easy to miss, because a shop can seem to work while no mail is leaving.

## Rehearse in staging

1. Pin [one reviewed Core revision](upgrade.md). Build the store from its committed lockfile. For a Rust application run `cargo +stable test --locked --workspace` and `cargo +stable build --release --locked` from its root.
2. Set up the application’s HTTPS origin, sessions and access checks. Keep secrets out of source and browser responses. Confirm that a shopper cannot call staff actions and that a revoked account loses access.
3. Restore a representative database into isolated staging with outbound mail and live payment dispatch disabled. Apply the selected [adapter migrations](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0002-postgres.md#installation) there. Test the restricted runtime role separately from the migration owner.
4. Have two shoppers request the final unit. Verify only the permitted quantity sells. Repeat the accepted command and check that there is still one order and one stock movement.
5. Use provider test accounts to rehearse a timeout, retry and refund. Verify [reconciliation](../explanation/recovery.md) against the provider before issuing another charge. Compare the receipt, remaining inventory and daily report.

## Cut over with a recovery plan

Record the running revision, backup location, last order and outstanding provider attempts. Agree on who can pause orders and who can restore service. Prove a restore using the production database’s backup tools. Check the upgrade notes for migrations that prevent running the older binary.

Pause old writers before the final transfer. Reconcile orders received since the rehearsal, obtain approval for real-data migrations and run the approved steps. Verify a known product, a stock lookup and a controlled order before opening traffic. Monitor rejected checkouts, unresolved payments, stock discrepancies and delivery failures.

If totals disagree, pause new writes and preserve the evidence. Follow the reviewed rollback plan. Reconcile orders and provider activity since the backup before resuming sales.
