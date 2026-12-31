#![cfg(feature = "payments")]

use baskrel_cart::{Kind as LineKind, Line, Promotion, quote};
use baskrel_orders::{
    Action, Balance, Order, Reason, Stamp,
    payments::{Attempt, Kind, Outcome, Payment, Resolution},
};
use baskrel_orders_postgres::*;
use baskrel_payments::offline::OfflineMethod;
use baskrel_postgres::transaction;
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection, Postgres, Transaction};

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cad;
impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

const PICKUP: u64 = 7;
const COURIER: u64 = 8;

fn stamp(at_ms: i64) -> Stamp {
    Stamp { actor: 11, at_ms }
}

fn transfer() -> OfflineMethod {
    OfflineMethod::new("bank_transfer", "Bank transfer", "Quote the order.", None).unwrap()
}

fn cheque() -> OfflineMethod {
    OfflineMethod::new("cheque", "Cheque", "Pay at pickup.", Some([PICKUP].into())).unwrap()
}

async fn database() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    db
}

async fn place(tx: &mut Tx<'_>, store: u64, id: i64) -> Result<(), Error> {
    let line = Line {
        id: 1,
        kind: LineKind::Product {
            unit_price: Money::from_minor(3_990, Cad).per(1_i64),
            quantity: Quantity::from_thousandths(1_000, 1),
            eligible: false,
        },
        treatment: Treatment::ZeroRated,
    };
    let quote = quote(&[line], Promotion::None, RoundAt::Line).unwrap();
    let order = Order::new(quote, stamp(10)).unwrap();
    assert!(accept(tx, id, &OrderMeta::for_store(store), &order).await?);
    Ok(())
}

async fn receive(tx: &mut Tx<'_>, id: i64, payment_id: u64) -> Result<(), Error> {
    let command = Command::<Cad, i64> {
        id: 1,
        expected: 0,
        stamp: stamp(20),
        action: Action::Payment(Payment {
            id: payment_id,
            kind: Kind::Capture,
            amount: Money::from_minor(3_990, Cad),
        }),
    };
    apply(tx, id, Cad, command).await?;
    Ok(())
}

