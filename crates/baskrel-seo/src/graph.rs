use super::{Offer, Page};
use serde_json::{Value, json};
use url::Origin;

fn offer(o: &Offer) -> Value {
    let price = format!("{}.{:02}", o.price_cents / 100, o.price_cents % 100);
    let availability = if o.available {
        "https://schema.org/InStock"
    } else {
        "https://schema.org/OutOfStock"
    };
    json!({"@type":"Offer","url":o.url,"priceCurrency":o.currency,"price":price,"availability":availability})
}

fn describe(p: &Page, node: &mut Value) {
    if !p.description.trim().is_empty() {
        node["description"] = json!(p.description);
    }
    if let Some(url) = &p.image {
        node["image"] = json!(url);
    }
}

pub(super) fn structured(p: &Page, merchant: Option<&str>, site: &Origin) -> String {
    let mut page = json!({"@type":"WebPage","@id":format!("{}#webpage",p.canonical),
        "name":p.title,"url":p.canonical,"inLanguage":p.language});
    describe(p, &mut page);
    let mut associated = Vec::new();
    if let Some(name) = merchant {
        let url = format!("{}/", site.ascii_serialization());
        let id = format!("{url}#website");
        page["isPartOf"] = json!({"@id":id});
        associated.push(json!({"@type":"WebSite","@id":id,"name":name,"url":url}));
    }
    if p.breadcrumbs.len() >= 2 {
        let id = format!("{}#breadcrumb", p.canonical);
        let steps=p.breadcrumbs.iter().enumerate().map(|(i,(name,url))|
            json!({"@type":"ListItem","position":i+1,"name":name,"item":url})).collect::<Vec<_>>();
        page["breadcrumb"] = json!({"@id":id});
        associated.push(json!({"@type":"BreadcrumbList","@id":id,"itemListElement":steps}));
    }
    if let Some(product) = &p.product {
        let id = format!("{}#product", p.canonical);
        page["mainEntity"] = json!({"@id":id});
        let mut node = json!({"@type":"Product","@id":id,"name":product.name,"url":p.canonical});
        describe(p, &mut node);
        if !product.offers.is_empty() {
            node["offers"] = Value::Array(product.offers.iter().map(offer).collect());
        }
        associated.push(node);
    }
    associated.insert(0, page);
    json!({"@context":"https://schema.org","@graph":associated}).to_string()
}
