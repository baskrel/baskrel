# Baskrel Store for shops with their own rules

## Which language opens on the Baskrel Store homepage and how can I switch languages?

The homepage opens in English unless your browser lists French as its preferred language. Canadian French and other regional varieties of French open the French page. Choose FR or EN in the header to switch languages. Bookmark the page you choose to open it directly next time.

## How can my coding agent create a Rust storefront from the WooCommerce sample and verify stock?

Use the Baskrel CLI to start a local demo store. Your coding agent needs terminal access, Git, stable Rust via rustup and network access for the first build. Review the public source and get permission before installing software. No store credentials, model or payment account are needed.

1. Install the CLI once with `cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel`.
2. From a fresh parent directory run `baskrel new my-store`, then `cd my-store`. Inside an existing project skip creation. Read `AGENTS.md`.
3. Run `baskrel doctor --json`. Check the exit status and import report. A fresh demo should have `products=18` and `checkout=passed`. If successful, run `baskrel dev` in a separate terminal. For automation use both `--json` and `--non-interactive` on each Baskrel command.
4. Wait for your process to announce `http://127.0.0.1:4317/`. If the port is busy, stop setup without querying or stopping the other service.
5. On a fresh store, check that `GET /products.json` returns 18 pickup items. Check `GET /stock?sku=woo-beanie` for `on_hand=3`, `online=2` and `walk_ins=1`. Existing stores can have prior orders or different products. Report the actual values and preserve the store.

Leave the requested preview running. Return the URL, project directory, product count, storage mode, stock and any unverified checks. Ctrl+C stops the shop. On Unix with PostgreSQL server tools installed together, the local database restores stock and order numbers for the same CSV. New projects without those tools run in memory and reset on restart. Browser sessions and carts end on restart.

## How can my coding agent verify the local shop and its read-only MCP tool?

In another terminal at the project root, use Node.js 22+ and npm. Run `cd mcp`, then `npm ci --ignore-scripts --no-audit --no-fund` and `node check.mjs`. Compare the tool’s `get_stock` result for the beanie to `/stock?sku=woo-beanie`. Try `node check.mjs woo-tshirt` for a second item. A fresh T-shirt has three units, all available online.

If Node.js or npm is unavailable, report the HTTP counts and mark MCP as unverified. The probe works without a model, AI subscription or client registration.

## What do I need to manage my store by conversation?

You need an AI subscription that supports your store’s Model Context Protocol (MCP) connector, plus your own staff profile. Check options such as Claude, ChatGPT or Gemini Enterprise with your team. Available tools depend on your plan, region, workspace settings and store permissions. Connect your assistant and ask what it can do with your access. You manage day-to-day operations in the conversation without opening an admin dashboard.

Try asking why an item is unavailable online, even if you can see it on the shelf. Your assistant can check the selected size and identify a hold. Ask for a preview before making changes. The store checks your permissions for every action. Sensitive changes can require a separate passkey confirmation in the browser.

## Where can I get the source code?

Start with the Baskrel Storefront template above for a working shop. For the underlying MIT-licensed Rust libraries, run `git clone https://github.com/baskrel/baskrel.git`, then `cd baskrel`. Baskrel Core includes examples, tests and optional PostgreSQL adapters.

## Can I try the Rust libraries without an AI subscription?

Yes. From a Baskrel Core checkout, run `cargo +stable run --locked -p baskrel-catalog --example channel_availability` with stable Rust installed through rustup. The example uses a fictional travel mug. It shows why the last unit can be available at the register while online sales are on hold. You can run it without a database, credentials or AI subscription. The guide tools only search documentation. A developer must connect a store application to work with real orders.

## How do I build my first store and verify that my assistant reads live stock?

If asked to test checkout, add one beanie to the cart in the running demo. Cart edits leave stock unchanged. Choose a pickup window and confirm a demo order. Repeat the stock check. A fresh sample now has two beanies on hand, one online and one for walk-ins.

For a disposable checkout, stop your preview before placing the order and run `cargo +stable run --locked -- import-demo` from the project root. This disposable mode resets on restart.

To ask in conversation, choose a client that can start a local MCP process, such as Claude Code, Codex CLI or Gemini CLI. Review `mcp/README.md` and get permission before registering the connector. Check your plan and workspace permissions. A chat interface that asks for a remote connector URL needs a separately hosted and authenticated service. Keep the demo local. It has no staff tools.

## How can I import a WooCommerce CSV?

The official WooCommerce sample in `fixtures/woocommerce-products.csv` has 25 rows. The storefront lists 11 simple products and seven variations. Two variable parent rows supply categories. One hidden product, two downloads, a group and an external product are excluded. Five sale prices apply. The sample has no counts or currency, so Baskrel assigns three demo units per SKU and treats prices as CAD.

For your own file, run `baskrel import woocommerce PATH --dry-run --json` and review the result. Try `tests/legacy.csv` for a compatible example. Custom files need published, visible simple products with unique SKUs, one flat category, whole stock counts and regular CAD prices. Variations, sale prices and simulated stock are special handling for the exact official sample. Keep store exports out of Git.

To use a validated file, repeat the import without `--dry-run` and restart the server. The store keeps a copy under `local/`. It refuses to overwrite a different copy. Run `baskrel import demo` to reselect the sample and restart. Previous order histories are preserved.

## How do I move from WooCommerce?

To evaluate a WooCommerce migration, try the buying rules your store depends on, such as keeping the last unit available for walk-ins. Your team can adapt the Rust storefront and choose Core components for pricing, reservations and orders. A live store also needs durable storage, access controls and payment integration.

For a broader import, a separate catalogue migration tool can transfer products, variations, categories, prices, stock and gallery references. It sits outside the template and Core. Compare the original URLs and search metadata, then review uncertain redirects. Check custom extensions, coupons and order history separately. Rehearse orders, payments and restoration before switching over.

## How do stores handle different buying rules?

A supplier sells by the case to approved buyers. A neighbourhood shop sells loose goods by weight. Both need accurate totals, dependable stock holds and a way to correct orders. Baskrel gives their developers shared commerce components in Rust while each store keeps its own buying experience.

## Start with a sale

Choose a product format, quote its price, apply the relevant discounts and taxes, then check availability again before accepting the order. A store can add delivery options, company purchasing or gift cards as its customers need them.

Consider a customer who picks up an order by the counter. If the last item is missing, the store can keep the original sale, record the shortage and propose a replacement. The updated amount due and the money actually refunded stay separate.

## Make the store fit the business

The application selects its components when it is built. It brings its storefront, staff workflows, product data and payment provider. Teams can use the pricing and availability rules on their own or add PostgreSQL storage for shared carts, reservations, orders and payments.

## Give an assistant a specific job

A store can offer tools that let a shopping assistant request a quote or help staff prepare a new invoice design. The store decides which tools each person can use and which actions require human confirmation. Customers complete checkout in the store’s own browser flow.
