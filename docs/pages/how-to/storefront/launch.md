# Go from demo to a real shop in five steps

Use this guide to plan the path from the sample shop to a shop that serves customers. Steps 1 to 4 work on your own computer with the starter. Step 5 is development work that the starter leaves to you.

**Know the limit first.** The starter is a local preview. Its checkout offers a morning or afternoon pickup window and takes no payment. It uses CAD and has no sign-in, delivery, tax calculation or email. Run natively, it listens only on `127.0.0.1`, as long as `BASKREL_CONTAINER` is not set to `1`. The container sets it and listens on `0.0.0.0:4317` inside, so publish it only to your own computer with `-p 127.0.0.1:4317:4317`. Do not put it on the internet as it is.

## Ask your assistant

This needs a local client connected to [guide search](../guide.md) for the first prompt and to the [read-only stock connector](stock-agent.md) for the second.

```text
Search the Baskrel guide for how to move from WooCommerce. Read the matching page and list what I should rehearse before switching over.
```

```text
How many units of SKU woo-beanie can a shopper order online right now, and how many are held for walk-ins?
```

`woo-beanie` is in the sample catalogue. In your own shop, use one of your SKUs.

## 1. Try the sample

[Run the demo](start.md#try-the-woocommerce-demo-with-podman-or-docker) and [place a pickup order](../../tutorials/pickup.md). Decide whether pickup of counted items matches how you sell. If you need delivery, variations on one page or online payment, plan for [Core](../integrate.md) work now.

## 2. Load your own products

Prepare a [supported CSV](../../reference/storefront/csv.md) and create a separate shop from it.

```sh
baskrel new my-shop --import /absolute/path/to/products.csv
cd my-shop
baskrel doctor --json
```

Compare the product count with the items you intend to sell. A shop that already runs elsewhere needs [a migration plan](migrate.md) too.

## 3. Make it yours

[Change the theme](../theme.md) and [add your stock rules](custom.md). The footer says this is a local demo, and the checkout page says no payment is taken. Keep those words until they stop being true.

## 4. Rehearse on your computer

Run `baskrel dev`, order a known item and compare the stock before and after. [Let two shoppers try for the last units](../../tutorials/last-unit.md). Then [back up and restore the shop](../backup.md). A restore you have never run is not a recovery plan.

## 5. Build what a live shop needs

| A live shop needs | Where to start | Who builds or supplies it |
| --- | --- | --- |
| Hosting and HTTPS | [Deployment](../deployment.md) | You |
| Card payments | [Payments](../selling/payments.md). The one provider adapter is [Moneris for Canada](../selling/moneris.md). | Your application and provider |
| Tax | [Dated tax rates](../selling/tax.md) | You supply the rates |
| Delivery | [Zones](../selling/shipping-zones.md) and [rates](../selling/shipping-rates.md) | Your application. Carrier rates come from your carrier. |
| Durable orders, payments and refunds | [Integrate Core](../integrate.md) | Your application |
| Customer and staff access | [Accounts](../operations/accounts.md) and [staff access](../operations/staff-access.md) | Your application supplies the sign-in pages |
| Order email | [Mail queue](../operations/mail.md) | You supply the mail provider |
| Old addresses | [Redirects](../discovery/redirects.md) | Your application |
| Terms, privacy notice and local rules | Your adviser | You |

Each row is a separate piece of work. Finish with the [staging rehearsal and cutover plan](../deployment.md#rehearse-in-staging). Keep your old shop taking orders until that rehearsal passes.
