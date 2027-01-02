//! Permanent grant codes for this store. Keep distinct grants even when two
//! registrations perform the same action. Do not renumber or recycle a code.
use baskrel_access::{
    Denied, Effect, Kind, Permission, Policy as ApprovalPolicy, Protection, Tier,
};
use baskrel_access_postgres::StoredPermission;
use baskrel_catalog_postgres::mcp::CatalogPermission as C;
use baskrel_coupons_postgres::mcp::CouponPermission as D;
use baskrel_customer_accounts_postgres::mcp::AccountPermission as A;
use baskrel_customer_accounts_postgres::mcp::profile::ProfilePermission as F;
use baskrel_inventory_postgres::mcp::InventoryPermission as I;
use baskrel_orders_postgres::mcp::OrderPermission as O;
use baskrel_seo_postgres::mcp::SeoPermission as S;
use baskrel_shipping_postgres::mcp::ShippingPermission as H;
use baskrel_staff_postgres::policy::PolicyPermission as P;
use baskrel_template_mcp::{Grant as T, Kind as K};
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Grant {
    Catalog(C),
    Inventory(I),
    Accounts(A),
    Seo(S),
    Coupons(D),
    Template(T),
    Policy(P),
    Orders(O),
    Profile(F),
    Shipping(H),
}

use Grant::*;

const GRANTS: &[(u32, Grant)] = &[
    (1, Policy(P::List)),
    (2, Policy(P::Change)),
    (101, Catalog(C::Browse)),
    (102, Catalog(C::Read)),
    (103, Catalog(C::UpsertProduct)),
    (104, Catalog(C::ArchiveProduct)),
    (105, Catalog(C::UpsertVariant)),
    (106, Catalog(C::ArchiveVariant)),
    (107, Catalog(C::EditGallery)),
    (108, Catalog(C::UpsertBundle)),
    (109, Catalog(C::DeactivateBundle)),
    (110, Catalog(C::UpsertOptionGroup)),
    (111, Catalog(C::DeactivateOptionGroup)),
    (112, Catalog(C::UpsertFeeOverride)),
    (113, Catalog(C::ReplaceVariantChoices)),
    (114, Catalog(C::ReplaceGrouped)),
    (201, Inventory(I::ReadStock)),
    (202, Inventory(I::ListLowStock)),
    (301, Accounts(A::Lookup)),
    (302, Accounts(A::ListDirectory)),
    (303, Accounts(A::SetApproval)),
    (304, Accounts(A::AssignTier)),
    (305, Accounts(A::BlockAccount)),
    (306, Accounts(A::UnblockAccount)),
    (307, Profile(F::UpdateProfile)),
    (401, Seo(S::Read)),
    (402, Seo(S::EditEditorial)),
    (403, Seo(S::ResetEditorial)),
    (404, Seo(S::ManageRedirects)),
    (405, Seo(S::EditSiteSettings)),
    (501, Coupons(D::Lookup)),
    (502, Coupons(D::List)),
    (503, Coupons(D::UpsertRule)),
    (504, Coupons(D::ConfirmUpsertRule)),
    (505, Coupons(D::DeactivateRule)),
    (506, Coupons(D::UpsertTierSchedule)),
    (507, Coupons(D::ConfirmUpsertTierSchedule)),
    (508, Coupons(D::CleanupExpired)),
    (601, Template(T::Inspect(K::Invoice))),
    (602, Template(T::Publish(K::Invoice))),
    (603, Template(T::Inspect(K::Email))),
    (604, Template(T::Publish(K::Email))),
    (605, Template(T::Inspect(K::Receipt))),
    (606, Template(T::Publish(K::Receipt))),
    (607, Template(T::Inspect(K::PageBlock))),
    (608, Template(T::Publish(K::PageBlock))),
    (609, Template(T::Inspect(K::Banner))),
    (610, Template(T::Publish(K::Banner))),
    (611, Template(T::Inspect(K::Popup))),
    (612, Template(T::Publish(K::Popup))),
    (701, Orders(O::ListOrders)),
    (702, Orders(O::ReadOrder)),
    (703, Orders(O::ReadTotals)),
    (704, Orders(O::ReadBalance)),
    (705, Orders(O::ReadCustomerNotes)),
    (706, Orders(O::ReadPaymentHistory)),
    (707, Orders(O::CancelCommitted)),
    (708, Orders(O::Refund)),
    (801, Shipping(H::ReadSettings)),
    (802, Shipping(H::ReplaceSettings)),
];

impl Permission for Grant {
    fn protection(self) -> Protection {
        match self {
            Catalog(g) => g.protection(),
            Inventory(g) => g.protection(),
            Accounts(g) => g.protection(),
            Seo(g) => g.protection(),
            Coupons(g) => g.protection(),
            Template(g) => g.protection(),
            Policy(g) => g.protection(),
            Orders(g) => g.protection(),
            Profile(g) => g.protection(),
            Shipping(g) => g.protection(),
        }
    }
}

impl StoredPermission for Grant {
    fn code(self) -> u32 {
        GRANTS
            .iter()
            .find(|(_, g)| *g == self)
            .map_or(0, |(code, _)| *code)
    }

    fn from_code(code: u32) -> Option<Self> {
        GRANTS.iter().find(|(c, _)| *c == code).map(|(_, g)| *g)
    }
}

impl Grant {
    pub fn effect(self) -> u32 {
        match self {
            Catalog(C::ReplaceGrouped) => Catalog(C::UpsertBundle).code(),
            Coupons(D::ConfirmUpsertRule) => Coupons(D::UpsertRule).code(),
            Coupons(D::ConfirmUpsertTierSchedule) => Coupons(D::UpsertTierSchedule).code(),
            _ => self.code(),
        }
    }
}

pub(super) static ACTIONS: LazyLock<Vec<Effect>> = LazyLock::new(|| {
    GRANTS
        .iter()
        .filter(|(code, grant)| *code == grant.effect())
        .map(|&(code, grant)| Effect {
            code,
            kind: match grant {
                Policy(P::List) => Kind::PolicyList,
                Policy(P::Change) => Kind::PolicyChange,
                Accounts(g) => g.effect(code).kind,
                Orders(g) => g.effect(code).kind,
                Profile(g) => g.effect(code).kind,
                Shipping(_) => Kind::Configurable,
                Catalog(_) | Inventory(_) | Seo(_) | Coupons(_) | Template(_) => Kind::Configurable,
            },
        })
        .collect()
});

/// Preserve all legacy routes at adoption, including disabled modules. A
/// stronger rule on any alias applies to the entire effect.
pub fn adopt(owner: u64, overrides: &[(u32, Tier)]) -> Result<ApprovalPolicy, Denied> {
    let mut protections = BTreeMap::new();
    for &(code, grant) in GRANTS {
        if code == 0 || Grant::from_code(code) != Some(grant) || grant.code() != code {
            return Err(Denied::InvalidChange);
        }
        let entry = protections
            .entry(grant.effect())
            .or_insert(Protection::Routine);
        if grant.protection() == Protection::Confirm {
            *entry = Protection::Confirm;
        }
    }
    ApprovalPolicy::from_legacy(
        owner,
        &ACTIONS,
        &protections.into_iter().collect::<Vec<_>>(),
        overrides,
    )
}
