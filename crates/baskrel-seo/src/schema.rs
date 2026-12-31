//! Modern ecommerce Schema.org types and validation helpers.

use crate::{Error, local, origin, sitemap::validate_lastmod, valid_label, validate_offer_amount};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use url::Origin;

const MAX_COUNTRIES: usize = 250;
const MAX_IMAGES: usize = 50;
const MAX_SAME_AS: usize = 20;
const MAX_COLLECTION_ITEMS: usize = 500;
const MAX_FAQ_ITEMS: usize = 50;
const MAX_FAQ_QUESTION_CHARS: usize = 500;
const MAX_FAQ_ANSWER_CHARS: usize = 4000;
const MAX_VARIES_BY_CHARS: usize = 64;
const MAX_ATTR_KEY_CHARS: usize = 64;
const SEARCH_TERM_PLACEHOLDER: &str = "{search_term_string}";

pub(crate) const STANDARD_VARIANT_PROPERTIES: &[&str] = &[
    "size",
    "color",
    "material",
    "pattern",
    "suggestedGender",
    "suggestedAge",
];

/// Schema.org availability status for a product offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AvailabilityStatus {
    InStock,
    OutOfStock,
    PreOrder,
    BackOrder,
    LimitedAvailability,
    OnlineOnly,
    InStoreOnly,
    Discontinued,
}

impl AvailabilityStatus {
    /// Return the canonical Schema.org URL for this availability status.
    pub fn schema_url(self) -> &'static str {
        match self {
            Self::InStock => "https://schema.org/InStock",
            Self::OutOfStock => "https://schema.org/OutOfStock",
            Self::PreOrder => "https://schema.org/PreOrder",
            Self::BackOrder => "https://schema.org/BackOrder",
            Self::LimitedAvailability => "https://schema.org/LimitedAvailability",
            Self::OnlineOnly => "https://schema.org/OnlineOnly",
            Self::InStoreOnly => "https://schema.org/InStoreOnly",
            Self::Discontinued => "https://schema.org/Discontinued",
        }
    }
}

/// Schema.org condition for an offered item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemCondition {
    NewCondition,
    RefurbishedCondition,
    UsedCondition,
    DamagedCondition,
}

impl ItemCondition {
    /// Return the canonical Schema.org URL for this item condition.
    pub fn schema_url(self) -> &'static str {
        match self {
            Self::NewCondition => "https://schema.org/NewCondition",
            Self::RefurbishedCondition => "https://schema.org/RefurbishedCondition",
            Self::UsedCondition => "https://schema.org/UsedCondition",
            Self::DamagedCondition => "https://schema.org/DamagedCondition",
        }
    }
}

/// Exact minor-unit shipping rate for a destination region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShippingRate {
    pub currency: String,
    pub amount_cents: i64,
}

/// Handling and transit day ranges for shipping estimates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryTime {
    pub handling_min_days: u16,
    pub handling_max_days: u16,
    pub transit_min_days: u16,
    pub transit_max_days: u16,
}

/// Shipping rate and optional delivery window for destination countries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShippingDetail {
    pub destination_countries: Vec<String>,
    pub rate: ShippingRate,
    pub delivery_time: Option<DeliveryTime>,
}

/// Merchant return policy attached to an offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnPolicy {
    pub applicable_countries: Vec<String>,
    pub return_window_days: Option<u16>,
    pub free_return: Option<bool>,
    pub merchant_return_link: Option<String>,
}

/// Structured offer with exact integer minor-unit pricing, shipping, and returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichOffer {
    pub url: String,
    pub price_cents: i64,
    pub currency: String,
    pub availability: AvailabilityStatus,
    pub sku: Option<String>,
    pub price_valid_until: Option<String>,
    pub item_condition: Option<ItemCondition>,
    pub shipping_details: Vec<ShippingDetail>,
    pub return_policy: Option<ReturnPolicy>,
}

/// Aggregate rating represented in exact integer hundredths (e.g. `485` -> `"4.85"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregateRating {
    pub rating_value_hundredths: u16,
    pub review_count: u64,
    pub best_rating: u8,
    pub worst_rating: u8,
}

/// One purchasable variant inside a `ProductGroup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductVariant {
    pub name: String,
    pub sku: Option<String>,
    pub gtin: Option<String>,
    pub mpn: Option<String>,
    pub url: String,
    pub images: Vec<String>,
    pub attributes: BTreeMap<String, String>,
    pub offer: RichOffer,
}