async fn waiting(tx: &mut Tx<'_>, store: u64, method: &str) -> Result<Vec<i64>, Error> {
    let mut filter = OrderFilter::for_store(store);
    filter.offline_method = Some(method.into());
    filter.balance = Some(BalanceFilter::Due);
    filter.sort = OrderSort::AcceptedAsc;
    let page = list_orders(tx, &filter).await?;
    Ok(page.items.iter().map(|o| o.order_id).collect())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_transfer_order_waits_until_its_receipt_settles_it() {
    let mut db = database().await;
    let store = 7_750_001;
    let (first, second, card) = (7_750_001, 7_750_002, 7_750_003);
    transaction::<_, Error>(&mut db, async |tx| {
        for id in [first, second, card] {
            place(tx, store, id).await?;
        }
        for id in [first, second] {
            choose_offline_method(tx, store, id, &transfer(), Some(COURIER), stamp(10)).await?;
        }
        assert_eq!(
            load_offline_method(tx, first).await?.as_deref(),
            Some("bank_transfer")
        );
        assert_eq!(load_offline_method(tx, card).await?, None);
        assert_eq!(waiting(tx, store, "bank_transfer").await?, [first, second]);
        assert!(waiting(tx, store, "cheque").await?.is_empty());
        assert!(waiting(tx, store + 1, "bank_transfer").await?.is_empty());

        // The method alone is never proof of payment.
        assert!(matches!(
            record_payment_reference(tx, first, 7_750_101, "TRF-88").await,
            Err(Error::Invalid)
        ));
        receive(tx, first, 7_750_101).await?;
        assert!(!payment_reference_used(tx, store, "TRF-88").await?);
        assert!(record_payment_reference(tx, first, 7_750_101, "TRF-88").await?);
        assert!(!record_payment_reference(tx, first, 7_750_101, "TRF-88").await?);
        assert!(matches!(
            record_payment_reference(tx, first, 7_750_101, "TRF-89").await,
            Err(Error::Conflict)
        ));
        assert_eq!(
            load::<_, i64>(tx, first, Cad).await?.balance(),
            Balance::Settled
        );
        assert_eq!(waiting(tx, store, "bank_transfer").await?, [second]);

        // One transfer can pay two orders: a repeat is reported, not refused.
        assert!(payment_reference_used(tx, store, "TRF-88").await?);
        assert!(!payment_reference_used(tx, store + 1, "TRF-88").await?);
        receive(tx, second, 7_750_102).await?;
        assert!(record_payment_reference(tx, second, 7_750_102, "TRF-88").await?);
        assert_eq!(
            list_payment_references(tx, second).await?,
            [(7_750_102, "TRF-88".to_owned())].into()
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_choice_needs_an_open_order_in_the_store_and_an_allowed_delivery() {
    let mut db = database().await;
    let (store, id) = (7_750_010, 7_750_010);
    transaction::<_, Error>(&mut db, async |tx| {
        place(tx, store, id).await?;
        for service in [Some(COURIER), None] {
            assert!(matches!(
                choose_offline_method(tx, store, id, &cheque(), service, stamp(10)).await,
                Err(Error::Payment(_))
            ));
        }
        assert_eq!(load_offline_method(tx, id).await?, None);
        for (store, id, stamp) in [
            (store + 1, id, stamp(10)),
            (store, id + 900, stamp(10)),
            (store, id, Stamp { actor: 0, at_ms: 1 }),
            (store, id, stamp(-1)),
        ] {
            assert!(matches!(
                choose_offline_method(tx, store, id, &transfer(), None, stamp).await,
                Err(Error::Invalid)
            ));
        }

        // Staff can change or clear the choice while the order is open.
        choose_offline_method(tx, store, id, &cheque(), Some(PICKUP), stamp(10)).await?;
        choose_offline_method(tx, store, id, &transfer(), None, stamp(12)).await?;
        assert_eq!(
            load_offline_method(tx, id).await?.as_deref(),
            Some("bank_transfer")
        );
        assert!(matches!(
            clear_offline_method(tx, store + 1, id).await,
            Err(Error::Invalid)
        ));
        clear_offline_method(tx, store, id).await?;
        assert_eq!(load_offline_method(tx, id).await?, None);

        let cancel = Command::<Cad, i64> {
            id: 1,
            expected: 0,
            stamp: stamp(20),
            action: Action::Cancel(Reason::CustomerRequest),
        };
        apply(tx, id, Cad, cancel).await?;
        assert!(matches!(
            choose_offline_method(tx, store, id, &transfer(), None, stamp(21)).await,
            Err(Error::Invalid)
        ));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_reference_belongs_only_to_a_manual_receipt_on_its_order() {
    let mut db = database().await;
    let (store, manual, card) = (7_750_020, 7_750_020, 7_750_021);
    transaction::<_, Error>(&mut db, async |tx| {
        place(tx, store, manual).await?;
        place(tx, store, card).await?;
        receive(tx, manual, 7_750_120).await?;
        let attempt = Attempt {
            id: 7_750_121,
            account: "offline/shop".into(),
            amount: Money::from_minor(3_990, Cad),
        };
        let command = Command::<Cad, i64> {
            id: 1,
            expected: 0,
            stamp: stamp(20),
            action: Action::RequestCapture(attempt.clone()),
        };
        apply(tx, card, Cad, command).await?;
        let captured = Resolution {
            attempt,
            outcome: Outcome::Captured {
                reference: "txn".into(),
            },
            occurred_ms: 21,
        };
        reconcile::<_, i64>(tx, card, 2, stamp(21), captured).await?;
        let long = "a".repeat(65);
        for (order, payment, reference) in [
            (card, 7_750_121, "TRF-1"),
            (card, 7_750_120, "TRF-1"),
            (manual, 7_750_120, ""),
            (manual, 7_750_120, " TRF-1"),
            (manual, 7_750_120, "TRF\n1"),
            (manual, 7_750_120, long.as_str()),
            (manual, 7_750_120, "[redacted]"),
        ] {
            assert!(matches!(
                record_payment_reference(tx, order, payment, reference).await,
                Err(Error::Invalid)
            ));
        }
        Ok(())
    })
    .await
    .unwrap();
}
