use super::schema::{
    AggregateRating, Collection, FaqItem, MerchantEntity, ProductVariant, ReturnPolicy, RichOffer,
    RichProduct, STANDARD_VARIANT_PROPERTIES, ShippingDetail, format_cents, format_hundredths,
    map_varies_by,
};
use super::{HeadOptions, Offer, Page};
use serde_json::{Value, json};
use url::Origin;

fn offer(o: &Offer) -> Value {
    let availability = if o.available {
        "https://schema.org/InStock"
    } else {
        "https://schema.org/OutOfStock"
    };
    json!({
        "@type": "Offer",
        "url": o.url,
        "priceCurrency": o.currency,
        "price": format_cents(o.price_cents),
        "availability": availability,
    })
}

fn shipping_detail(detail: &ShippingDetail) -> Value {
    let destinations: Vec<Value> = detail
        .destination_countries
        .iter()
        .map(|country| json!({"@type": "DefinedRegion", "addressCountry": country}))
        .collect();
    let mut node = json!({
        "@type": "OfferShippingDetails",
        "shippingRate": {
            "@type": "MonetaryAmount",
            "value": format_cents(detail.rate.amount_cents),
            "currency": detail.rate.currency,
        },
        "shippingDestination": destinations,
    });
    if let Some(delivery) = &detail.delivery_time {
        node["deliveryTime"] = json!({
            "@type": "ShippingDeliveryTime",
            "handlingTime": {
                "@type": "QuantitativeValue",
                "minValue": delivery.handling_min_days,
                "maxValue": delivery.handling_max_days,
                "unitCode": "DAY",
            },
            "transitTime": {
                "@type": "QuantitativeValue",
                "minValue": delivery.transit_min_days,
                "maxValue": delivery.transit_max_days,
                "unitCode": "DAY",
            },
        });
    }
    node
}

fn return_policy(policy: &ReturnPolicy) -> Value {
    let mut node = json!({
        "@type": "MerchantReturnPolicy",
        "applicableCountry": policy.applicable_countries,
    });
    if let Some(days) = policy.return_window_days {
        if days == 0 {
            node["returnPolicyCategory"] = json!("https://schema.org/MerchantReturnNotPermitted");
        } else {
            node["returnPolicyCategory"] =
                json!("https://schema.org/MerchantReturnFiniteReturnWindow");
            node["merchantReturnDays"] = json!(days);
        }
    }
    if let Some(free) = policy.free_return {
        node["returnFees"] = json!(if free {
            "https://schema.org/FreeReturn"
        } else {
            "https://schema.org/ReturnFeesCustomerResponsibility"
        });
    }
    if let Some(link) = &policy.merchant_return_link {
        node["merchantReturnLink"] = json!(link);
    }
    node
}

fn rich_offer(o: &RichOffer) -> Value {
    let mut node = json!({
        "@type": "Offer",
        "url": o.url,
        "priceCurrency": o.currency,
        "price": format_cents(o.price_cents),
        "availability": o.availability.schema_url(),
    });
    if let Some(sku) = &o.sku {
        node["sku"] = json!(sku);
    }
    if let Some(date) = &o.price_valid_until {
        node["priceValidUntil"] = json!(date);
    }
    if let Some(condition) = o.item_condition {
        node["itemCondition"] = json!(condition.schema_url());
    }
    if !o.shipping_details.is_empty() {
        node["shippingDetails"] =
            Value::Array(o.shipping_details.iter().map(shipping_detail).collect());
    }
    if let Some(policy) = &o.return_policy {
        node["hasMerchantReturnPolicy"] = return_policy(policy);
    }
    node
}

fn aggregate_rating(rating: &AggregateRating) -> Value {
    json!({
        "@type": "AggregateRating",
        "ratingValue": format_hundredths(rating.rating_value_hundredths),
        "reviewCount": rating.review_count,
        "bestRating": rating.best_rating,
        "worstRating": rating.worst_rating,
    })
}

fn apply_identifiers(
    node: &mut Value,
    sku: &Option<String>,
    gtin: &Option<String>,
    mpn: &Option<String>,
) {
    if let Some(value) = sku {
        node["sku"] = json!(value);
    }
    if let Some(value) = gtin {
        node["gtin"] = json!(value);
    }
    if let Some(value) = mpn {
        node["mpn"] = json!(value);
    }
}