/// Rich product or `ProductGroup` structured data payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichProduct {
    pub name: String,
    pub sku: Option<String>,
    pub gtin: Option<String>,
    pub mpn: Option<String>,
    pub brand: Option<String>,
    pub description: Option<String>,
    pub images: Vec<String>,
    pub product_group_id: Option<String>,
    pub varies_by: Vec<String>,
    pub variants: Vec<ProductVariant>,
    pub offers: Vec<RichOffer>,
    pub rating: Option<AggregateRating>,
}

/// Schema.org merchant node type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MerchantKind {
    Organization,
    LocalBusiness,
    Store,
}

impl MerchantKind {
    /// Return the Schema.org `@type` string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "Organization",
            Self::LocalBusiness => "LocalBusiness",
            Self::Store => "Store",
        }
    }
}

/// Structured postal address for a merchant or retail location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostalAddress {
    #[serde(default)]
    pub street: Option<String>,
    #[serde(default)]
    pub locality: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub postal_code: Option<String>,
    pub country: String,
}

/// Day of week for opening hours specifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DayOfWeek {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl DayOfWeek {
    /// Return the Schema.org day-of-week name.
    pub fn schema_name(self) -> &'static str {
        match self {
            Self::Monday => "Monday",
            Self::Tuesday => "Tuesday",
            Self::Wednesday => "Wednesday",
            Self::Thursday => "Thursday",
            Self::Friday => "Friday",
            Self::Saturday => "Saturday",
            Self::Sunday => "Sunday",
        }
    }
}

/// Opening hours range (`HH:MM`, 24-hour clock) for one or more days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpeningHours {
    pub days: Vec<DayOfWeek>,
    pub opens: String,
    pub closes: String,
}

/// Storefront organization, local business, or retail store identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MerchantEntity {
    pub kind: MerchantKind,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub logo: Option<String>,
    #[serde(default)]
    pub telephone: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub address: Option<PostalAddress>,
    #[serde(default)]
    pub same_as: Vec<String>,
    #[serde(default)]
    pub opening_hours: Vec<OpeningHours>,
    #[serde(default)]
    pub search_action_target: Option<String>,
}

/// Single entry inside a collection page `ItemList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionItem {
    pub name: String,
    pub url: String,
    pub image: Option<String>,
}

/// Collection page `ItemList` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub name: String,
    pub items: Vec<CollectionItem>,
}

/// Question and accepted answer entry for `FAQPage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FaqItem {
    pub question: String,
    pub answer: String,
}

impl MerchantEntity {
    /// Name and postal address, one part per line, for the seller text on a document.
    /// Save the result with the issued document; later address edits must not change it.
    pub fn document_block(&self) -> String {
        let mut lines = vec![self.name.clone()];
        if let Some(addr) = &self.address {
            lines.extend(addr.street.clone());
            let place: Vec<_> = [&addr.locality, &addr.region, &addr.postal_code]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect();
            if !place.is_empty() {
                lines.push(place.join(" "));
            }
            lines.push(addr.country.clone());
        }
        lines.join("\n")
    }

    /// Validate merchant URL, contact fields, address, hours, profiles, and search template.
    pub fn validate(&self) -> Result<(), Error> {
        let site = origin(&self.url)?;
        self.validate_with_origin(&site)
    }

    pub(crate) fn validate_with_origin(&self, site: &Origin) -> Result<(), Error> {
        if !valid_schema_label(&self.name) {
            return Err(Error::Schema);
        }
        local(&self.url, site)?;
        if let Some(logo) = &self.logo {
            origin(logo)?;
        }
        if let Some(tel) = &self.telephone
            && !valid_schema_label(tel)
        {
            return Err(Error::Schema);
        }
        if let Some(email) = &self.email {
            validate_email(email)?;
        }
        if let Some(addr) = &self.address {
            addr.validate()?;
        }
        if self.same_as.len() > MAX_SAME_AS {
            return Err(Error::Schema);
        }
        for profile in &self.same_as {
            origin(profile)?;
        }
        for hours in &self.opening_hours {
            hours.validate()?;
        }
        if let Some(target) = &self.search_action_target {
            validate_search_action_target(target, site)?;
        }
        Ok(())
    }
}

