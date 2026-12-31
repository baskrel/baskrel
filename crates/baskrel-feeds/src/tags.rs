//! Consent-gated Google Tag Manager and Meta Pixel markup for a storefront page.

use serde_json::{Value, json};

use crate::Error;
use crate::analytics::{
    AnalyticsConsent, AnalyticsEvent, AnalyticsEventKind, is_emission_permitted, validate_event,
};
use crate::catalog_feed::format_exact_price;

const MAX_ID_LEN: usize = 20;
const MAX_NONCE_LEN: usize = 128;
/// Base64 length of the 128 random bits a CSP nonce needs.
const MIN_NONCE_LEN: usize = 22;

/// Tags a store has configured. Leave Meta unset when the container already runs that Pixel.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TrackingTags {
    gtm_container: Option<String>,
    meta_pixel: Option<String>,
}

impl TrackingTags {
    /// Accepts a `GTM-…` container ID and a numeric Meta Pixel ID.
    pub fn new(gtm_container: Option<&str>, meta_pixel: Option<&str>) -> Result<Self, Error> {
        let gtm_valid = gtm_container.is_none_or(|id| {
            id.len() <= MAX_ID_LEN
                && id.strip_prefix("GTM-").is_some_and(|rest| {
                    !rest.is_empty()
                        && rest
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                })
        });
        let meta_valid = meta_pixel.is_none_or(|id| {
            !id.is_empty() && id.len() <= MAX_ID_LEN && id.bytes().all(|b| b.is_ascii_digit())
        });
        if !gtm_valid || !meta_valid {
            return Err(Error::InvalidField);
        }
        Ok(Self {
            gtm_container: gtm_container.map(str::to_owned),
            meta_pixel: meta_pixel.map(str::to_owned),
        })
    }

    /// Renders script elements to insert once, unescaped, in the document head.
    ///
    /// Checks the nonce and every event first, so invalid input is an error even without
    /// consent. Then returns an empty string unless `consent` permits analytics. `advertising` is the
    /// shopper's separate advertising choice: without it Meta is omitted and Google's ad
    /// signals are denied. `nonce` must be random for each response and match its CSP.
    ///
    /// Vendor scripts can read the page address, so never render this on a page whose URL
    /// holds a private token.
    pub fn render(
        &self,
        events: &[AnalyticsEvent],
        consent: &AnalyticsConsent,
        advertising: bool,
        nonce: &str,
    ) -> Result<String, Error> {
        if !(MIN_NONCE_LEN..=MAX_NONCE_LEN).contains(&nonce.len())
            || !nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/-_=".contains(&b))
        {
            return Err(Error::InvalidField);
        }
        let payloads = events
            .iter()
            .map(|event| Ok((event, payload(event)?)))
            .collect::<Result<Vec<_>, Error>>()?;
        if !is_emission_permitted(consent) {
            return Ok(String::new());
        }
        let mut out = String::new();
        if let Some(id) = &self.gtm_container {
            out.push_str(&google(id, &payloads, advertising, nonce));
        }
        if let Some(id) = self.meta_pixel.as_ref().filter(|_| advertising) {
            out.push_str(&meta(id, &payloads, nonce));
        }
        Ok(out)
    }
}

struct Payload {
    google: Value,
    meta: Value,
}

fn payload(event: &AnalyticsEvent) -> Result<Payload, Error> {
    validate_event(event)?;
    let money = match (&event.currency, event.value_minor, event.currency_scale) {
        (Some(currency), Some(value), Some(scale)) => Some((currency, value, scale)),
        (None, None, _) if event.kind != AnalyticsEventKind::Purchase => None,
        _ => return Err(Error::InvalidField),
    };
    let mut google_items = Vec::with_capacity(event.items.len());
    let mut meta_items = Vec::with_capacity(event.items.len());
    for item in &event.items {
        let mut google = json!({"item_id": item.item_id, "quantity": item.quantity});
        let mut meta = json!({"id": item.item_id, "quantity": item.quantity});
        if let Some(name) = &item.name {
            google["item_name"] = json!(name);
        }
        if let Some((currency, _, scale)) = money {
            let price = major_units(item.unit_price_minor, currency, scale)?;
            google["price"] = price.clone();
            meta["item_price"] = price;
        }
        google_items.push(google);
        meta_items.push(meta);
    }
    let mut google = json!({"items": google_items});
    let mut meta = json!({});
    if !meta_items.is_empty() {
        meta["contents"] = json!(meta_items);
        meta["content_type"] = json!("product");
    }
    if let Some((currency, value, scale)) = money {
        let value = major_units(value, currency, scale)?;
        for target in [&mut google, &mut meta] {
            target["currency"] = json!(currency);
            target["value"] = value.clone();
        }
    }
    if event.kind == AnalyticsEventKind::Purchase {
        google["transaction_id"] = json!(event.event_id);
    }
    Ok(Payload { google, meta })
}