fn product_variant(variant: &ProductVariant) -> Value {
    let mut node = json!({
        "@type": "Product",
        "name": variant.name,
        "url": variant.url,
    });
    apply_identifiers(&mut node, &variant.sku, &variant.gtin, &variant.mpn);
    if !variant.images.is_empty() {
        node["image"] = json!(variant.images);
    }
    let mut additional = Vec::new();
    for (key, value) in &variant.attributes {
        let trimmed = key.trim();
        if STANDARD_VARIANT_PROPERTIES.contains(&trimmed) {
            node[trimmed] = json!(value);
        } else {
            additional.push(json!({
                "@type": "PropertyValue",
                "name": trimmed,
                "value": value,
            }));
        }
    }
    if !additional.is_empty() {
        node["additionalProperty"] = Value::Array(additional);
    }
    node["offers"] = rich_offer(&variant.offer);
    node
}

fn rich_product_node(product: &RichProduct, p: &Page) -> Value {
    let is_group = !product.variants.is_empty();
    let (node_type, id_suffix) = if is_group {
        ("ProductGroup", "#productgroup")
    } else {
        ("Product", "#product")
    };
    let mut node = json!({
        "@type": node_type,
        "@id": format!("{}{id_suffix}", p.canonical),
        "name": product.name,
        "url": p.canonical,
    });
    apply_identifiers(&mut node, &product.sku, &product.gtin, &product.mpn);
    if let Some(brand) = &product.brand {
        node["brand"] = json!({"@type": "Brand", "name": brand});
    }
    match &product.description {
        Some(desc) if !desc.trim().is_empty() => node["description"] = json!(desc),
        _ if !p.description.trim().is_empty() => node["description"] = json!(p.description),
        _ => {}
    }
    if !product.images.is_empty() {
        node["image"] = json!(product.images);
    } else if let Some(url) = &p.image {
        node["image"] = json!(url);
    }
    if let Some(rating) = &product.rating {
        node["aggregateRating"] = aggregate_rating(rating);
    }
    if is_group {
        if let Some(group_id) = &product.product_group_id {
            node["productGroupID"] = json!(group_id);
        }
        if !product.varies_by.is_empty() {
            node["variesBy"] = json!(
                product
                    .varies_by
                    .iter()
                    .map(|v| map_varies_by(v))
                    .collect::<Vec<_>>()
            );
        }
        node["hasVariant"] = Value::Array(product.variants.iter().map(product_variant).collect());
    } else if !product.offers.is_empty() {
        node["offers"] = Value::Array(product.offers.iter().map(rich_offer).collect());
    }
    node
}

fn merchant_node(entity: &MerchantEntity, id: &str) -> Value {
    let mut node = json!({
        "@type": entity.kind.as_str(),
        "@id": id,
        "name": entity.name,
        "url": entity.url,
    });
    if let Some(logo) = &entity.logo {
        node["logo"] = json!(logo);
    }
    if let Some(telephone) = &entity.telephone {
        node["telephone"] = json!(telephone);
    }
    if let Some(email) = &entity.email {
        node["email"] = json!(email);
    }
    if let Some(addr) = &entity.address {
        let mut postal = json!({
            "@type": "PostalAddress",
            "addressCountry": addr.country,
        });
        if let Some(street) = &addr.street {
            postal["streetAddress"] = json!(street);
        }
        if let Some(locality) = &addr.locality {
            postal["addressLocality"] = json!(locality);
        }
        if let Some(region) = &addr.region {
            postal["addressRegion"] = json!(region);
        }
        if let Some(postal_code) = &addr.postal_code {
            postal["postalCode"] = json!(postal_code);
        }
        node["address"] = postal;
    }
    if !entity.same_as.is_empty() {
        node["sameAs"] = json!(entity.same_as);
    }
    if !entity.opening_hours.is_empty() {
        node["openingHoursSpecification"] = Value::Array(
            entity
                .opening_hours
                .iter()
                .map(|hours| {
                    json!({
                        "@type": "OpeningHoursSpecification",
                        "dayOfWeek": hours.days.iter().map(|d| d.schema_name()).collect::<Vec<_>>(),
                        "opens": hours.opens,
                        "closes": hours.closes,
                    })
                })
                .collect(),
        );
    }
    node
}