impl PostalAddress {
    fn validate(&self) -> Result<(), Error> {
        validate_country_code(&self.country)?;
        for field in [
            &self.street,
            &self.locality,
            &self.region,
            &self.postal_code,
        ]
        .into_iter()
        .flatten()
        {
            if !valid_schema_label(field) {
                return Err(Error::Schema);
            }
        }
        Ok(())
    }
}

impl OpeningHours {
    fn validate(&self) -> Result<(), Error> {
        if self.days.is_empty() {
            return Err(Error::Schema);
        }
        let opens = parse_hh_mm(&self.opens)?;
        let closes = parse_hh_mm(&self.closes)?;
        if opens >= closes {
            return Err(Error::Schema);
        }
        Ok(())
    }
}

impl DeliveryTime {
    fn validate(&self) -> Result<(), Error> {
        if self.handling_min_days > self.handling_max_days
            || self.transit_min_days > self.transit_max_days
        {
            return Err(Error::Schema);
        }
        Ok(())
    }
}

impl ShippingDetail {
    fn validate(&self) -> Result<(), Error> {
        validate_country_list(&self.destination_countries)?;
        validate_offer_amount(&self.rate.currency, self.rate.amount_cents)?;
        if let Some(delivery) = &self.delivery_time {
            delivery.validate()?;
        }
        Ok(())
    }
}

impl ReturnPolicy {
    fn validate(&self) -> Result<(), Error> {
        validate_country_list(&self.applicable_countries)?;
        if let Some(link) = &self.merchant_return_link {
            origin(link)?;
        }
        Ok(())
    }
}

impl RichOffer {
    fn validate(&self, site: &Origin) -> Result<(), Error> {
        local(&self.url, site)?;
        validate_offer_amount(&self.currency, self.price_cents)?;
        if let Some(sku) = &self.sku
            && !valid_schema_label(sku)
        {
            return Err(Error::Schema);
        }
        if let Some(date) = &self.price_valid_until {
            validate_lastmod(date).map_err(|_| Error::Schema)?;
        }
        for detail in &self.shipping_details {
            detail.validate()?;
        }
        if let Some(policy) = &self.return_policy {
            policy.validate()?;
        }
        Ok(())
    }
}

impl AggregateRating {
    fn validate(&self) -> Result<(), Error> {
        if self.worst_rating < 1 || self.best_rating <= self.worst_rating || self.review_count == 0
        {
            return Err(Error::Schema);
        }
        let min_val = u16::from(self.worst_rating) * 100;
        let max_val = u16::from(self.best_rating) * 100;
        if !(min_val..=max_val).contains(&self.rating_value_hundredths) {
            return Err(Error::Schema);
        }
        Ok(())
    }
}

impl ProductVariant {
    fn validate(&self, site: &Origin) -> Result<(), Error> {
        if !valid_label(&self.name) {
            return Err(Error::Schema);
        }
        validate_identifiers(&self.sku, &self.gtin, &self.mpn)?;
        local(&self.url, site)?;
        validate_images(&self.images)?;
        let mut seen_keys = BTreeSet::new();
        for (key, value) in &self.attributes {
            if !valid_schema_label(key)
                || key.chars().count() > MAX_ATTR_KEY_CHARS
                || !seen_keys.insert(key.trim())
                || !valid_label(value)
            {
                return Err(Error::Schema);
            }
        }
        self.offer.validate(site)
    }
}

impl RichProduct {
    pub(crate) fn validate(&self, site: &Origin) -> Result<(), Error> {
        if !valid_label(&self.name) {
            return Err(Error::Schema);
        }
        if !self.variants.is_empty() && !self.offers.is_empty() {
            return Err(Error::Schema);
        }
        validate_identifiers(&self.sku, &self.gtin, &self.mpn)?;
        if let Some(brand) = &self.brand
            && !valid_schema_label(brand)
        {
            return Err(Error::Schema);
        }
        if let Some(desc) = &self.description
            && desc.contains('\0')
        {
            return Err(Error::Schema);
        }
        if let Some(group_id) = &self.product_group_id
            && !valid_schema_label(group_id)
        {
            return Err(Error::Schema);
        }
        validate_images(&self.images)?;
        for prop in &self.varies_by {
            validate_varies_by(prop)?;
        }
        for variant in &self.variants {
            variant.validate(site)?;
        }
        for offer in &self.offers {
            offer.validate(site)?;
        }
        if let Some(rating) = &self.rating {
            rating.validate()?;
        }
        Ok(())
    }
}

