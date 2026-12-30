# Publish product metadata from a guest offer

Use `baskrel-seo` in the application that serves your public products. Start with the same public price, stock decision, language and photos that a signed-out visitor sees. The local Storefront sample has no SEO administration screen.

## Ask your assistant

This needs [staff tools](../operations/staff-mcp.md), with the [SEO tools](../../reference/discovery/tools.md) registered by your application. The starter has none. They show the metadata your application supplies for a route.

```text
What title, description and canonical address does /products/travel-mug have now?
```

## Render one offer

From the Core root, create a temporary binary using the current checkout. This avoids changing your shop while testing the result.

```sh
core="$PWD"
work="$(mktemp -d)"
cargo +stable new --vcs none "$work/metadata"
cd "$work/metadata"
cargo +stable add --path "$core/crates/baskrel-seo"
```

Replace `src/main.rs` with this program.

```rust
use baskrel_seo::{Offer, Page, Product};

fn main() -> Result<(), baskrel_seo::Error> {
    let canonical = "https://shop.example/products/mug".to_owned();
    let page = Page {
        title: "Travel mug | North Shop".into(),
        description: "A steel travel mug with a fitted lid. Pick up at North Shop.".into(),
        canonical: canonical.clone(),
        language: "en-CA".into(),
        indexable: true,
        image: Some("https://shop.example/images/mug.webp".into()),
        breadcrumbs: vec![("Drinkware".into(), "https://shop.example/drinkware".into())],
        alternates: vec![],
        product: Some(Product {
            name: "Travel mug".into(),
            offers: vec![Offer {
                url: canonical, price_cents: 1850,
                currency: std::env::args().nth(1).expect("Pass a currency code"),
                available: true,
            }],
        }),
    };
    let head = page.head_for("North Shop")?;
    assert!(head.contains("18.50"));
    assert!(head.contains("InStock"));
    println!("{head}");
    Ok(())
}
```

Enter your store’s three uppercase currency letters when prompted. Choose a currency with two decimal places for this $18.50 example.

```sh
printf 'Currency code: '
read -r currency
cargo +stable run --locked -- "$currency"
```

Find the canonical link, share title and JSON-LD product. Change `available` to `false` and the assertion to `OutOfStock`. Run it again. The offer should change without losing the price. Return to Core with `cd "$core"`.

## Integrate the fragment

Build URLs from a configured HTTPS origin and the published route. Ignore incoming host headers when constructing public metadata. Use a single validated head fragment inside the document’s `<head>`. Keep ordinary imported copy escaped in the rest of the template. Check for a second title, canonical or product emitted by another layer.

When a product only has a company price, omit that offer from public markup. Never use a staff view as fallback for an unavailable guest quote. With multiple variants, use the [structured data contract](../../reference/discovery/schema.md). For a collection route use `Collection` instead of a product.

## Check the result

Compare the server-rendered source in a signed-out browser with the price and stock on the page. Test a restricted SKU, a product with no image and a translated page. Pass only published translations to `alternates`. The current language is included automatically. Check that the [editorial layer](editorial.md) has not changed the canonical to an unrelated route.

Run `cargo +stable test --locked -p baskrel-seo --test output` from Core. If you receive `Error::Origin`, compare the host, scheme and port of the offer and canonical. For `Error::Url`, check normalized URL spelling, fragments and whitespace. An invalid public offer needs correction at the source.
