use baskrel_catalog_postgres::{
    Error as CatalogError, ProductInput, ProductStatus, VariantInput, VariantStatus,
    upsert_product, upsert_variant,
};
use baskrel_postgres::transaction;
use sqlx::PgConnection;
const CAD: [u8; 3] = *b"CAD";
pub async fn seed_product_and_variants(db: &mut PgConnection, store: u64) {
    transaction(db, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id: 1,
                slug: "gift-bundle".into(),
                title: "Gift Bundle".into(),
                description: String::new(),
                short_description: String::new(),
                purchase_note: String::new(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        for (vid, sku, price) in [
            (1, "BOX", 100),
            (2, "A", 50),
            (3, "B", 50),
            (4, "STOCK", 50),
            (5, "INNER", 50),
        ] {
            upsert_variant(
                tx,
                store,
                &VariantInput {
                    variant_id: vid,
                    product_id: 1,
                    sku: sku.into(),
                    description: String::new(),
                    currency: CAD,
                    regular_price_minor: price,
                    sale_price_minor: None,
                    shipping_class: "parcel".into(),
                    selling_unit: "unit".into(),
                    step_thousandths: 1_000,
                    pieces_per_unit: 1,
                    min_thousandths: 1_000,
                    max_thousandths: None,
                    status: VariantStatus::Active,
                },
                None,
                1,
                1_000,
            )
            .await?;
        }
        Ok::<_, CatalogError>(())
    })
    .await
    .unwrap();
}
