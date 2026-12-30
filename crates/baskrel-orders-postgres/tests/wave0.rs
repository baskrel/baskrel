use baskrel_cart::{Applied, Kind, Line, Promotion, quote};
use baskrel_orders::{NoteVisibility, Order, OrderNote, Stamp};
use baskrel_orders_postgres::{
    Currency, Error, LineMetadata, StockComponent, accept, append_note, list_notes, load,
    load_line_metadata, load_stock_components, migrate, save_line_metadata, save_stock_components,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

fn cad(minor: i64) -> Money<Cad> {
    Money::from_minor(minor, Cad)
}

async fn connect() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn custom_order_quote() -> baskrel_cart::Quote<Cad, i64> {
    let rates = [Rate {
        revision_id: 7,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let lines = [
        Line {
            id: 10,
            kind: Kind::Custom {
                unit_price: cad(2_500).per(1),
                quantity: Quantity::from_thousandths(2_000, 1),
                discountable: true,
                returnable: false,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 20,
            kind: Kind::Shipping(cad(895)),
            treatment: Treatment::Exempt,
        },
    ];
    let discounts = [(10, ExactAmount::from(cad(400)))];
    quote(
        &lines,
        Promotion::PerLine {
            reductions: &discounts,
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn custom_only_order_per_line_and_line_metadata_round_trip() {
    let mut db = connect().await;
    let quoted = custom_order_quote();
    assert!(matches!(quoted.promotion, Applied::PerLine { .. }));
    let order = Order::new(
        quoted.clone(),
        Stamp {
            actor: 42,
            at_ms: 1_700_000_000,
        },
    )
    .unwrap();
    let metadata = vec![
        LineMetadata {
            line_id: 10,
            description: "Custom ribbon gift box".into(),
            sku: Some("CUSTOM-BOX-01".into()),
            label: Some("Gift wrap".into()),
        },
        LineMetadata {
            line_id: 20,
            description: "Manual courier delivery".into(),
            sku: None,
            label: Some("Same-day".into()),
        },
    ];

    transaction(&mut db, async |tx| {
        assert!(
            accept(
                tx,
                90001,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order
            )
            .await?
        );
        save_line_metadata(tx, 90001, 0, &metadata).await?;
        // Exact replay in reversed order succeeds idempotently.
        let reversed = vec![metadata[1].clone(), metadata[0].clone()];
        save_line_metadata(tx, 90001, 0, &reversed).await?;

        // Mutated metadata conflicts.
        let mut mutated = metadata.clone();
        mutated[0].description = "Different description".into();
        assert!(matches!(
            save_line_metadata(tx, 90001, 0, &mutated).await,
            Err(Error::Conflict)
        ));

        // Partial or empty replay against existing metadata conflicts.
        assert!(matches!(
            save_line_metadata(tx, 90001, 0, &metadata[..1]).await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            save_line_metadata(tx, 90001, 0, &[]).await,
            Err(Error::Conflict)
        ));

        // Blank description and duplicate line_id are rejected as Invalid.
        let blank = vec![LineMetadata {
            line_id: 10,
            description: "   ".into(),
            sku: None,
            label: None,
        }];
        assert!(matches!(
            save_line_metadata(tx, 90001, 0, &blank).await,
            Err(Error::Invalid)
        ));
        let dup = vec![metadata[0].clone(), metadata[0].clone()];
        assert!(matches!(
            save_line_metadata(tx, 90001, 0, &dup).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut fresh = connect().await;
    transaction(&mut fresh, async |tx| {
        let loaded: Order<Cad, i64> = load(tx, 90001, Cad).await?;
        assert_eq!(loaded.original(), &quoted);
        assert_eq!(loaded.accepted(), order.accepted());
        let loaded_meta = load_line_metadata(tx, 90001, 0).await?;
        assert_eq!(loaded_meta, metadata);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn multi_component_stock_links_replay_and_conflict() {
    let mut db = connect().await;
    let rates = [Rate {
        revision_id: 7,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let bundle_quote = quote(
        &[
            Line {
                id: 10,
                kind: Kind::Product {
                    unit_price: cad(2_500).per(1i64),
                    quantity: Quantity::from_thousandths(1_000, 1i64),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 15,
                kind: Kind::Custom {
                    unit_price: cad(500).per(1i64),
                    quantity: Quantity::from_thousandths(1_000, 1i64),
                    discountable: false,
                    returnable: false,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 20,
                kind: Kind::Shipping(cad(895)),
                treatment: Treatment::Exempt,
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(
        bundle_quote,
        Stamp {
            actor: 7,
            at_ms: 1_700_000_100,
        },
    )
    .unwrap();

    let components = vec![
        StockComponent {
            line_id: 10,
            location_id: 1,
            variant_id: 101,
            quantity_thousandths: 1_000,
        },
        StockComponent {
            line_id: 10,
            location_id: 1,
            variant_id: 102,
            quantity_thousandths: 500,
        },
        StockComponent {
            line_id: 10,
            location_id: 2,
            variant_id: 101,
            quantity_thousandths: 2_500,
        },
    ];

    transaction(&mut db, async |tx| {
        assert!(
            accept(
                tx,
                90002,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order
            )
            .await?
        );

        // Non-stock-bearing lines (Custom, Shipping) and unknown line IDs are rejected as Invalid.
        for bad_line_id in [15, 20, 999] {
            let bad = vec![StockComponent {
                line_id: bad_line_id,
                location_id: 1,
                variant_id: 101,
                quantity_thousandths: 1_000,
            }];
            assert!(matches!(
                save_stock_components(tx, 90002, 0, &bad).await,
                Err(Error::Invalid)
            ));
        }

        // Saving empty components before any rows exist is a valid no-op.
        save_stock_components(tx, 90002, 0, &[]).await?;
        assert!(load_stock_components(tx, 90002, 0).await?.is_empty());

        // Save 3 components for line 10 (passed out of order).
        let shuffled = vec![components[2], components[0], components[1]];
        save_stock_components(tx, 90002, 0, &shuffled).await?;

        // Exact replay succeeds.
        save_stock_components(tx, 90002, 0, &components).await?;

        // Mutated quantity conflicts.
        let mut mutated = components.clone();
        mutated[1].quantity_thousandths = 750;
        assert!(matches!(
            save_stock_components(tx, 90002, 0, &mutated).await,
            Err(Error::Conflict)
        ));

        // Subset or empty replay against existing components conflicts.
        assert!(matches!(
            save_stock_components(tx, 90002, 0, &components[..2]).await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            save_stock_components(tx, 90002, 0, &[]).await,
            Err(Error::Conflict)
        ));

        // Non-positive fields or duplicates are rejected as Invalid.
        let zero_qty = vec![StockComponent {
            line_id: 10,
            location_id: 1,
            variant_id: 101,
            quantity_thousandths: 0,
        }];
        assert!(matches!(
            save_stock_components(tx, 90002, 0, &zero_qty).await,
            Err(Error::Invalid)
        ));
        let dup = vec![components[0], components[0]];
        assert!(matches!(
            save_stock_components(tx, 90002, 0, &dup).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut fresh = connect().await;
    transaction(&mut fresh, async |tx| {
        let loaded = load_stock_components(tx, 90002, 0).await?;
        assert_eq!(loaded, components);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn append_only_order_notes_ordering_replay_and_conflict() {
    let mut db = connect().await;
    let order = Order::new(
        custom_order_quote(),
        Stamp {
            actor: 9,
            at_ms: 1_700_000_200,
        },
    )
    .unwrap();

    let note_1 = OrderNote::new(
        1,
        NoteVisibility::Internal,
        Stamp {
            actor: 9,
            at_ms: 1_700_000_210,
        },
        "Pack with ice pack",
    )
    .unwrap();
    let note_2 = OrderNote::new(
        2,
        NoteVisibility::CustomerVisible,
        Stamp {
            actor: 10,
            at_ms: 1_700_000_220,
        },
        "Happy birthday!",
    )
    .unwrap();
    let note_max = OrderNote::new(
        u64::MAX,
        NoteVisibility::Internal,
        Stamp {
            actor: 11,
            at_ms: 1_700_000_230,
        },
        "Large u64 note id",
    )
    .unwrap();

    transaction(&mut db, async |tx| {
        assert!(
            accept(
                tx,
                90003,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order
            )
            .await?
        );

        // Insert out of order to confirm ORDER BY note_id numeric ordering.
        assert!(append_note(tx, 90003, &note_max).await?);
        assert!(append_note(tx, 90003, &note_2).await?);
        assert!(append_note(tx, 90003, &note_1).await?);

        // Exact replay returns Ok(false).
        assert!(!append_note(tx, 90003, &note_1).await?);

        // Same note_id with modified body conflicts.
        let mut bad_body = note_1.clone();
        bad_body.body = "Changed body".into();
        assert!(matches!(
            append_note(tx, 90003, &bad_body).await,
            Err(Error::Conflict)
        ));

        // Same note_id with modified visibility conflicts.
        let mut bad_vis = note_1.clone();
        bad_vis.visibility = NoteVisibility::CustomerVisible;
        assert!(matches!(
            append_note(tx, 90003, &bad_vis).await,
            Err(Error::Conflict)
        ));

        // Same note_id with modified stamp conflicts.
        let mut bad_stamp = note_1.clone();
        bad_stamp.stamp.at_ms += 1;
        assert!(matches!(
            append_note(tx, 90003, &bad_stamp).await,
            Err(Error::Conflict)
        ));

        // Manually constructed invalid note is rejected.
        let invalid = OrderNote {
            id: 5,
            visibility: NoteVisibility::Internal,
            stamp: Stamp {
                actor: 9,
                at_ms: 10,
            },
            body: "   ".into(),
        };
        assert!(matches!(
            append_note(tx, 90003, &invalid).await,
            Err(Error::Order(_))
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut fresh = connect().await;
    transaction(&mut fresh, async |tx| {
        let notes = list_notes(tx, 90003).await?;
        assert_eq!(notes, vec![note_1, note_2, note_max]);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn per_line_settled_round_trips_and_rejects_mismatched_totals_on_save_and_load() {
    let mut db = connect().await;
    let lines = [
        Line {
            id: 1,
            kind: Kind::Product {
                unit_price: cad(100).per(1),
                quantity: Quantity::from_thousandths(1_000, 1),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        },
        Line {
            id: 2,
            kind: Kind::Product {
                unit_price: cad(100).per(1),
                quantity: Quantity::from_thousandths(1_000, 1),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        },
    ];
    let half_cent = ExactAmount::from_parts(cad(0), 500_000).unwrap();
    let coupon = cad(1);
    let quoted = quote(
        &lines,
        Promotion::PerLine {
            reductions: &[(1, half_cent), (2, half_cent)],
            settled: Some(coupon),
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        quoted.promotion,
        Applied::PerLine {
            total: ExactAmount::from(coupon),
            settled: Some(coupon),
        }
    );
    let order = Order::new(
        quoted.clone(),
        Stamp {
            actor: 42,
            at_ms: 1_700_000_300,
        },
    )
    .unwrap();

    transaction(&mut db, async |tx| {
        assert!(
            accept(
                tx,
                90004,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order
            )
            .await?
        );

        // Save rejects mismatched per_line total vs sum of line reductions.
        let mut bad_total = quoted.clone();
        bad_total.promotion = Applied::PerLine {
            total: ExactAmount::from(cad(2)),
            settled: Some(cad(2)),
        };
        assert!(matches!(
            baskrel_orders_postgres::quote::save(tx, 90004, 1, &bad_total).await,
            Err(Error::Invalid)
        ));

        // Save rejects mismatched settled vs exact total.
        let mut bad_settled = quoted.clone();
        bad_settled.promotion = Applied::PerLine {
            total: ExactAmount::from(coupon),
            settled: Some(cad(2)),
        };
        assert!(matches!(
            baskrel_orders_postgres::quote::save(tx, 90004, 2, &bad_settled).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Round-trip preserves Applied::PerLine { total, settled: Some(coupon) }.
    let mut fresh = connect().await;
    transaction(&mut fresh, async |tx| {
        let loaded: Order<Cad, i64> = load(tx, 90004, Cad).await?;
        assert_eq!(loaded.original(), &quoted);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Corrupted per_line_scaled in DB (no longer equal to sum of line reductions) is rejected on load.
    transaction(&mut fresh, async |tx| {
        sqlx::query(
            "UPDATE baskrel_orders.quotes
             SET per_line_scaled = 20000000000, per_line_settled = 2
             WHERE order_id = 90004 AND revision = 0",
        )
        .execute(&mut **tx)
        .await?;
        assert!(matches!(
            load::<Cad, i64>(tx, 90004, Cad).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}
