# Make product choices easy to understand

A useful product page answers three questions. What will I get? What will it cost? Can I buy it here?

## What does the page for product 41 say?

Ask a connected staff assistant for the saved short and long descriptions of product 41. A store can also save a description for each variant and a purchase note for the buyer. The store decides where each appears. Preview the page to see what shoppers see.

A product edit replaces the descriptions and purchase note. Keep the current descriptions and purchase note when changing the title. Sending empty text clears a field.

## Which products are in Chocolate, including its subcategories?

A shop using the PostgreSQL catalogue can list published products in Chocolate and all its subcategories. A box listed under both Chocolate and Dark chocolate appears once. Ask for direct assignments only to check which products belong to Chocolate itself.

The shop can order categories, give each a description and thumbnail, and group brands the same way. Check which products shoppers can see and buy on each channel.

## Which sizes do we sell for product 41?

In this example, product 41 comes in S, M and XL. Choose red or blue. Size defaults to S. The shared SKU SHIRT (4101) covers every combination except red XL. That exact choice belongs to SHIRT-RED-XL (4102), which is sold out. Red S, red M and blue XL are still available. Stock on 4101 cannot fill a red XL order.

Ask staff to check your shop’s actual assignments and stock separately. A store using Core can connect the staff tools below. The starter Storefront’s read-only get_stock tool returns stock and price for one SKU. It cannot inspect or edit variant assignments.

## Why does product 41 appear for red but disappear for red XL in stock?

Core catalogue search can show one red product or two matching variants. Choose XL as well and only 4102 matches. Require stock and neither qualifies. If the store hides 4102, red XL disappears from public results and stays assigned to 4102.

## Show the exact format

Choose a cover photo and arrange the rest of the gallery. Give a colour or size its own photo so the shopper can check a particular variation. Moving that image keeps its alternative text and variation assignment together.

Offer alternatives on the product page and complementary items in the cart. A merchant can put a larger pack first among the alternatives and suggest a matching accessory at checkout. The store filters out unavailable suggestions and repeated product families.

## Which product has this barcode?

A store using the PostgreSQL catalogue can look up a barcode to find a product or a specific variant. Keep the leading zeros when scanning. If the code identifies a whole product, choose the right variant before adding it to a sale. For example, give each box size its own code so a scan identifies the size directly.

## Which products have no weight recorded?

Ask your shop for products with a blank weight. Check each SKU separately. A box of twelve can weigh 250 g even if the product page covers several box sizes and has no weight of its own. A recorded zero counts as a measurement.

The PostgreSQL catalogue stores weight in grams and length, width and height in millimetres. Your shop can copy the weight of one box onto a packing slip. Changing that weight leaves the selling price and stock count alone.

## Price by case, item or weight

A case of 24 costs $15. Two cases cost $30 and contain 48 pieces. Keeping the selling unit separate from its contents lets a store explain both the price and what ships.

For loose goods priced at $12 per kilogram, a 250 g purchase costs $3 before discounts and tax. A store can define the smallest increment it sells. Quantity pricing can choose a different price for a larger order.

## How can I quote a kit with a base price?

A grouped configuration can include a base charge and selected parts, each
with its own tax treatment. The Rust grouped quote can apply selected
percentage discounts and expose original settled component allocations. A
fixed charge needs explicit leaf weights for component allocations. The host
must save the accepted evidence and control return policies and prior credits.
The quote does not reserve stock, save an order or execute a return. Check
current prices, tax and availability before a sale.

## Can a cart contain two different kits?

A custom Core integration can review distinct grouped recipes beside loose
goods. The host checks current offers and channel eligibility, and loose and
grouped goods draw from the same stock. Recipes normally keep separate price
lines. A store may explicitly share a compatible fixed price line; its tax
rounding can differ, so show the revised total before acceptance. The quote
keeps each recipe and its original allocation, but does not reserve stock or
create an order. The starter Storefront does not sell grouped products.

## Which variants of product 41 are in stock?

Ask to list every page of variants for product 41, then check each variant at location 4 for the store’s sales channel. Catalogue browsing and stock lookup need separate permissions. Single-product read access alone does not allow browsing. An unassigned location is unavailable. Missing stock is unknown. A blocked channel can show zero available even when goods are on hand.

## Can I export a catalogue feed?

Ask for the authorized channel, location and format. Check the permitted prices and stock on each page before publishing. The feed needs export, catalogue, product, price and stock access. Exporting does not reserve stock.

## How do I list available quantities?

Ask for stock availability at the assigned location and sales channel. You need both stock and availability access. Read every page. Check the unit before comparing quantities in thousandths with a shelf count.

## Check the right stock

A store can hold an item back from online sale while keeping it available at one location. Reservations protect stock during checkout. If a physical count comes up short, staff can keep missing units out of circulation while they investigate.

## Prompts for managing variations with a staff assistant

- “Use catalog.get_variant_choices for product 41. List the sizes in red and blue, the defaults and the winning variant IDs. Check prices with catalog.get_variant and stock separately with inventory.get_stock at location 4. Tell me which channel the figures cover. Make no changes.”
- “Read product 41’s latest choice revision. Change only the default size from S to M. Preserve all values and assignments. Show me the differences and ask before proposing the full replacement with catalog.replace_variant_choices. After staff confirmation, read back the saved defaults and revision.”
- “Prepare to create a new hidden variant for product 41. Ask me for the new ID, SKU, price, unit and any missing details. Stop if the ID or SKU already exists. Show me the complete record and wait for my approval. Use catalog.upsert_variant for creation only, with expected_revision set to an empty string. Stop on any conflict. Read back the new record. Leave stock and assignments alone.”

For more examples, see “Manage product variations” in the Core assistant prompts. Choice replacements require separate human confirmation. An authorized variant edit can take effect immediately.