/// Vendors expect a JSON number in major units, such as `12.5` for 1,250 cents.
fn major_units(minor: i64, currency: &str, scale: u8) -> Result<Value, Error> {
    let formatted = format_exact_price(minor, currency, scale)?;
    let amount = formatted
        .split_once(' ')
        .map_or(formatted.as_str(), |(amount, _)| amount);
    serde_json::from_str(amount).map_err(|_| Error::InvalidField)
}

fn google(
    id: &str,
    events: &[(&AnalyticsEvent, Payload)],
    advertising: bool,
    nonce: &str,
) -> String {
    let ads = if advertising { "granted" } else { "denied" };
    let consent = json!({
        "analytics_storage": "granted",
        "ad_storage": ads,
        "ad_user_data": ads,
        "ad_personalization": ads,
    });
    // Tag Manager recognises consent commands only as an `arguments` object, not an array.
    let mut script = format!(
        "window.dataLayer=window.dataLayer||[];\
         (function(){{dataLayer.push(arguments)}})(\"consent\",\"default\",{});\
         dataLayer.push({{\"gtm.start\":Date.now(),\"event\":\"gtm.js\"}});",
        script_json(&consent)
    );
    for (event, payload) in events {
        let name = match event.kind {
            // The container's own page view trigger fires when it loads.
            AnalyticsEventKind::PageView => continue,
            AnalyticsEventKind::ViewItem => "view_item",
            AnalyticsEventKind::AddToCart => "add_to_cart",
            AnalyticsEventKind::BeginCheckout => "begin_checkout",
            AnalyticsEventKind::Purchase => "purchase",
        };
        let data = json!({
            "event": name,
            "event_id": event.event_id,
            "ecommerce": payload.google,
        });
        // Clearing stops one event's fields merging into the next.
        script.push_str("dataLayer.push({\"ecommerce\":null});dataLayer.push(");
        script.push_str(&script_json(&data));
        script.push_str(");");
    }
    format!(
        "<script nonce=\"{nonce}\">{script}</script>\n\
         <script async nonce=\"{nonce}\" src=\"https://www.googletagmanager.com/gtm.js?id={id}\"></script>\n"
    )
}

fn meta(id: &str, events: &[(&AnalyticsEvent, Payload)], nonce: &str) -> String {
    // Queues calls until Meta's library loads and takes over `callMethod`.
    let mut script = format!(
        "if(!window.fbq){{let n=window.fbq=function(){{\
         n.callMethod?n.callMethod.apply(n,arguments):n.queue.push(arguments)}};\
         window._fbq=window._fbq||n;n.push=n;n.loaded=true;n.version=\"2.0\";n.queue=[]}}\
         fbq(\"init\",\"{id}\");"
    );
    for (event, payload) in events {
        let name = match event.kind {
            AnalyticsEventKind::PageView => "PageView",
            AnalyticsEventKind::ViewItem => "ViewContent",
            AnalyticsEventKind::AddToCart => "AddToCart",
            AnalyticsEventKind::BeginCheckout => "InitiateCheckout",
            AnalyticsEventKind::Purchase => "Purchase",
        };
        // `trackSingle` keeps events out of any other Pixel on the page.
        script.push_str(&format!(
            "fbq(\"trackSingle\",\"{id}\",\"{name}\",{},{});",
            script_json(&payload.meta),
            script_json(&json!({"eventID": event.event_id})),
        ));
    }
    format!(
        "<script nonce=\"{nonce}\">{script}</script>\n\
         <script async nonce=\"{nonce}\" src=\"https://connect.facebook.net/en_US/fbevents.js\"></script>\n"
    )
}

/// Script contents are raw text in HTML, so `<` must never appear in the data.
fn script_json(value: &Value) -> String {
    value.to_string().replace('<', r"\u003c")
}
