# Set the store address, currency and countries

WooCommerce keeps these in General settings. In Baskrel each one lives with the feature that uses it, so there is no single settings screen in Core.

| Setting | Where it lives | How to change it |
| --- | --- | --- |
| Store name and address | `merchant_entity` in the [site settings](../../reference/discovery/tools.md) saved by `baskrel-seo-postgres` | Staff edit it under the store’s approval policy |
| Address a parcel ships from | The packing slip for that parcel | Your application supplies it for each slip |
| Countries you deliver to | The zones in your [saved shipping settings](../selling/shipping-zones.md#save-shipping-settings-in-postgresql) | Add or remove a zone rule and save the complete settings |
| Currency | The [currency type](../../reference/values.md) in your application, and `currency` in the saved shipping settings | Change both together. Accepted orders keep the currency they were placed in |

## Ask your assistant

With the [staff tools](staff-mcp.md) and the SEO tools registered, ask for the address change.

```text
Show me the shop-wide merchant name and address.
```

```text
Change the shop address to 40 Sample Avenue, Montréal QC H2X 1Y4, for my review. Keep every other setting.
```

Saving replaces the complete settings object, so load it first and edit only the address. The save needs `EditSiteSettings`. Legacy confirmation carries over as Passkey at adoption. Check the [owner’s setting](staff-mcp.md#choose-the-approval-for-an-action) before saving.

!!! warning "This address can become public"

    When a page applies the site settings and has no merchant of its own, its structured data includes the saved merchant address. A merchant set in that page’s `HeadOptions` replaces the saved one. If the business address is private, leave `address` empty and supply the seller text for documents from your application.

## Use the address on documents

`MerchantEntity::document_block` returns the name and address with one part per line. Load the settings with `load_site_settings` in the issuing transaction and pass the text as `seller` on an [invoice](invoices.md) or a [packing slip](packing-slips.md).

```rust
use baskrel_seo::schema::{MerchantEntity, MerchantKind, PostalAddress};

fn main() {
    let store = MerchantEntity {
        kind: MerchantKind::Store,
        name: "Sample Coffee".into(),
        url: "https://shop.example/".into(),
        logo: None,
        telephone: None,
        email: None,
        address: Some(PostalAddress {
            street: Some("12 Demo Street".into()),
            locality: Some("Montréal".into()),
            region: Some("QC".into()),
            postal_code: Some("H2X 1Y4".into()),
            country: "CA".into(),
        }),
        same_as: vec![],
        opening_hours: vec![],
        search_action_target: None,
    };
    println!("{}", store.document_block());
}
```

```text
Sample Coffee
12 Demo Street
Montréal QC H2X 1Y4
CA
```

Save this text with the issued document. An address change applies to the next document. [Reprint an issued invoice](invoices.md#reprint-an-issued-invoice) from its archive so it keeps the address it was issued with.

## Ship from another address

Start each packing slip with the store address and let staff replace it for that parcel, for example when a second warehouse sends it. Put the chosen text in the slip’s `seller` and change that field’s label in the template to “Ship from”. The invoice keeps the store address.

## Refuse a country you don’t serve

Which countries do we sell to? For delivery, the ones named in your shipping zones. `ZoneTable::resolve` returns `Unavailable` for any other country. Check it again when accepting the order and stop the checkout on that error.

Zones cover delivery only. If you must also refuse pickup orders or billing addresses by country, add that rule to your checkout.

## Verify the change

1. Issue a test invoice, change the address, then issue another. Expect the new address on the second only.
2. Reprint the first invoice. Expect the old address.
3. Request delivery to a country outside your zones. Expect `Unavailable` and no order.
