use baskrel_seo::{Offer, Page, Product, sitemap};
use serde_json::Value;

fn page() -> Page {
    Page {
        title: "Coffee & Tea <Gift>".into(),
        description: "\"Tasses\" </script><script>alert('x')</script>".into(),
        language: "fr-CA".into(),
        canonical: "https://shop.example/fr/?page=2&size=12".into(),
        image: Some("https://images.example/small.webp".into()),
        breadcrumbs: vec![
            ("Accueil".into(), "https://shop.example/".into()),
            ("Cadeaux".into(), "https://shop.example/fr/".into()),
        ],
        alternates: vec![("en-CA".into(), "https://shop.example/en/".into())],
        product: None,
        indexable: true,
    }
}

fn graph(head: &str) -> Vec<Value> {
    assert_eq!(head.matches("<script").count(), 1);
    assert_eq!(head.matches("</script>").count(), 1);
    let json = head
        .split_once("<script type=\"application/ld+json\">")
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    serde_json::from_str::<Value>(json).unwrap()["@graph"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn share_and_breadcrumbs_represent_the_same_safe_canonical_as_the_page() {
    let p = page();
    let head = p.head().unwrap();
    assert!(head.contains("<title>Coffee &amp; Tea &lt;Gift&gt;</title>"));
    assert!(head.contains("name=\"description\" content=\"&quot;Tasses&quot; &lt;/script&gt;"));
    assert!(
        head.contains("rel=\"canonical\" href=\"https://shop.example/fr/?page=2&amp;size=12\"")
    );
    assert!(head.contains("property=\"og:locale\" content=\"fr_CA\""));
    assert!(head.contains("name=\"twitter:image\" content=\"https://images.example/small.webp\""));
    assert!(head.contains("hreflang=\"en-CA\""));
    assert!(head.contains("hreflang=\"fr-CA\""));
    let nodes = graph(&head);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["@type"], "WebPage");
    assert_eq!(nodes[0]["url"], p.canonical);
    assert_eq!(nodes[0]["description"], p.description);
    assert_eq!(nodes[0]["breadcrumb"]["@id"], nodes[1]["@id"]);
    assert_eq!(nodes[1]["itemListElement"][1]["position"], 2);
    assert_eq!(nodes[1]["itemListElement"][1]["name"], "Cadeaux");
}

#[test]
fn unlisted_page_does_not_invent_copy_images_or_translations() {
    let mut p = page();
    p.indexable = false;
    p.description.clear();
    p.image = None;
    p.alternates.clear();
    p.breadcrumbs.clear();
    let head = p.head().unwrap();
    assert!(head.contains("noindex"));
    assert!(!head.contains("hreflang="));
    assert!(!head.contains("og:image"));
    let nodes = graph(&head);
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].get("description").is_none());
}

fn offer() -> Offer {
    Offer {
        url: "https://shop.example/fr/?variant=1".into(),
        currency: "CAD".into(),
        price_cents: 109,
        available: true,
    }
}
#[test]
fn offers_preserve_exact_minor_units_and_per_variant_availability() {
    let mut p = page();
    p.product = Some(Product {
        name: "Travel mug".into(),
        offers: vec![
            offer(),
            Offer {
                price_cents: 9_007_199_254_740_993,
                available: false,
                url: "https://shop.example/fr/?variant=2".into(),
                ..offer()
            },
        ],
    });
    let nodes = graph(&p.head().unwrap());
    let product = &nodes[2];
    assert_eq!(product["@type"], "Product");
    assert_eq!(product["name"], "Travel mug");
    assert_eq!(nodes[0]["mainEntity"]["@id"], product["@id"]);
    assert_eq!(product["offers"][0]["price"], "1.09");
    assert_eq!(product["offers"][0]["priceCurrency"], "CAD");
    assert_eq!(
        product["offers"][0]["availability"],
        "https://schema.org/InStock"
    );
    assert_eq!(product["offers"][1]["price"], "90071992547409.93");
    assert_eq!(
        product["offers"][1]["availability"],
        "https://schema.org/OutOfStock"
    );
    p.product.as_mut().unwrap().offers.clear();
    let nodes = graph(&p.head().unwrap());
    assert!(nodes[2].get("offers").is_none());
}

#[test]
fn unsafe_inputs_cannot_add_links_or_misstate_the_offer() {
    for url in [
        "javascript:alert(1)",
        "https://admin@shop.example/a",
        "https://shop.example/a#b",
        "https://shop.example/a\n",
        "https://shop.example/../private",
        "//bad.example/",
    ] {
        assert!(
            Page {
                canonical: url.into(),
                ..page()
            }
            .head()
            .is_err()
        );
        assert!(sitemap([url]).is_err());
    }
    let mut p = page();
    p.alternates
        .push(("EN-ca".into(), "https://bad.example/".into()));
    assert!(p.head().is_err());
    assert!(
        Page {
            language: "en\" onload=\"".into(),
            ..page()
        }
        .head()
        .is_err()
    );
    for item in [
        Offer {
            url: "https://evil.example/a".into(),
            ..offer()
        },
        Offer {
            price_cents: -1,
            ..offer()
        },
        Offer {
            currency: "US\"".into(),
            ..offer()
        },
    ] {
        assert!(
            Page {
                product: Some(Product {
                    name: "Box".into(),
                    offers: vec![item]
                }),
                ..page()
            }
            .head()
            .is_err()
        );
    }
}

#[test]
fn sitemap_has_one_entry_per_url_and_cannot_mix_origins() {
    let url = page().canonical;
    let xml = sitemap([&url, &url]).unwrap();
    assert_eq!(xml.matches("<url>").count(), 1);
    assert!(xml.contains("<loc>https://shop.example/fr/?page=2&amp;size=12</loc>"));
    assert!(sitemap(["https://a.example/", "https://b.example/"]).is_err());
}

#[test]
fn explicit_site_name_and_encoded_path_remain_distinct_from_the_page_title() {
    let mut p = page();
    p.canonical = "https://shop.example/fr/%C3%A9t%C3%A9/".into();
    let head = p.head_for("Corner & Co").unwrap();
    assert!(head.contains("property=\"og:site_name\" content=\"Corner &amp; Co\""));
    let nodes = graph(&head);
    let site = nodes
        .iter()
        .find(|node| node["@type"] == "WebSite")
        .unwrap();
    assert_eq!(site["url"], "https://shop.example/");
    assert_eq!(site["name"], "Corner & Co");
    assert_eq!(nodes[0]["url"], p.canonical);
    assert_eq!(nodes[0]["isPartOf"]["@id"], site["@id"]);
}
