# Who can buy the last mug?

Your shop has one travel mug left. A customer at the counter can buy it, but the online shop needs to show it as sold out. In this lesson you’ll run a Rust example, follow the mug through a sale and a restock, and check the rule with a test.

## Open Baskrel Core

You’ll need Git and [Rust with rustup](https://rustup.rs/). The example runs entirely in memory. Cargo may need network access on its first run.

From a new working directory, get the source. If you already have a Core checkout, open a terminal at its root and skip the clone.

```sh
git clone https://github.com/baskrel/baskrel.git
cd baskrel
```

Make sure the stable toolchain is installed.

```sh
rustup toolchain install stable --profile minimal
```

## Compare the two channels

Run the catalogue example from the directory containing Core’s `Cargo.lock`.

```sh
cargo +stable run --locked -p baskrel-catalog --example channel_availability
```

Look for these lines after Cargo finishes building.

```text
Travel mug (1 available)
  Online  OutOfStock
    Staff note — last unit kept for walk-ins
  Register  InStock
Travel mug (0 available)
  Online  OutOfStock
  Register  OutOfStock
Travel mug (2 available)
  Online  InStock
  Register  InStock
```

Read the **Online** lines first. The first two answers match, but only one has a staff note. Now check the **Register** lines. The cashier can sell the last mug. After the sale there’s nothing left to sell. When two mugs arrive, both channels can sell again.

## Find the rule

Open [channel_availability.rs](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog/examples/channel_availability.rs) and find `offer`. Follow the first call with `available = 1` and `channel = Channel::Online`.

1. The count is positive, so `stock` is `InStock`.
2. The channel is online and exactly one mug remains, so the shop supplies a `restriction`.
3. In `main`, `effective_status()` returns `OutOfStock`. The shop still has the original observation and the reason for staff.

Trace the same call with `Channel::Register`. The count stays at one. Which condition changes?

## Check your prediction

Run the example’s test.

```sh
cargo +stable test --locked -p baskrel-catalog --example channel_availability
```

Look for `1 passed; 0 failed`. The test checks that the restriction applies only online and leaves the original stock status intact. The example uses three fixed counts, so you can rerun it without changing inventory.

Next, [build a Rust app that pauses backorders](rust-app.md) or [place a demo pickup order](pickup.md) to watch stock change at checkout.
