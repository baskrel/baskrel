# Runnable examples

The Core workspace includes six Cargo example targets. Commands assume the workspace root and the stable Rust toolchain. Use fictional data and disposable databases.

## Shared charge and loose goods

[Run the grouped consumer test](../how-to/products/grouped.md) to check a CAD 2.70 sale, a CAD 1.10 credit and two stock movements without a payment provider. This is a PostgreSQL integration test, not a Cargo example target.

## Channel availability

```sh
cargo +stable run --locked -p baskrel-catalog --example channel_availability
```

[Source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog/examples/channel_availability.rs) · No database or service required.

The program prints three views of a travel mug. At one unit the register shows `InStock` and online shows `OutOfStock`. At zero both show `OutOfStock`. At two both show `InStock`. The channel restriction leaves the observed count unchanged.

## Invoice PDF

```sh
cargo +stable run --locked -p baskrel-invoices --example invoice > invoice.pdf
```

[Source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-invoices/examples/invoice.rs) · The program writes binary PDF data to stdout. Shell redirection creates or replaces `invoice.pdf`.

The synthetic invoice has two lines, a $19.50 subtotal, a $1.50 credit and a $18.00 total.

## Pickup orders

[Source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/examples/pickup_store.rs) · Requires `BASKREL_TEST_DATABASE_URL` pointing to a **fresh, disposable PostgreSQL database**. Both invocations run migrations. The first creates a schema and commits orders. Never use a store database.

```sh
cargo +stable run --locked -p baskrel-orders-postgres --example pickup_store -- seed
cargo +stable run --locked -p baskrel-orders-postgres --example pickup_store
```

The `seed` argument creates `pickup.tickets` and records orders 1 and 2. It is valid only once per fresh database. Omitting it verifies previously seeded records. Both invocations compare revision-zero totals to orders reloaded through the adapter. A successful check exits silently apart from Cargo diagnostics.

| Counter | Quantity | Unit price | Total with 5% tax |
| --- | --- | --- | --- |
| East | 1 box | $10.00 | $10.50 |
| West | 2 boxes | $9.00 | $18.90 |

## Mixed web checkout

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --test grouped
```

The [integration tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-checkout-postgres/tests/grouped.rs) use a [shared synthetic basket](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-checkout-postgres/examples/grouped_checkout/case.rs), not a separate Cargo example target. Choice 2 or 3 costs CAD 1.00, plus CAD 0.50 loose, with zero tax and one combined hold of 2,000 thousandths. The tests also cover reapproval at CAD 1.51, rollback, competing orders and 32 retry attempts with seed 16407.

## Mixed counter checkout

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos grouped_counter
```

The [counter test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos-postgres/tests/grouped_counter/mod.rs) sells the same CAD 1.50 basket. It compares web and POS receipts, stock, discounts, tax and returns in four cases (seed 1652027), including odd-cent nested kits. It retries credits and a separately confirmed cash refund. See [the register procedure](../how-to/selling/grouped-pos.md).

## Variant checkout

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --example variant_checkout
```

[Source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-checkout-postgres/examples/variant_checkout.rs) · Runs the guest and saved-cart checkout test harness with disposable PostgreSQL.

## Staff registry

```sh
cargo +stable run --locked -p baskrel-staff-postgres --features inventory --example staff
```

[Source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-staff-postgres/examples/staff.rs) · Builds a single typed registry and exits silently on success. To exercise the same integration with a software passkey and disposable PostgreSQL, follow [connect staff tools](../how-to/operations/staff-mcp.md#check-a-denial-and-an-approval). The store supplies its browser, assignments and provider integration.

## MCP upload fixture

```sh
cargo +stable build --locked -p baskrel-mcp --features uploads --example codex-upload
```

[Source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/examples/codex-upload.rs) · Requires the `uploads` feature. The command builds a test executable. The [offline probe](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/UPLOADS.md#optional-offline-verification-with-codex) supplies the expected 68-byte PNG and checks tool calls and replay rejection.

The executable takes the fixture path as its first argument and reads requests on stdin. Its test identity, 60-second session and fixed target 42 are specific to the fixture. It is unsuitable for staff access.
