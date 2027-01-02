mod case;
mod database;
mod seed;
mod shop;
use axum::{Extension, Router, body::Body, http::Request};
use baskrel_grouped_picker::{SessionContext, router};
use shop::Shop;
use std::sync::Arc;
use tower::ServiceExt;

async fn page(app: &Router, path: &str, form: Option<String>, status: u16) -> String {
    let request = Request::builder()
        .uri(path)
        .method(if form.is_some() { "POST" } else { "GET" })
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(form.unwrap_or_default()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let code = response.status();
    let html = String::from_utf8(
        axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(code, status, "{html}");
    html
}
fn token(html: &str) -> String {
    format!(
        "token={}",
        html.split_once("name=\"token\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let shop = Arc::new(Shop::default());
    let session = |name: &str| router(shop.clone()).layer(Extension(SessionContext(name.into())));
    let a = session("a");
    let b = session("b");
    let html = page(&a, "/1", None, 200).await;
    let names: Vec<_> = html
        .split("name=\"q.")
        .skip(1)
        .map(|s| s.split('"').next().unwrap())
        .collect();
    assert_eq!(names.len(), 10);
    // Each occurrence has a parent, two flavours and two finishes.
    let original = [0, 1, 3, 5, 7, 9];
    let swap = [0, 1, 4, 5, 7, 8];
    let form = |selected: &[usize]| {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| format!("q.{n}={}", u8::from(selected.contains(&i))))
            .collect::<Vec<_>>()
            .join("&")
    };
    let check = |html: &str, selected: &[usize]| {
        for (i, n) in names.iter().enumerate() {
            let v = u8::from(selected.contains(&i));
            assert!(html.contains(&format!(
                r#"name="q.{n}" type="number" min="0" max="1" value="{v}""#
            )));
        }
    };
    let first = page(&a, "/1/quote", Some(form(&original)), 200).await;
    page(&b, "/1/add", Some(token(&first)), 409).await;
    page(&a, "/1/add", Some(token(&first)), 200).await;
    page(&b, "/1/edit/1", None, 404).await;
    let other = page(&b, "/1/quote", Some(form(&original)), 200).await;
    page(&b, "/1/add", Some(token(&other)), 200).await;
    for (revision, price) in [(2, 100), (2, 110)] {
        let before = shop.lines("a");
        let review = page(&a, "/1/quote", Some(form(&swap) + "&entry=1"), 200).await;
        assert!(review.contains("100 cents"));
        shop.change(revision, price);
        let changed = page(&a, "/1/add", Some(token(&review)), 409).await;
        assert_eq!(shop.lines("a"), before);
        check(&changed, &swap);
        assert_ne!(token(&review), token(&changed));
        assert!(changed.contains(&format!("{price} cents")));
        page(&a, "/1/add", Some(token(&changed)), 200).await;
        check(&page(&a, "/1/edit/1", None, 200).await, &swap);
        check(&page(&b, "/1/edit/1", None, 200).await, &original);
        let lines = shop.lines("a");
        assert_eq!(lines.len(), 1);
        let charge = &lines[0].terms.charges[0];
        assert_eq!(charge.offer_revision, Some((10, revision)));
        assert_eq!(charge.price.minor, price);
    }
    let second = page(&a, "/1/quote", Some(form(&original)), 200).await;
    page(&a, "/1/add", Some(token(&second)), 200).await;
    let sale = shop.sale("a");
    assert_eq!(sale.items.len(), 2);
    assert_ne!(sale.items[0].selection, sale.items[1].selection);
    for (item, expected) in sale.items.iter().zip([[[2, 3], [3, 2]], [[2, 2], [3, 3]]]) {
        let pairs: Vec<Vec<_>> = item
            .selection
            .picks
            .iter()
            .map(|p| {
                p.nested
                    .as_ref()
                    .unwrap()
                    .picks
                    .iter()
                    .map(|leaf| leaf.variant_id)
                    .collect()
            })
            .collect();
        assert_eq!(pairs, expected);
        let mut single = sale.clone();
        single.items = vec![item.clone()];
        single.sharing.clear();
        single.loose.clear();
        let receipt = single.receipt().unwrap();
        assert_eq!(receipt.gross.minor, 110);
        assert_eq!(receipt.demand[&(1, 4)], 4000);
    }
    let receipt = sale.receipt().unwrap();
    assert_eq!(receipt.gross.minor, 270);
    assert_eq!(receipt.demand[&(1, 4)], 9000);
    println!("Picker: isolated edits, changed terms and 110 + 110 + 50 passed");
    database::check(sale, &shop).await;
}
