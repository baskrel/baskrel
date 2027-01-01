use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
};
use baskrel_customer_postgres::{Authority, Issued, Subject};
use baskrel_oauth::{Client, Server};
use http::Request;
use pg::{BuyerQuery, DelegatedHistory};
use sha2::{Digest, Sha256};
const SITE: &str = "https://shop.example.org";
const RESOURCE: &str = "https://shop.example.org/history";
const CALLBACK: &str = "https://assistant.example.org/return";
const OWNER: Subject = Subject {
    account: 1,
    customer: 21,
    revision: 1,
    company: None,
    membership: None,
};
fn server(history: bool) -> Server {
    let clients = [Client {
        id: 1,
        name: "agent".into(),
        redirect: CALLBACK.into(),
        secret_hash: Sha256::digest(URL.encode([2; 32])).into(),
    }];
    if history {
        Server::customer_history(SITE, RESOURCE, clients)
    } else {
        Server::customer(SITE, RESOURCE, clients, &["orders.read", "cart.read"])
    }
    .unwrap()
}
async fn issue(store: u64, s: &Server, owner: Subject, scope: &str, proof: i64) -> Issued {
    let pool = sqlx::PgPool::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    baskrel_customer_postgres::migrate(&pool).await.unwrap();
    let authority = Authority::new(store as i64, s);
    let verifier = URL.encode([6; 32]);
    let challenge = URL.encode(Sha256::digest(&verifier));
    let auth=s.authorize(&Request::get(format!("/authorize?response_type=code&client_id=agent&redirect_uri={CALLBACK}&scope={scope}&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={RESOURCE}")).body(vec![]).unwrap()).unwrap();
    let mut tx = pool.begin().await.unwrap();
    let code = authority
        .issue(&mut tx, owner, &auth, scope, proof)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let basic = STANDARD.encode(format!("agent:{}", URL.encode([2; 32])));
    let request=Request::post("/token").header("authorization",format!("Basic {basic}")).header("content-type","application/x-www-form-urlencoded").body(format!("grant_type=authorization_code&code={code}&redirect_uri={CALLBACK}&resource={RESOURCE}&code_verifier={verifier}").into_bytes()).unwrap();
    let mut tx = pool.begin().await.unwrap();
    let issued = authority
        .exchange(&mut tx, &request)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    issued
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn delegated_history_requires_new_consent_and_current_account() {
    let store = 15301;
    let mut db = setup(store).await;
    let s = server(true);
    let old = server(false);
    let grant = issue(store, &s, OWNER, "orders.read", 1).await;
    let reader = DelegatedHistory::new(store, &s, &grant.token);
    let legacy = issue(store, &old, OWNER, "orders.read", 2).await;
    let cart = issue(store, &old, OWNER, "cart.read", 3).await;
    transaction(&mut db, async |tx| {
        for account in [1, 2] {
            accept_for_buyer(
                tx,
                153010 + account as i64,
                &OrderMeta {
                    order_number: Some(format!("sale-{account}")),
                    ..OrderMeta::for_store(store)
                },
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                session(store, account),
                None,
            )
            .await?;
        }
        for denied in [
            DelegatedHistory::new(store, &s, &legacy.token),
            DelegatedHistory::new(store, &old, &legacy.token),
            DelegatedHistory::new(store, &s, &cart.token),
            DelegatedHistory::new(store + 1, &s, &grant.token),
        ] {
            assert!(matches!(
                denied.list(tx, &BuyerQuery::default(), None).await,
                Err(Error::Unauthorized)
            ));
        }
        let page = reader.list(tx, &BuyerQuery::default(), None).await?;
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].order_id, 153011);
        assert_eq!(
            reader
                .list(
                    tx,
                    &BuyerQuery {
                        search: Some("sale-2".into()),
                        ..Default::default()
                    },
                    None
                )
                .await?
                .total,
            0
        );
        for key in [Id(153012), Number("sale-2"), Id(153013)] {
            assert!(reader.status(tx, key).await?.is_none());
            assert!(reader.detail(tx, key, Cash::A).await?.is_none());
        }
        assert_eq!(
            reader
                .detail(tx, Number("sale-1"), Cash::A)
                .await?
                .unwrap()
                .status,
            pg::buyer_status(tx, session(store, 1), Id(153011))
                .await?
                .unwrap()
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        accounts::block_account(tx, store, 1, 1, None, 1, 20).await
    })
    .await
    .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| reader.status(tx, Id(153011)).await).await,
        Err(Error::Unauthorized)
    ));
}

