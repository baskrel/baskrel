//! Synthetic Boreal Pantry Goods scenario loading and validation.
use crate::clock::Milestones;
use crate::{Outcome, text};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub store_id: u64,
    pub location_id: i64,
    pub register_id: i64,
    pub merchant_name: String,
    pub merchant_domain: String,
    pub provinces: Vec<Province>,
    pub products: Vec<Product>,
    pub bundles: Vec<Bundle>,
    pub option_groups: Vec<OptionGroup>,
    pub coupons: Vec<CouponSpec>,
    pub tier_schedules: Vec<TierSchedule>,
    pub buyers: Vec<Buyer>,
    pub staff: Vec<StaffMember>,
    pub milestones: Milestones,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Province {
    pub code: String,
    pub name: String,
    pub postal_code: String,
    pub rates: Vec<TaxRateSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaxRateSpec {
    pub code: String,
    pub revision_id: i64,
    pub ppm: u32,
    pub compound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Product {
    pub product_id: i64,
    pub variant_id: i64,
    pub sku: String,
    pub kind: ProductKind,
    pub title_en: String,
    pub title_fr: String,
    pub tax_class: String,
    pub unit_price_minor: i64,
    pub initial_on_hand: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductKind {
    Regular,
    Bundle,
    GiftCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub parent_sku: String,
    pub parent_variant_id: i64,
    pub slots: Vec<BundleSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleSlot {
    pub slot_key: String,
    pub min: u32,
    pub max: u32,
    pub options: Vec<BundleOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleOption {
    pub sku: String,
    pub variant_id: i64,
    pub quantity: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionGroup {
    pub group_key: String,
    pub label_en: String,
    pub label_fr: String,
    pub choices: Vec<OptionChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionChoice {
    pub choice_key: String,
    pub label_en: String,
    pub label_fr: String,
    pub price_delta_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CouponSpec {
    pub code: String,
    pub kind: CouponKind,
    pub value: i64,
    pub min_spend_minor: i64,
    pub max_uses: u32,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CouponKind {
    PercentBps,
    FixedMinor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierSchedule {
    pub schedule_key: String,
    pub sku: String,
    pub tiers: Vec<TierBreak>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierBreak {
    pub min: i64,
    pub max: Option<i64>,
    pub unit_price_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Buyer {
    pub buyer_id: i64,
    pub name: String,
    pub email: String,
    pub province: String,
    pub postal_code: String,
    pub company: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaffMember {
    pub actor_id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
}

fn ensure(condition: bool, message: impl Into<String>) -> Outcome<()> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn non_empty(value: &str, label: &str) -> Outcome<()> {
    ensure(
        !value.trim().is_empty(),
        format!("{label} must not be empty"),
    )
}

impl Scenario {
    pub fn load(path: &Path) -> Outcome<Self> {
        let bytes = std::fs::read(path).map_err(text)?;
        let scenario: Self =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        scenario.validate()?;
        Ok(scenario)
    }

    pub fn validate(&self) -> Outcome<()> {
        ensure(self.store_id > 0, "store_id must be positive")?;
        ensure(self.location_id > 0, "location_id must be positive")?;
        ensure(self.register_id > 0, "register_id must be positive")?;
        non_empty(&self.merchant_name, "merchant_name")?;
        ensure(
            self.merchant_domain.ends_with(".example")
                && self.merchant_domain.len() > ".example".len(),
            "merchant_domain must use a reserved .example domain",
        )?;
        let province_codes = self.validate_provinces()?;
        let products_by_sku = self.validate_products()?;
        self.validate_bundles(&products_by_sku)?;
        self.validate_option_groups()?;
        self.validate_coupons()?;
        self.validate_tier_schedules(&products_by_sku)?;
        self.validate_people(&province_codes)?;
        self.validate_milestones()
    }

    fn validate_provinces(&self) -> Outcome<BTreeSet<&str>> {
        ensure(!self.provinces.is_empty(), "provinces must not be empty")?;
        let mut codes = BTreeSet::new();
        for province in &self.provinces {
            non_empty(&province.code, "province.code")?;
            non_empty(&province.name, "province.name")?;
            non_empty(&province.postal_code, "province.postal_code")?;
            ensure(
                codes.insert(province.code.as_str()),
                format!("duplicate province code {}", province.code),
            )?;
            ensure(
                !province.rates.is_empty(),
                format!(
                    "province {} must declare at least one tax rate",
                    province.code
                ),
            )?;
        }
        Ok(codes)
    }

    fn validate_products(&self) -> Outcome<BTreeMap<&str, &Product>> {
        ensure(!self.products.is_empty(), "products must not be empty")?;
        let mut by_sku = BTreeMap::new();
        let mut variant_ids = BTreeSet::new();
        let (mut regular, mut bundle, mut gift_card) = (false, false, false);
        for product in &self.products {
            ensure(product.product_id > 0, "product_id must be positive")?;
            ensure(product.variant_id > 0, "variant_id must be positive")?;
            non_empty(&product.sku, "product.sku")?;
            non_empty(&product.title_en, "product.title_en")?;
            non_empty(&product.title_fr, "product.title_fr")?;
            non_empty(&product.tax_class, "product.tax_class")?;
            ensure(
                product.unit_price_minor > 0,
                "unit_price_minor must be positive",
            )?;
            ensure(
                product.initial_on_hand >= 0,
                "initial_on_hand must be non-negative",
            )?;
            ensure(
                by_sku.insert(product.sku.as_str(), product).is_none(),
                format!("duplicate SKU {}", product.sku),
            )?;
            ensure(
                variant_ids.insert(product.variant_id),
                format!("duplicate variant_id {}", product.variant_id),
            )?;
            match product.kind {
                ProductKind::Regular => regular = true,
                ProductKind::Bundle => bundle = true,
                ProductKind::GiftCard => gift_card = true,
            }
        }
        ensure(regular, "products must include at least one regular item")?;
        ensure(bundle, "products must include at least one bundle parent")?;
        ensure(gift_card, "products must include at least one gift card")?;
        Ok(by_sku)
    }

    fn validate_bundles(&self, products_by_sku: &BTreeMap<&str, &Product>) -> Outcome<()> {
        let mut parents = BTreeSet::new();
        for bundle in &self.bundles {
            let parent = products_by_sku
                .get(bundle.parent_sku.as_str())
                .ok_or_else(|| format!("bundle parent SKU {} not found", bundle.parent_sku))?;
            ensure(
                parent.kind == ProductKind::Bundle,
                format!("bundle parent {} must have kind bundle", bundle.parent_sku),
            )?;
            ensure(
                parent.variant_id == bundle.parent_variant_id,
                format!("bundle parent {} variant_id mismatch", bundle.parent_sku),
            )?;
            ensure(
                parents.insert(bundle.parent_sku.as_str()),
                format!("duplicate bundle definition for {}", bundle.parent_sku),
            )?;
            ensure(!bundle.slots.is_empty(), "bundle slots must not be empty")?;
            let mut slot_keys = BTreeSet::new();
            for slot in &bundle.slots {
                non_empty(&slot.slot_key, "bundle.slot.slot_key")?;
                ensure(
                    slot_keys.insert(slot.slot_key.as_str()),
                    format!("duplicate bundle slot {}", slot.slot_key),
                )?;
                ensure(
                    slot.min <= slot.max,
                    format!("bundle slot {} has min > max", slot.slot_key),
                )?;
                ensure(
                    !slot.options.is_empty(),
                    format!("bundle slot {} must declare options", slot.slot_key),
                )?;
                for opt in &slot.options {
                    let component = products_by_sku
                        .get(opt.sku.as_str())
                        .ok_or_else(|| format!("bundle option SKU {} not found", opt.sku))?;
                    ensure(
                        component.variant_id == opt.variant_id,
                        format!("bundle option {} variant_id mismatch", opt.sku),
                    )?;
                    ensure(opt.quantity > 0, "bundle option quantity must be positive")?;
                }
            }
        }
        Ok(())
    }

    fn validate_option_groups(&self) -> Outcome<()> {
        let mut groups = BTreeSet::new();
        for group in &self.option_groups {
            non_empty(&group.group_key, "option_group.group_key")?;
            ensure(
                groups.insert(group.group_key.as_str()),
                format!("duplicate option group {}", group.group_key),
            )?;
            ensure(
                !group.choices.is_empty(),
                "option group choices must not be empty",
            )?;
            let mut choices = BTreeSet::new();
            for choice in &group.choices {
                non_empty(&choice.choice_key, "option_choice.choice_key")?;
                ensure(
                    choices.insert(choice.choice_key.as_str()),
                    format!("duplicate option choice {}", choice.choice_key),
                )?;
            }
        }
        Ok(())
    }

    fn validate_coupons(&self) -> Outcome<()> {
        let mut codes = BTreeSet::new();
        for coupon in &self.coupons {
            non_empty(&coupon.code, "coupon.code")?;
            ensure(
                codes.insert(coupon.code.as_str()),
                format!("duplicate coupon code {}", coupon.code),
            )?;
            ensure(coupon.value > 0, "coupon.value must be positive")?;
            ensure(
                coupon.min_spend_minor >= 0,
                "coupon.min_spend_minor must be non-negative",
            )?;
            ensure(coupon.max_uses > 0, "coupon.max_uses must be positive")?;
            ensure(
                coupon.valid_from_ms < coupon.valid_until_ms,
                format!("coupon {} validity window is empty", coupon.code),
            )?;
        }
        Ok(())
    }

    fn validate_tier_schedules(&self, products_by_sku: &BTreeMap<&str, &Product>) -> Outcome<()> {
        let mut keys = BTreeSet::new();
        for schedule in &self.tier_schedules {
            non_empty(&schedule.schedule_key, "tier_schedule.schedule_key")?;
            ensure(
                keys.insert(schedule.schedule_key.as_str()),
                format!("duplicate tier schedule {}", schedule.schedule_key),
            )?;
            ensure(
                products_by_sku.contains_key(schedule.sku.as_str()),
                format!("tier schedule SKU {} not found", schedule.sku),
            )?;
            ensure(
                !schedule.tiers.is_empty(),
                "tier schedule tiers must not be empty",
            )?;
            for tier in &schedule.tiers {
                ensure(tier.min > 0, "tier.min must be positive")?;
                ensure(
                    tier.unit_price_minor > 0,
                    "tier.unit_price_minor must be positive",
                )?;
                if let Some(max) = tier.max {
                    ensure(max >= tier.min, "tier.max must be >= tier.min")?;
                }
            }
        }
        Ok(())
    }

    fn validate_people(&self, province_codes: &BTreeSet<&str>) -> Outcome<()> {
        let domain_suffix = format!("@{}", self.merchant_domain);
        ensure(!self.buyers.is_empty(), "buyers must not be empty")?;
        ensure(
            self.buyers.len() >= 6,
            "buyers must include at least 6 entries (indices 0..=5)",
        )?;
        ensure(
            self.buyers[5].company.is_some(),
            "buyer at index 5 must declare a company for the B2B workflow",
        )?;
        let mut buyer_emails = BTreeSet::new();
        let mut buyer_ids = BTreeSet::new();
        for buyer in &self.buyers {
            ensure(buyer.buyer_id > 0, "buyer_id must be positive")?;
            ensure(buyer_ids.insert(buyer.buyer_id), "duplicate buyer_id")?;
            ensure(
                buyer.email.ends_with(&domain_suffix),
                format!("buyer email {} must use {domain_suffix}", buyer.email),
            )?;
            ensure(
                buyer_emails.insert(buyer.email.as_str()),
                format!("duplicate buyer email {}", buyer.email),
            )?;
            ensure(
                province_codes.contains(buyer.province.as_str()),
                format!("buyer province {} not declared", buyer.province),
            )?;
            non_empty(&buyer.postal_code, "buyer.postal_code")?;
        }

        ensure(!self.staff.is_empty(), "staff must not be empty")?;
        ensure(
            self.staff.len() >= 4,
            "staff must include at least 4 members (owner, cashier, fulfillment, finance)",
        )?;
        let mut staff_emails = BTreeSet::new();
        let mut actor_ids = BTreeSet::new();
        let mut staff_roles = BTreeSet::new();
        for member in &self.staff {
            ensure(member.actor_id > 0, "staff actor_id must be positive")?;
            ensure(
                actor_ids.insert(member.actor_id),
                "duplicate staff actor_id",
            )?;
            ensure(
                member.email.ends_with(&domain_suffix),
                format!("staff email {} must use {domain_suffix}", member.email),
            )?;
            ensure(
                staff_emails.insert(member.email.as_str()),
                format!("duplicate staff email {}", member.email),
            )?;
            non_empty(&member.role, "staff.role")?;
            staff_roles.insert(member.role.as_str());
        }
        for required_role in ["owner", "cashier", "fulfillment", "finance"] {
            ensure(
                staff_roles.contains(required_role),
                format!("staff must include role {required_role}"),
            )?;
        }
        ensure(
            self.staff[0].role == "owner"
                && self.staff[1].role == "cashier"
                && self.staff[2].role == "fulfillment"
                && self.staff[3].role == "finance",
            "staff indices 0..=3 must have roles owner, cashier, fulfillment, finance",
        )?;
        Ok(())
    }

    fn validate_milestones(&self) -> Outcome<()> {
        let m = self.milestones;
        let ordered = m.jan_open < m.feb_leap_day
            && m.feb_leap_day < m.mar_dst_spring
            && m.mar_dst_spring < m.jun_midyear
            && m.jun_midyear < m.nov_dst_fall
            && m.nov_dst_fall < m.dec_yearend
            && m.dec_yearend < m.next_year_open;
        ensure(ordered, "milestones must be strictly ordered across 2024")?;
        for (idx, &(year, month, day)) in m.month_ends.iter().enumerate() {
            let expected_month = u8::try_from(idx + 1).expect("month index");
            let expected_day = crate::clock::days_in_month(2024, expected_month);
            ensure(
                year == 2024 && month == expected_month && day == expected_day,
                format!(
                    "month_ends[{idx}] must be (2024, {expected_month}, {expected_day}), got ({year}, {month}, {day})"
                ),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::calendar_milestones_2024;

    #[test]
    fn loads_and_validates_boreal_pantry_2024_and_rejects_bad_input() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/boreal-pantry-2024.json");
        let scenario = Scenario::load(&path).unwrap();
        assert_eq!(scenario.merchant_domain, "borealpantry.example");
        assert!(scenario.provinces.len() >= 3);
        assert!(
            scenario
                .products
                .iter()
                .any(|p| p.kind == ProductKind::Regular)
        );
        assert!(
            scenario
                .products
                .iter()
                .any(|p| p.kind == ProductKind::Bundle)
        );
        assert!(
            scenario
                .products
                .iter()
                .any(|p| p.kind == ProductKind::GiftCard)
        );
        assert!(!scenario.bundles.is_empty());
        for bundle in &scenario.bundles {
            assert!(!bundle.slots.is_empty());
            for slot in &bundle.slots {
                assert!(slot.min <= slot.max);
            }
        }
        assert_eq!(scenario.milestones, calendar_milestones_2024());

        let mut dup_sku = scenario.clone();
        let second_sku = dup_sku.products[0].sku.clone();
        dup_sku.products[1].sku = second_sku;
        assert!(dup_sku.validate().is_err());

        let mut bad_domain = scenario.clone();
        bad_domain.merchant_domain = "borealpantry.com".into();
        assert!(bad_domain.validate().is_err());

        let mut bad_bounds = scenario.clone();
        bad_bounds.bundles[0].slots[0].min = 3;
        bad_bounds.bundles[0].slots[0].max = 1;
        assert!(bad_bounds.validate().is_err());

        let mut bad_buyer_email = scenario.clone();
        bad_buyer_email.buyers[0].email = "buyer@other.example".into();
        assert!(bad_buyer_email.validate().is_err());

        let mut unknown_option = scenario.clone();
        unknown_option.bundles[0].slots[0].options[0].sku = "BP-MISSING".into();
        assert!(unknown_option.validate().is_err());

        let mut too_few_buyers = scenario.clone();
        too_few_buyers.buyers.truncate(5);
        assert!(too_few_buyers.validate().is_err());

        let mut no_b2b_buyer = scenario.clone();
        no_b2b_buyer.buyers[5].company = None;
        assert!(no_b2b_buyer.validate().is_err());

        let mut bad_role = scenario.clone();
        bad_role.staff[2].role = "guest".into();
        assert!(bad_role.validate().is_err());

        let mut bad_month_end = scenario;
        bad_month_end.milestones.month_ends[1] = (2024, 2, 28);
        assert!(bad_month_end.validate().is_err());
    }
}