fn collection_node(collection: &Collection, id: &str) -> Value {
    let elements: Vec<Value> = collection
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut entry = json!({
                "@type": "ListItem",
                "position": i + 1,
                "name": item.name,
                "url": item.url,
            });
            if let Some(image) = &item.image {
                entry["image"] = json!(image);
            }
            entry
        })
        .collect();
    json!({
        "@type": "ItemList",
        "@id": id,
        "name": collection.name,
        "numberOfItems": collection.items.len(),
        "itemListElement": elements,
    })
}

fn faq_node(items: &[FaqItem], id: &str) -> Value {
    let entries: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "@type": "Question",
                "name": item.question,
                "acceptedAnswer": {
                    "@type": "Answer",
                    "text": item.answer,
                },
            })
        })
        .collect();
    json!({
        "@type": "FAQPage",
        "@id": id,
        "mainEntity": entries,
    })
}

fn describe(p: &Page, node: &mut Value) {
    if !p.description.trim().is_empty() {
        node["description"] = json!(p.description);
    }
    if let Some(url) = &p.image {
        node["image"] = json!(url);
    }
}

pub(super) fn structured(
    p: &Page,
    merchant: Option<&str>,
    options: &HeadOptions,
    site: &Origin,
) -> String {
    let mut page = json!({"@type":"WebPage","@id":format!("{}#webpage",p.canonical),
        "name":p.title,"url":p.canonical,"inLanguage":p.language});
    describe(p, &mut page);
    let mut associated = Vec::new();
    let site_url = format!("{}/", site.ascii_serialization());
    let website_id = format!("{site_url}#website");
    if let Some(entity) = &options.merchant {
        let org_id = format!("{site_url}#organization");
        page["isPartOf"] = json!({"@id": website_id});
        associated.push(merchant_node(entity, &org_id));
        let mut website = json!({
            "@type": "WebSite",
            "@id": website_id,
            "name": entity.name,
            "url": site_url,
            "publisher": {"@id": org_id},
        });
        if let Some(target) = &entity.search_action_target {
            website["potentialAction"] = json!({
                "@type": "SearchAction",
                "target": target,
                "query-input": "required name=search_term_string",
            });
        }
        associated.push(website);
    } else if let Some(name) = merchant {
        page["isPartOf"] = json!({"@id": website_id});
        associated.push(json!({"@type":"WebSite","@id":website_id,"name":name,"url":site_url}));
    }
    if p.breadcrumbs.len() >= 2 {
        let id = format!("{}#breadcrumb", p.canonical);
        let steps = p
            .breadcrumbs
            .iter()
            .enumerate()
            .map(|(i, (name, url))| {
                json!({"@type":"ListItem","position":i+1,"name":name,"item":url})
            })
            .collect::<Vec<_>>();
        page["breadcrumb"] = json!({"@id":id});
        associated.push(json!({"@type":"BreadcrumbList","@id":id,"itemListElement":steps}));
    }
    if let Some(collection) = &options.collection {
        let id = format!("{}#itemlist", p.canonical);
        page["@type"] = json!("CollectionPage");
        page["mainEntity"] = json!({"@id": id});
        associated.push(collection_node(collection, &id));
    }
    if let Some(rich) = &options.rich_product {
        let node = rich_product_node(rich, p);
        page["mainEntity"] = json!({"@id": node["@id"]});
        associated.push(node);
    } else if let Some(product) = &p.product {
        let id = format!("{}#product", p.canonical);
        page["mainEntity"] = json!({"@id":id});
        let mut node = json!({"@type":"Product","@id":id,"name":product.name,"url":p.canonical});
        describe(p, &mut node);
        if !product.offers.is_empty() {
            node["offers"] = Value::Array(product.offers.iter().map(offer).collect());
        }
        associated.push(node);
    }
    if !options.faq.is_empty() {
        let id = format!("{}#faq", p.canonical);
        associated.push(faq_node(&options.faq, &id));
    }
    associated.insert(0, page);
    json!({"@context":"https://schema.org","@graph":associated}).to_string()
}