pub(super) async fn company_grants(db: &mut PgConnection, store: u64) {
    let s = server(true);
    let owner = Subject {
        company: Some(10),
        membership: Some(10),
        ..OWNER
    };
    let own = issue(store, &s, owner, "orders.read", 1).await;
    let wide = issue(store, &s, owner, "company.orders.read", 2).await;
    let personal = issue(store, &s, OWNER, "orders.read", 3).await;
    let own = DelegatedHistory::new(store, &s, &own.token);
    let all = DelegatedHistory::new(store, &s, &wide.token);
    transaction(db, async |tx| {
        own.discover(tx).await?;
        let page = own.list(tx, &BuyerQuery::default(), None).await?;
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].order_id, 136092);
        assert!(own.status(tx, Id(136091)).await?.is_none());
        let personal = DelegatedHistory::new(store, &s, &personal.token);
        assert!(personal.status(tx, Id(136092)).await?.is_none());
        assert_eq!(all.list(tx, &BuyerQuery::default(), None).await?.total, 2);
        assert!(all.status(tx, Id(136091)).await?.is_some());
        assert!(all.status(tx, Id(136093)).await?.is_none());
        assert!(all.detail(tx, Id(136094), Cash::A).await?.is_none());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let authority = Authority::new(store as i64, &s);
    transaction(db, async |tx| {
        authority.revoke(tx, OWNER, wide.grant.id()).await
    })
    .await
    .unwrap();
    transaction(db, async |tx| {
        assert!(matches!(all.discover(tx).await, Err(Error::Unauthorized)));
        own.discover(tx).await
    })
    .await
    .unwrap();
}

pub(super) async fn lost_authority(db: &mut PgConnection, store: u64) {
    let s = server(true);
    let owner = Subject {
        company: Some(10),
        membership: Some(10),
        ..OWNER
    };
    let wide = issue(store, &s, owner, "company.orders.read", 4).await;
    let own = issue(store, &s, owner, "orders.read", 5).await;
    let own = DelegatedHistory::new(store, &s, &own.token);
    let wide = DelegatedHistory::new(store, &s, &wide.token);
    transaction(db, async |tx| {
        assert!(matches!(
            wide.status(tx, Id(136091)).await,
            Err(Error::Unauthorized)
        ));
        own.discover(tx).await
    })
    .await
    .unwrap();
    transaction(db, async |tx| {
        baskrel_companies_postgres::revoke_membership(tx, store, 10, 3, 25, 5).await
    })
    .await
    .unwrap();
    assert!(matches!(
        transaction(db, async |tx| own.discover(tx).await).await,
        Err(Error::Unauthorized)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn delegated_history_expiry_during_projection_denies_the_result() {
    let store = 15302;
    let mut reader = setup(store).await;
    let s = server(true);
    let issued = issue(store, &s, OWNER, "orders.read", 1).await;
    let history = DelegatedHistory::new(store, &s, &issued.token);
    let mut writer = db().await;
    // Shorten only this fixture's deadline, then hold up the page query past it.
    let deadline:i64=sqlx::query_scalar("UPDATE baskrel_customer.grants SET expires_ms=floor(extract(epoch FROM clock_timestamp())*1000)::bigint+500 WHERE id=$1 RETURNING expires_ms").bind(issued.grant.id()).fetch_one(&mut writer).await.unwrap();
    let mut lock = writer.begin().await.unwrap();
    sqlx::query("LOCK TABLE baskrel_orders.purchase_labels IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (result, ()) = tokio::join!(
        transaction(&mut reader, async |tx| history
            .list(tx, &BuyerQuery::default(), None)
            .await),
        async {
            sqlx::query(
                "SELECT pg_sleep($1::bigint / 1000.0 - extract(epoch FROM clock_timestamp()))",
            )
            .bind(deadline)
            .execute(&mut *lock)
            .await
            .unwrap();
            lock.commit().await.unwrap();
        }
    );
    assert!(matches!(result, Err(Error::Unauthorized)));
}
