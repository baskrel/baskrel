# Open a two-product shop from a CSV

You’ll build a fresh pickup catalogue and see the difference between counting stock and offering it for sale. Use a POSIX shell and the [Storefront CLI](pickup.md#create-a-fresh-store). Stop any previous preview first. This exercise creates a new project in a temporary folder.

## Create the source file

```sh
work="$(mktemp -d)"
cd "$work"
cat > stock.csv <<'CSV'
Type,SKU,Name,Published,Visibility in catalog,Short description,In stock?,Stock,Regular price,Categories
simple,mug-12,Travel mug,1,visible,"Steel, 350 mL",1,3,18.50,Drinkware
simple,cap-1,Field cap,1,visible,,0,4,26,Apparel
simple,bag-3,Sample bag,-1,visible,,1,9,12.00,Travel
CSV
```

We have three rows. The bag is a draft. The cap has four units, but we have paused its sale.

## Inspect the import

```sh
baskrel new counter
cd counter
baskrel import woocommerce ../stock.csv --dry-run --json
```

A new store starts empty. In the preview, find `rows`, `products` and `skipped`. You should see **3 rows, 2 products** and a draft on row 4. The header counts as row 1. Run `baskrel doctor --json`. The shop still has zero products because this was a preview.

## Put the catalogue in the shop

```sh
baskrel import woocommerce ../stock.csv
baskrel doctor --json
baskrel dev
```

Check for two products and a passed checkout probe. When your process prints the URL, open it. Find **Travel mug**, open the product and check that the comma in “Steel, 350 mL” survived. Add two mugs. Your cart should total **$37.00**.

## Read the stock behind the page

From a second terminal run both requests while the preview stays open.

```sh
curl -fsS 'http://127.0.0.1:4317/stock?sku=mug-12'
curl -fsS 'http://127.0.0.1:4317/stock?sku=cap-1'
```

The mug still has three online units because you haven’t checked out. The cap shows four on hand and zero online.

In the cart, select **Continue shopping**. Find **Field cap** and check that its button says **Sold out**. Search for `bag-3`. You should see **No matching products**.

Select **Cart**, then **Checkout** and **Place demo order**. Check the receipt for two mugs at $37.00 in total. Repeat the first stock request. Expect one mug remaining. Stop the preview with Ctrl+C.

You’ve used all three controls independently. Publication kept the bag private, the stock flag kept the cap visible but unavailable, and checkout reduced the mug count. Use the [field reference](../reference/storefront/csv.md) to prepare a larger file.
