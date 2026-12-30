# Make a PDF invoice and change its layout

You’ll generate a bilingual invoice for a fictional coffee and tea order. Then you’ll print a second version with a different heading and footer while keeping the order amounts unchanged.

Start at the root of a [Baskrel Core checkout](stock-decision.md#open-baskrel-core) with stable Rust, a POSIX shell and a PDF viewer. The first build may download dependencies. You won’t need a store, customer data or a mail account.

## Render the sample

Run these commands in one terminal. The example sends a PDF to standard output. The `>` directs those bytes into a new file.

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable run --locked -p baskrel-invoices --example invoice > "$demo/original.pdf"
printf '%s\n' "$demo/original.pdf"
```

Open the printed path in your PDF viewer. Find **INV-2026-023** at the top and order **ORD-0456** next to the customer details. The sample seller is Atelier Étoile. Check that the accents in the seller name and product descriptions are readable.

[Open the generated invoice](../images/original.pdf) to compare your result.

## Check the credit

Read the amount column on the right. Start with the coffee. The customer bought a quarter kilogram at $28.00 per kilogram, so the line should show $7.00.

| Invoice entry | Calculation | Amount |
| --- | --- | ---: |
| Coffee | 0.25 × $28.00 | $7.00 |
| Tea | 2 × $6.25 | $12.50 |
| Subtotal | $7.00 + $12.50 | $19.50 |
| Credit | Deduct $1.50 once | −$1.50 |
| Total | $19.50 − $1.50 | **$18.00** |

Look below the total for the bilingual thank-you message. That’s the part you’ll change.

## Work on your own copy

Create a small project alongside the PDF and copy the [sample program](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-invoices/examples/invoice.rs) into it. Only the newly generated project is edited.

```sh
cargo +stable new --vcs none "$demo/coffee-invoice"
cd "$demo/coffee-invoice"
cargo +stable add --path "$core/crates/baskrel-invoices"
cp "$core/crates/baskrel-invoices/examples/invoice.rs" src/main.rs
pwd
```

Open `src/main.rs` in the directory printed by `pwd`. Find `let snapshot = Snapshot`. The amount fields hold cents. The two lines carry 700 and 1,250, the adjustment is −150 and the total is 1,800. Leave the snapshot intact.

## Give the invoice a new heading

Replace the entire `let template = Template { ... };` block with the following code. The assertion checks the line amounts against the subtotal and the adjusted subtotal against the total before rendering.

```rust
    assert!(snapshot.itemized_reconciles());

    let template = Template {
        title: "Cafe invoice".into(),
        footer: Some("Bring this invoice to the pickup counter.".into()),
        ..Template::default()
    };
```

Save the file, then write to a different path so you can compare both documents.

```sh
cargo +stable run --locked > "$demo/pickup.pdf"
printf '%s\n' "$demo/pickup.pdf"
```

## Compare the two invoices

Open `pickup.pdf` beside `original.pdf`. The new heading should start with **CAFE INVOICE**. The footer invites the customer to bring the invoice to the pickup counter. Both versions should still show the same invoice number, product amounts, credit and **$18.00** total.

You’ve changed the presentation of a synthetic order. In a live store, keep the issued snapshot and approved layout together so a reprint can reproduce the original.

```sh
cd "$core"
```

Both files remain in the temporary directory until it is cleared. For the step that happens before an invoice is issued, [calculate a discounted basket](quote.md).

[Compare the customized pickup invoice](../images/pickup.pdf) with the original. The heading and footer change while the settled amounts stay the same.