impl Collection {
    pub(crate) fn validate(&self, site: &Origin) -> Result<(), Error> {
        if !valid_label(&self.name) || self.items.len() > MAX_COLLECTION_ITEMS {
            return Err(Error::Schema);
        }
        for item in &self.items {
            if !valid_label(&item.name) {
                return Err(Error::Schema);
            }
            local(&item.url, site)?;
            if let Some(image) = &item.image {
                origin(image)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn validate_faq(items: &[FaqItem]) -> Result<(), Error> {
    if items.len() > MAX_FAQ_ITEMS {
        return Err(Error::Schema);
    }
    for item in items {
        if !valid_faq_text(&item.question, MAX_FAQ_QUESTION_CHARS)
            || !valid_faq_text(&item.answer, MAX_FAQ_ANSWER_CHARS)
        {
            return Err(Error::Schema);
        }
    }
    Ok(())
}

pub(crate) fn format_cents(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

pub(crate) fn format_hundredths(hundredths: u16) -> String {
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

pub(crate) fn map_varies_by(raw: &str) -> String {
    let trimmed = raw.trim();
    if STANDARD_VARIANT_PROPERTIES.contains(&trimmed) {
        format!("https://schema.org/{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

fn valid_schema_label(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}

fn valid_faq_text(s: &str, max_chars: usize) -> bool {
    !s.trim().is_empty() && !s.contains('\0') && s.chars().count() <= max_chars
}

fn validate_varies_by(raw: &str) -> Result<(), Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_VARIES_BY_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(Error::Schema);
    }
    Ok(())
}

fn validate_identifiers(
    sku: &Option<String>,
    gtin: &Option<String>,
    mpn: &Option<String>,
) -> Result<(), Error> {
    for value in [sku, gtin, mpn].into_iter().flatten() {
        if !valid_schema_label(value) {
            return Err(Error::Schema);
        }
    }
    Ok(())
}

fn validate_images(images: &[String]) -> Result<(), Error> {
    if images.len() > MAX_IMAGES {
        return Err(Error::Schema);
    }
    for url in images {
        origin(url)?;
    }
    Ok(())
}

fn validate_country_list(countries: &[String]) -> Result<(), Error> {
    if countries.is_empty() || countries.len() > MAX_COUNTRIES {
        return Err(Error::Schema);
    }
    for code in countries {
        validate_country_code(code)?;
    }
    Ok(())
}

fn validate_country_code(code: &str) -> Result<(), Error> {
    if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(Error::Schema);
    }
    Ok(())
}

fn validate_email(email: &str) -> Result<(), Error> {
    if email.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Error::Schema);
    }
    let Some((local_part, domain)) = email.split_once('@') else {
        return Err(Error::Schema);
    };
    if local_part.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(Error::Schema);
    }
    Ok(())
}

fn validate_search_action_target(target: &str, site: &Origin) -> Result<(), Error> {
    if target.chars().any(|c| c.is_control() || c.is_whitespace())
        || target.matches(SEARCH_TERM_PLACEHOLDER).count() != 1
    {
        return Err(Error::Schema);
    }
    let Some(rest) = target.strip_prefix("https://") else {
        return Err(Error::Schema);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.contains('{') || authority.contains('}') {
        return Err(Error::Schema);
    }
    let replaced = target.replace(SEARCH_TERM_PLACEHOLDER, "SEARCHTERM");
    if replaced.contains('{') || replaced.contains('}') {
        return Err(Error::Schema);
    }
    local(&replaced, site)
}

fn parse_hh_mm(raw: &str) -> Result<u16, Error> {
    let bytes = raw.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return Err(Error::Schema);
    }
    let hour = parse_two_digits(&bytes[0..2])?;
    let minute = parse_two_digits(&bytes[3..5])?;
    if hour > 23 || minute > 59 {
        return Err(Error::Schema);
    }
    Ok(hour * 60 + minute)
}

fn parse_two_digits(bytes: &[u8]) -> Result<u16, Error> {
    if !bytes.iter().all(u8::is_ascii_digit) {
        return Err(Error::Schema);
    }
    Ok(u16::from(bytes[0] - b'0') * 10 + u16::from(bytes[1] - b'0'))
}
