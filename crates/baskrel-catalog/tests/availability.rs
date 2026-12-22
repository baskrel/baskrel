use baskrel_catalog::{Availability, StockStatus};

#[test]
fn a_restriction_blocks_stock_and_backorders_without_changing_the_source() {
    for stock in [StockStatus::InStock, StockStatus::OnBackorder] {
        let offer = Availability {
            stock,
            restriction: Some("delivery unavailable"),
        };

        assert_eq!(offer.effective_status(), StockStatus::OutOfStock);
        assert_eq!(offer.stock, stock);
        assert_eq!(offer.restriction, Some("delivery unavailable"));
    }
}

#[test]
fn an_unrestricted_channel_preserves_the_source_including_backorders() {
    for stock in [
        StockStatus::InStock,
        StockStatus::OnBackorder,
        StockStatus::OutOfStock,
    ] {
        let offer = Availability::<()> {
            stock,
            restriction: None,
        };

        assert_eq!(offer.effective_status(), stock);
    }
}
