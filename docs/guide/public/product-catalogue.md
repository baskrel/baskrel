# Make product choices easy to understand

A useful product page answers three questions. What will I get? What will it cost? Can I buy it here?

## What does the page for product 41 say?

Ask a connected staff assistant for the saved short and long descriptions of product 41. A store can also save a description for each variant and a purchase note for the buyer. The store decides where each appears. Preview the page to see what shoppers see.

A product edit replaces the descriptions and purchase note. Keep the current descriptions and purchase note when changing the title. Sending empty text clears a field.

## Which products are in Chocolate, including its subcategories?

A shop using the PostgreSQL catalogue can list published products in Chocolate and all its subcategories. A box listed under both Chocolate and Dark chocolate appears once. Ask for direct assignments only to check which products belong to Chocolate itself.

The shop can order categories, give each a description and thumbnail, and group brands the same way. Check which products shoppers can see and buy on each channel.

## Which sizes do we sell for product 41?

Ask a connected staff assistant which sizes the shop offers in red for product 41. A staff member with read access can check the saved choices and matching variant IDs. Replacing the full definition needs separate permission and human confirmation. Check stock separately. For example, a T-shirt might come in small and medium, with small selected by default. If medium comes in blue only, hide the red option when the shopper chooses medium. Check that each matching SKU is active, the product is published and the shop can sell it through this channel.

## Why does product 41 appear for red but disappear for red XL in stock?

In a shop using Core catalogue search, a red shirt might have small and medium in stock while a separate SKU owns red XL and has sold out. Filtering for red shows one product or two variants. Adding XL shows only the sold-out variant. Requiring stock removes it, even if blue XL is available. Check the selected SKU before promising stock.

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

## List our products with their variants and current stock

Ask a connected staff assistant to list products, show the variants of product 41 and check each SKU at location 4. Staff with catalogue browsing access can also list categories. Stock requires separate permission. Ask which sales channel the figures cover. A missing balance means the quantity is unknown.

## Check the right stock

A store can hold an item back from online sale while keeping it available at one location. Reservations protect stock during checkout. If a physical count comes up short, staff can keep missing units out of circulation while they investigate.
