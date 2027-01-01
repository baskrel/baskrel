use crate::bundles::{StoredBundle, validate_bundle_definition};
use crate::options_store::{StoredFeeOverride, StoredOptionGroup, validate_option_group};
use crate::products::{
    DESCRIPTION_BYTES, PURCHASE_NOTE_BYTES, ProductInput, ProductStatus, SHORT_DESCRIPTION_BYTES,
    StoredProduct, StoredVariant, VariantInput, VariantStatus, validate_product_input,
    validate_variant_input,
};
use crate::variant_choices::{StoredVariantChoices, VariantChoices, verified_choices};
use baskrel_access::{Actor, Authorized, Operation, Permission, Protection};
use baskrel_catalog::bundle::{AllowedChild, BundleDefinition, GroupedDefinition, PreparedGrouped};
use baskrel_catalog::choices::{Attribute, Prepared, Values, VariantChoice};
use baskrel_catalog::gallery::{Edit, Gallery, Photo};
use baskrel_catalog::options::{
    OptionChoice, OptionGroup, OptionScope, ProductFeeOverride, SelectionMode,
};
use baskrel_mcp::{Arguments, Error as McpError, Field, Input, Output, Tool};
use baskrel_values::Money;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, Visitor},
};
use std::collections::{BTreeMap, BTreeSet};

/// Permissions for catalog MCP tools.
///
/// Choice replacement, archival (`ArchiveProduct`, `ArchiveVariant`) and deactivation
/// (`DeactivateBundle`, `DeactivateOptionGroup`) require `Protection::Confirm`.
/// The `Routine` upsert tools reject archiving products/variants, mutating
/// already-archived records, deactivating active bundles/option groups,
/// reactivating inactive bundles/option groups, and setting a zero-price bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CatalogPermission {
    Read,
    UpsertProduct,
    ArchiveProduct,
    UpsertVariant,
    ArchiveVariant,
    EditGallery,
    UpsertBundle,
    DeactivateBundle,
    UpsertOptionGroup,
    DeactivateOptionGroup,
    UpsertFeeOverride,
    /// Enumerate products and categories and inspect variants. Excludes stock.
    Browse,
    ReplaceVariantChoices,
    ReplaceGrouped,
}

impl Permission for CatalogPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Read
            | Self::Browse
            | Self::UpsertProduct
            | Self::UpsertVariant
            | Self::EditGallery
            | Self::UpsertBundle
            | Self::UpsertOptionGroup
            | Self::UpsertFeeOverride => Protection::Routine,
            Self::ReplaceVariantChoices
            | Self::ArchiveProduct
            | Self::ArchiveVariant
            | Self::DeactivateBundle
            | Self::ReplaceGrouped
            | Self::DeactivateOptionGroup => Protection::Confirm,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogAction {
    ListProducts {
        after_product_id: Option<i64>,
        limit: i64,
    },
    ListVariants {
        product_id: i64,
    },
    GetVariant {
        variant_id: i64,
    },
    ListCategories,
    GetProduct {
        product_id: i64,
    },
    GetVariantChoices {
        product_id: i64,
    },
    GetGrouped {
        parent_variant_id: i64,
    },
    ReplaceGrouped {
        definition: GroupedDefinition,
        expected_revision: Option<u64>,
    },
    PauseGrouped {
        parent_variant_id: i64,
        expected_revision: u64,
    },
    ReplaceVariantChoices {
        choices: VariantChoices,
        expected_revision: Option<u64>,
    },
    UpsertProduct {
        input: ProductInput,
        expected_revision: Option<u64>,
    },
    ArchiveProduct {
        product_id: i64,
        expected_revision: u64,
    },
    UpsertVariant {
        input: VariantInput,
        expected_revision: Option<u64>,
    },
    ArchiveVariant {
        variant_id: i64,
        expected_revision: u64,
    },
    /// The trusted host adapter must resolve `allowed_photos: &[i64]` server-side
    /// from authoritative store data under the transaction lock when calling
    /// [`crate::apply_gallery_edit`].
    EditGallery {
        product_id: i64,
        expected_revision: i64,
        edit: Edit,
    },
    UpsertBundle {
        definition: BundleDefinition<[u8; 3]>,
        active: bool,
        expected_revision: Option<u64>,
    },
    DeactivateBundle {
        parent_variant_id: i64,
        expected_revision: u64,
    },
    UpsertOptionGroup {
        group: OptionGroup,
        active: bool,
        expected_revision: Option<u64>,
    },
    DeactivateOptionGroup {
        group_id: i64,
        expected_revision: u64,
    },
    UpsertFeeOverride {
        override_rule: ProductFeeOverride,
        expected_revision: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogCommand {
    pub store: u64,
    pub action: CatalogAction,
}

impl Operation for CatalogCommand {
    type Permission = CatalogPermission;

    fn permission(&self) -> Self::Permission {
        match &self.action {
            CatalogAction::ListProducts { .. }
            | CatalogAction::ListVariants { .. }
            | CatalogAction::GetVariant { .. }
            | CatalogAction::ListCategories => CatalogPermission::Browse,
            CatalogAction::GetProduct { .. }
            | CatalogAction::GetVariantChoices { .. }
            | CatalogAction::GetGrouped { .. } => CatalogPermission::Read,
            CatalogAction::ReplaceVariantChoices { .. } => CatalogPermission::ReplaceVariantChoices,
            CatalogAction::ReplaceGrouped { .. } => CatalogPermission::ReplaceGrouped,
            CatalogAction::PauseGrouped { .. } => CatalogPermission::DeactivateBundle,
            CatalogAction::UpsertProduct { .. } => CatalogPermission::UpsertProduct,
            CatalogAction::ArchiveProduct { .. } => CatalogPermission::ArchiveProduct,
            CatalogAction::UpsertVariant { .. } => CatalogPermission::UpsertVariant,
            CatalogAction::ArchiveVariant { .. } => CatalogPermission::ArchiveVariant,
            CatalogAction::EditGallery { .. } => CatalogPermission::EditGallery,
            CatalogAction::UpsertBundle { .. } => CatalogPermission::UpsertBundle,
            CatalogAction::DeactivateBundle { .. } => CatalogPermission::DeactivateBundle,
            CatalogAction::UpsertOptionGroup { .. } => CatalogPermission::UpsertOptionGroup,
            CatalogAction::DeactivateOptionGroup { .. } => CatalogPermission::DeactivateOptionGroup,
            CatalogAction::UpsertFeeOverride { .. } => CatalogPermission::UpsertFeeOverride,
        }
    }

    fn target(&self) -> u64 {
        let id = match &self.action {
            CatalogAction::ListProducts { .. } | CatalogAction::ListCategories => {
                return self.store;
            }
            CatalogAction::GetVariant { variant_id } => *variant_id,
            CatalogAction::GetGrouped { parent_variant_id } => *parent_variant_id,
            CatalogAction::PauseGrouped {
                parent_variant_id, ..
            } => *parent_variant_id,
            CatalogAction::ReplaceGrouped { definition, .. } => definition.parent_variant_id,
            CatalogAction::ListVariants { product_id }
            | CatalogAction::GetProduct { product_id }
            | CatalogAction::GetVariantChoices { product_id }
            | CatalogAction::ArchiveProduct { product_id, .. }
            | CatalogAction::EditGallery { product_id, .. } => *product_id,
            CatalogAction::ReplaceVariantChoices { choices, .. } => choices.product_id,
            CatalogAction::UpsertProduct { input, .. } => input.product_id,
            CatalogAction::UpsertVariant { input, .. } => input.variant_id,
            CatalogAction::ArchiveVariant { variant_id, .. } => *variant_id,
            CatalogAction::UpsertBundle { definition, .. } => definition.parent_variant_id,
            CatalogAction::DeactivateBundle {
                parent_variant_id, ..
            } => *parent_variant_id,
            CatalogAction::UpsertOptionGroup { group, .. } => group.id,
            CatalogAction::DeactivateOptionGroup { group_id, .. } => *group_id,
            CatalogAction::UpsertFeeOverride { override_rule, .. } => override_rule.product_id,
        };
        u64::try_from(id).unwrap_or(0)
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Self::Permission>) -> bool {
        actor.store == self.store
            && (!matches!(
                self.action,
                CatalogAction::ReplaceGrouped { .. } | CatalogAction::PauseGrouped { .. }
            ) || grants.contains(&CatalogPermission::Read))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredGallery {
    pub store: u64,
    pub gallery: Gallery,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogSnapshot {
    pub store: u64,
    pub product: Option<StoredProduct>,
    pub variant: Option<StoredVariant>,
    /// Locked choice record for replacement. Use None only for creation or unrelated calls.
    pub variant_choices: Option<StoredVariantChoices>,
    pub gallery: Option<StoredGallery>,
    pub bundle: Option<StoredBundle>,
    /// Current parent and referenced child definitions from the locked store.
    pub grouped: Option<crate::StoredGrouped>,
    pub grouped_dependencies: Vec<crate::StoredGrouped>,
    pub option_group: Option<StoredOptionGroup>,
    pub fee_override: Option<StoredFeeOverride>,
}

const GET_PRODUCT_INPUTS: &[Input] = &[Input::Positive("product_id")];
const UPSERT_PRODUCT_INPUTS: &[Input] = &[
    Input::Positive("product_id"),
    Input::Text("slug", 128),
    Input::Text("title", 256),
    Input::Text("description", DESCRIPTION_BYTES),
    Input::Text("short_description", SHORT_DESCRIPTION_BYTES),
    Input::Text("purchase_note", PURCHASE_NOTE_BYTES),
    Input::Text("status", 16),
    Input::Text("tax_class", 64),
    Input::Text("expected_revision", 20),
];
const ARCHIVE_PRODUCT_INPUTS: &[Input] = &[
    Input::Positive("product_id"),
    Input::Text("expected_revision", 20),
];
const UPSERT_VARIANT_INPUTS: &[Input] = &[
    Input::Text("variant_json", 16_384),
    Input::Text("expected_revision", 20),
];
const ARCHIVE_VARIANT_INPUTS: &[Input] = &[
    Input::Positive("variant_id"),
    Input::Text("expected_revision", 20),
];
const EDIT_GALLERY_INPUTS: &[Input] = &[
    Input::Positive("product_id"),
    Input::Text("expected_revision", 20),
    Input::Text("edit_json", 4_096),
];
const UPSERT_BUNDLE_INPUTS: &[Input] = &[
    Input::Text("bundle_json", 32_768),
    Input::Flag("active"),
    Input::Text("expected_revision", 20),
];
const DEACTIVATE_BUNDLE_INPUTS: &[Input] = &[
    Input::Positive("parent_variant_id"),
    Input::Text("expected_revision", 20),
];
const UPSERT_OPTION_GROUP_INPUTS: &[Input] = &[
    Input::Text("group_json", 32_768),
    Input::Flag("active"),
    Input::Text("expected_revision", 20),
];
const DEACTIVATE_OPTION_GROUP_INPUTS: &[Input] = &[
    Input::Positive("group_id"),
    Input::Text("expected_revision", 20),
];
const UPSERT_FEE_OVERRIDE_INPUTS: &[Input] = &[
    Input::Positive("product_id"),
    Input::Positive("group_id"),
    Input::Positive("choice_id"),
    Input::Text("fee_minor", 20),
    Input::Text("expected_revision", 20),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VariantDto {
    variant_id: i64,
    product_id: i64,
    sku: String,
    description: String,
    currency: [u8; 3],
    regular_price_minor: i64,
    sale_price_minor: Option<i64>,
    shipping_class: String,
    selling_unit: String,
    step_thousandths: i64,
    pieces_per_unit: i64,
    min_thousandths: i64,
    max_thousandths: Option<i64>,
    status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowedChildDto {
    variant_id: i64,
    location_id: i64,
    unit_quantity_thousandths: i64,
    max_per_bundle: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleDto {
    parent_variant_id: i64,
    min_slots: u32,
    max_slots: u32,
    currency: [u8; 3],
    fixed_price_minor: i64,
    tax_class: String,
    allowed_children: Vec<AllowedChildDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum OptionScopeDto {
    Category(i64),
    Product(i64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum SelectionModeDto {
    Single,
    Multiple { min: u32, max: u32 },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionChoiceDto {
    id: i64,
    label: String,
    default_fee_minor: i64,
    requires_attachment: bool,
    allowed_media_types: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionGroupDto {
    id: i64,
    scope: OptionScopeDto,
    name: String,
    required: bool,
    mode: SelectionModeDto,
    choices: Vec<OptionChoiceDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PhotoDto {
    id: i64,
    alt: String,
    variant: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum EditDto {
    Add(PhotoDto),
    Remove(i64),
    Move { photo: i64, position: usize },
    Alt { photo: i64, alt: String },
    Assign { photo: i64, variant: Option<i64> },
}

fn ensure_store(snapshot: &CatalogSnapshot) -> Result<u64, McpError> {
    if snapshot.store == 0 {
        return Err(McpError::InvalidArguments);
    }
    Ok(snapshot.store)
}

fn parse_positive_u64(raw: &str) -> Result<u64, McpError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(McpError::InvalidArguments);
    }
    let parsed = raw.parse::<u64>().map_err(|_| McpError::InvalidArguments)?;
    if parsed == 0 {
        return Err(McpError::InvalidArguments);
    }
    Ok(parsed)
}

fn parse_optional_positive_u64(raw: &str) -> Result<Option<u64>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        parse_positive_u64(raw).map(Some)
    }
}

fn parse_non_negative_i64(raw: &str) -> Result<i64, McpError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(McpError::InvalidArguments);
    }
    raw.parse::<i64>().map_err(|_| McpError::InvalidArguments)
}

fn parse_positive_i64_arg(args: &Arguments, key: &str) -> Result<i64, McpError> {
    i64::try_from(args.positive(key)?).map_err(|_| McpError::InvalidArguments)
}

fn check_expected_revision(
    store: u64,
    target_id: i64,
    expected_revision: Option<u64>,
    existing: Option<(u64, i64, u64)>,
) -> Result<(), McpError> {
    match (expected_revision, existing) {
        (None, None) => Ok(()),
        (Some(expected), Some((row_store, row_id, row_rev)))
            if row_store == store && row_id == target_id && row_rev == expected =>
        {
            Ok(())
        }
        _ => Err(McpError::InvalidArguments),
    }
}

fn parse_product_status(raw: &str) -> Result<ProductStatus, McpError> {
    match raw {
        "published" => Ok(ProductStatus::Published),
        "hidden" => Ok(ProductStatus::Hidden),
        "archived" => Ok(ProductStatus::Archived),
        _ => Err(McpError::InvalidArguments),
    }
}

fn parse_variant_status(raw: &str) -> Result<VariantStatus, McpError> {
    match raw {
        "active" => Ok(VariantStatus::Active),
        "hidden" => Ok(VariantStatus::Hidden),
        "archived" => Ok(VariantStatus::Archived),
        _ => Err(McpError::InvalidArguments),
    }
}

fn prepare_get_product(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let product_id = parse_positive_i64_arg(args, "product_id")?;
    Ok(CatalogCommand {
        store,
        action: CatalogAction::GetProduct { product_id },
    })
}

fn prepare_get_variant_choices(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let product_id = parse_positive_i64_arg(args, "product_id")?;
    Ok(CatalogCommand {
        store,
        action: CatalogAction::GetVariantChoices { product_id },
    })
}

const CHOICE_JSON_LIMIT: usize = 32_768;

fn choice_field(value: impl Serialize) -> Result<Field<CatalogPermission>, McpError> {
    let text = serde_json::to_string(&value).map_err(|_| McpError::Unavailable)?;
    if text.chars().count() > CHOICE_JSON_LIMIT {
        return Err(McpError::Unavailable);
    }
    Ok(Field::Untrusted {
        source: "catalog",
        text,
    })
}

/// Read a grouped definition only when the host permits the complete projection.
/// Recheck current authority under the host lock before providing the permit.
pub async fn get_grouped(
    tx: &mut crate::Tx<'_>,
    permit: Authorized<CatalogCommand>,
    allowed: impl FnOnce(Actor, &crate::StoredGrouped) -> bool,
) -> Result<Output<CatalogPermission>, McpError> {
    let (actor, cmd) = permit.into_parts();
    let CatalogAction::GetGrouped { parent_variant_id } = cmd.action else {
        return Err(McpError::InvalidArguments);
    };
    if actor.store != cmd.store {
        return Err(McpError::Unavailable);
    }
    let stored = crate::load_grouped(tx, cmd.store, parent_variant_id)
        .await
        .map_err(|_| McpError::Unavailable)?
        .ok_or(McpError::Unavailable)?;
    if !allowed(actor, &stored) {
        return Err(McpError::Unavailable);
    }
    Ok([
        ("parent_variant_id", Field::Integer(parent_variant_id)),
        (
            "revision",
            Field::Integer(i64::try_from(stored.revision).map_err(|_| McpError::Unavailable)?),
        ),
        ("active", Field::Flag(stored.active)),
        ("definition_json", choice_field(stored.definition)?),
    ]
    .into())
}

/// Apply a permitted replacement while the host holds its current authority
/// lock. The host must check the complete old and proposed projections and
/// commit the command receipt with this transaction.
pub async fn replace_grouped_authorized(
    tx: &mut crate::Tx<'_>,
    permit: Authorized<CatalogCommand>,
    now_ms: i64,
    allowed: impl FnOnce(Actor, Option<&crate::StoredGrouped>, &GroupedDefinition) -> bool,
) -> Result<crate::StoredGrouped, McpError> {
    let (actor, command) = permit.into_parts();
    let CatalogAction::ReplaceGrouped {
        definition,
        expected_revision,
    } = command.action
    else {
        return Err(McpError::InvalidArguments);
    };
    if actor.store != command.store {
        return Err(McpError::Unavailable);
    }
    crate::require_read_committed(tx)
        .await
        .map_err(|_| McpError::Unavailable)?;
    let store = crate::to_positive_i64(command.store).map_err(|_| McpError::Unavailable)?;
    crate::grouped::lock_graph(tx, store)
        .await
        .map_err(|_| McpError::Unavailable)?;
    let current = crate::load_grouped(tx, command.store, definition.parent_variant_id)
        .await
        .map_err(|_| McpError::Unavailable)?;
    if current.as_ref().is_some_and(|item| !item.active)
        || !allowed(actor, current.as_ref(), &definition)
    {
        return Err(McpError::Unavailable);
    }
    crate::upsert_grouped(
        tx,
        command.store,
        &definition,
        true,
        expected_revision,
        actor.person,
        now_ms,
    )
    .await
    .map_err(|_| McpError::Unavailable)
}

/// Pause the exact authorized revision while the host holds its authority lock.
pub async fn pause_grouped_authorized(
    tx: &mut crate::Tx<'_>,
    permit: Authorized<CatalogCommand>,
    now_ms: i64,
    allowed: impl FnOnce(Actor, &crate::StoredGrouped) -> bool,
) -> Result<crate::StoredGrouped, McpError> {
    let (actor, command) = permit.into_parts();
    let CatalogAction::PauseGrouped {
        parent_variant_id,
        expected_revision,
    } = command.action
    else {
        return Err(McpError::InvalidArguments);
    };
    if actor.store != command.store {
        return Err(McpError::Unavailable);
    }
    crate::require_read_committed(tx)
        .await
        .map_err(|_| McpError::Unavailable)?;
    let store = crate::to_positive_i64(command.store).map_err(|_| McpError::Unavailable)?;
    crate::grouped::lock_graph(tx, store)
        .await
        .map_err(|_| McpError::Unavailable)?;
    let current = crate::load_grouped(tx, command.store, parent_variant_id)
        .await
        .map_err(|_| McpError::Unavailable)?
        .ok_or(McpError::Unavailable)?;
    if !current.active || current.revision != expected_revision || !allowed(actor, &current) {
        return Err(McpError::Unavailable);
    }
    crate::upsert_grouped(
        tx,
        command.store,
        &current.definition,
        false,
        Some(expected_revision),
        actor.person,
        now_ms,
    )
    .await
    .map_err(|_| McpError::Unavailable)
}

/// Dispatch a permitted read under the host lock. Only allow a complete
/// definition when every field, product and assigned variant is in scope.
/// Missing, unchecked, denied or oversized results are unavailable. For
/// authorized upgrade review, use [`crate::inspect_choices`] separately.
pub async fn get_variant_choices(
    tx: &mut crate::Tx<'_>,
    permit: Authorized<CatalogCommand>,
    allowed: impl FnOnce(Actor, &VariantChoices) -> bool,
) -> Result<Output<CatalogPermission>, McpError> {
    let (actor, cmd) = permit.into_parts();
    let CatalogAction::GetVariantChoices { product_id } = cmd.action else {
        return Err(McpError::InvalidArguments);
    };
    let (stored, prepared) = verified_choices(tx, cmd.store, &[product_id])
        .await
        .map_err(|_| McpError::Unavailable)?
        .pop()
        .ok_or(McpError::Unavailable)?;
    let choices = stored.choices;
    if !allowed(actor, &choices) {
        return Err(McpError::Unavailable);
    }
    let groups: BTreeMap<_, _> = choices
        .variants
        .iter()
        .filter_map(|row| {
            let groups = prepared.groups(row.variant_id);
            (!groups.is_empty()).then_some((row.variant_id, groups))
        })
        .collect();
    #[derive(Serialize)]
    struct Definition {
        attributes: Vec<Attribute>,
        variants: Vec<VariantChoice>,
    }
    let definition = Definition {
        attributes: choices.attributes,
        variants: choices.variants,
    };
    Ok([
        ("product_id", Field::Integer(product_id)),
        ("revision", Field::Integer(stored.revision as i64)),
        ("choices_json", choice_field(definition)?),
        ("groups_json", choice_field(groups)?),
    ]
    .into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChoicesDto {
    attributes: Vec<AttributeDto>,
    variants: Vec<AssignmentDto>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttributeDto {
    key: String,
    values: Vec<String>,
    default: Option<String>,
    global: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignmentDto {
    variant_id: i64,
    #[serde(deserialize_with = "unique_values")]
    values: Values,
}

fn unique_values<'de, D: Deserializer<'de>>(decoder: D) -> Result<Values, D::Error> {
    struct UniqueValues;
    impl<'de> Visitor<'de> for UniqueValues {
        type Value = Values;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("assignment with unique keys")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut values = Values::new();
            while let Some((key, value)) = map.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate assignment key"));
                }
            }
            Ok(values)
        }
    }
    decoder.deserialize_map(UniqueValues)
}

fn prepare_replace_variant_choices(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let product_id = parse_positive_i64_arg(args, "product_id")?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        product_id,
        expected_revision,
        snapshot
            .variant_choices
            .as_ref()
            .map(|row| (row.store, row.choices.product_id, row.revision)),
    )?;
    let dto: ChoicesDto =
        serde_json::from_str(args.text("choices_json")?).map_err(|_| McpError::InvalidArguments)?;
    let choices = VariantChoices {
        product_id,
        attributes: dto
            .attributes
            .into_iter()
            .map(|a| Attribute {
                key: a.key,
                values: a.values,
                default: a.default,
                global: a.global,
            })
            .collect(),
        variants: dto
            .variants
            .into_iter()
            .map(|v| VariantChoice {
                variant_id: v.variant_id,
                values: v.values,
            })
            .collect(),
    };
    Prepared::new(product_id, &choices.attributes, &choices.variants)
        .map_err(|_| McpError::InvalidArguments)?;
    Ok(CatalogCommand {
        store,
        action: CatalogAction::ReplaceVariantChoices {
            choices,
            expected_revision,
        },
    })
}

fn prepare_upsert_product(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let input = ProductInput {
        product_id: parse_positive_i64_arg(args, "product_id")?,
        slug: args.text("slug")?.to_string(),
        title: args.text("title")?.to_string(),
        description: args.text("description")?.to_string(),
        short_description: args.text("short_description")?.to_string(),
        purchase_note: args.text("purchase_note")?.to_string(),
        status: parse_product_status(args.text("status")?)?,
        tax_class: args.text("tax_class")?.to_string(),
    };
    validate_product_input(&input).map_err(|_| McpError::InvalidArguments)?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        input.product_id,
        expected_revision,
        snapshot
            .product
            .as_ref()
            .map(|p| (p.store, p.product_id, p.revision)),
    )?;
    if input.status == ProductStatus::Archived
        || snapshot
            .product
            .as_ref()
            .is_some_and(|p| p.status == ProductStatus::Archived)
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::UpsertProduct {
            input,
            expected_revision,
        },
    })
}

fn prepare_archive_product(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let product_id = parse_positive_i64_arg(args, "product_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        product_id,
        Some(expected_revision),
        snapshot
            .product
            .as_ref()
            .map(|p| (p.store, p.product_id, p.revision)),
    )?;
    if snapshot
        .product
        .as_ref()
        .is_none_or(|p| p.status == ProductStatus::Archived)
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::ArchiveProduct {
            product_id,
            expected_revision,
        },
    })
}

fn prepare_upsert_variant(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let dto: VariantDto =
        serde_json::from_str(args.text("variant_json")?).map_err(|_| McpError::InvalidArguments)?;
    let input = VariantInput {
        variant_id: dto.variant_id,
        product_id: dto.product_id,
        sku: dto.sku,
        description: dto.description,
        currency: dto.currency,
        regular_price_minor: dto.regular_price_minor,
        sale_price_minor: dto.sale_price_minor,
        shipping_class: dto.shipping_class,
        selling_unit: dto.selling_unit,
        step_thousandths: dto.step_thousandths,
        pieces_per_unit: dto.pieces_per_unit,
        min_thousandths: dto.min_thousandths,
        max_thousandths: dto.max_thousandths,
        status: parse_variant_status(&dto.status)?,
    };
    validate_variant_input(&input).map_err(|_| McpError::InvalidArguments)?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        input.variant_id,
        expected_revision,
        snapshot
            .variant
            .as_ref()
            .map(|v| (v.store, v.variant_id, v.revision)),
    )?;
    if input.status == VariantStatus::Archived
        || input.regular_price_minor == 0
        || input.sale_price_minor == Some(0)
        || snapshot.variant.as_ref().is_some_and(|v| {
            v.status == VariantStatus::Archived || v.product_id != input.product_id
        })
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::UpsertVariant {
            input,
            expected_revision,
        },
    })
}

fn prepare_archive_variant(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let variant_id = parse_positive_i64_arg(args, "variant_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        variant_id,
        Some(expected_revision),
        snapshot
            .variant
            .as_ref()
            .map(|v| (v.store, v.variant_id, v.revision)),
    )?;
    if snapshot
        .variant
        .as_ref()
        .is_none_or(|v| v.status == VariantStatus::Archived)
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::ArchiveVariant {
            variant_id,
            expected_revision,
        },
    })
}

fn prepare_edit_gallery(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let product_id = parse_positive_i64_arg(args, "product_id")?;
    let expected_revision_u64 = parse_positive_u64(args.text("expected_revision")?)?;
    let expected_revision =
        i64::try_from(expected_revision_u64).map_err(|_| McpError::InvalidArguments)?;
    let Some(stored) = &snapshot.gallery else {
        return Err(McpError::InvalidArguments);
    };
    if stored.store != store
        || stored.gallery.product != product_id
        || stored.gallery.revision != expected_revision
    {
        return Err(McpError::InvalidArguments);
    }
    let edit_dto: EditDto =
        serde_json::from_str(args.text("edit_json")?).map_err(|_| McpError::InvalidArguments)?;
    let edit = match edit_dto {
        EditDto::Add(p) => Edit::Add(Photo {
            id: p.id,
            alt: p.alt,
            variant: p.variant,
        }),
        EditDto::Remove(id) => Edit::Remove(id),
        EditDto::Move { photo, position } => Edit::Move { photo, position },
        EditDto::Alt { photo, alt } => Edit::Alt { photo, alt },
        EditDto::Assign { photo, variant } => Edit::Assign { photo, variant },
    };
    Ok(CatalogCommand {
        store,
        action: CatalogAction::EditGallery {
            product_id,
            expected_revision,
            edit,
        },
    })
}

fn prepare_upsert_bundle(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let dto: BundleDto =
        serde_json::from_str(args.text("bundle_json")?).map_err(|_| McpError::InvalidArguments)?;
    let active = args.flag("active")?;
    let definition = BundleDefinition {
        parent_variant_id: dto.parent_variant_id,
        min_slots: dto.min_slots,
        max_slots: dto.max_slots,
        fixed_price: Money::from_minor(dto.fixed_price_minor, dto.currency),
        tax_class: dto.tax_class,
        allowed_children: dto
            .allowed_children
            .into_iter()
            .map(|c| AllowedChild {
                variant_id: c.variant_id,
                location_id: c.location_id,
                unit_quantity_thousandths: c.unit_quantity_thousandths,
                max_per_bundle: c.max_per_bundle,
            })
            .collect(),
    };
    validate_bundle_definition(&definition).map_err(|_| McpError::InvalidArguments)?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        definition.parent_variant_id,
        expected_revision,
        snapshot
            .bundle
            .as_ref()
            .map(|b| (b.store, b.definition.parent_variant_id, b.revision)),
    )?;
    if definition.fixed_price.minor == 0
        || snapshot.bundle.as_ref().is_some_and(|b| b.active != active)
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::UpsertBundle {
            definition,
            active,
            expected_revision,
        },
    })
}

fn prepare_deactivate_bundle(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let parent_variant_id = parse_positive_i64_arg(args, "parent_variant_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        parent_variant_id,
        Some(expected_revision),
        snapshot
            .bundle
            .as_ref()
            .map(|b| (b.store, b.definition.parent_variant_id, b.revision)),
    )?;
    if snapshot.bundle.as_ref().is_none_or(|b| !b.active) {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::DeactivateBundle {
            parent_variant_id,
            expected_revision,
        },
    })
}

fn prepare_replace_grouped(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let input = args.text("definition_json")?;
    let definition: GroupedDefinition =
        serde_json::from_str(input).map_err(|_| McpError::InvalidArguments)?;
    let raw: serde_json::Value =
        serde_json::from_str(input).map_err(|_| McpError::InvalidArguments)?;
    if serde_json::to_value(&definition).map_err(|_| McpError::InvalidArguments)? != raw {
        return Err(McpError::InvalidArguments);
    }
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        definition.parent_variant_id,
        expected_revision,
        snapshot
            .grouped
            .as_ref()
            .map(|b| (b.store, b.definition.parent_variant_id, b.revision)),
    )?;
    if snapshot
        .grouped_dependencies
        .iter()
        .any(|item| item.store != store)
    {
        return Err(McpError::InvalidArguments);
    }
    let mut definitions = vec![definition.clone()];
    definitions.extend(
        snapshot
            .grouped_dependencies
            .iter()
            .map(|item| item.definition.clone()),
    );
    PreparedGrouped::new(definitions).map_err(|_| McpError::InvalidArguments)?;
    Ok(CatalogCommand {
        store,
        action: CatalogAction::ReplaceGrouped {
            definition,
            expected_revision,
        },
    })
}

fn prepare_pause_grouped(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let parent_variant_id = parse_positive_i64_arg(args, "parent_variant_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        parent_variant_id,
        Some(expected_revision),
        snapshot
            .grouped
            .as_ref()
            .map(|b| (b.store, b.definition.parent_variant_id, b.revision)),
    )?;
    if snapshot.grouped.as_ref().is_none_or(|b| !b.active) {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::PauseGrouped {
            parent_variant_id,
            expected_revision,
        },
    })
}

fn prepare_upsert_option_group(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let dto: OptionGroupDto =
        serde_json::from_str(args.text("group_json")?).map_err(|_| McpError::InvalidArguments)?;
    let active = args.flag("active")?;
    let group = OptionGroup {
        id: dto.id,
        scope: match dto.scope {
            OptionScopeDto::Category(id) => OptionScope::Category(id),
            OptionScopeDto::Product(id) => OptionScope::Product(id),
        },
        name: dto.name,
        required: dto.required,
        mode: match dto.mode {
            SelectionModeDto::Single => SelectionMode::Single,
            SelectionModeDto::Multiple { min, max } => SelectionMode::Multiple { min, max },
        },
        choices: dto
            .choices
            .into_iter()
            .map(|c| OptionChoice {
                id: c.id,
                label: c.label,
                default_fee_minor: c.default_fee_minor,
                requires_attachment: c.requires_attachment,
                allowed_media_types: c.allowed_media_types,
            })
            .collect(),
    };
    validate_option_group(&group).map_err(|_| McpError::InvalidArguments)?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        group.id,
        expected_revision,
        snapshot
            .option_group
            .as_ref()
            .map(|g| (g.store, g.group.id, g.revision)),
    )?;
    if let Some(prev) = &snapshot.option_group {
        let next_choice_ids: BTreeSet<i64> = group.choices.iter().map(|c| c.id).collect();
        let removed_choice = prev
            .group
            .choices
            .iter()
            .any(|c| !next_choice_ids.contains(&c.id));
        if prev.active != active
            || prev.group.scope != group.scope
            || (prev.group.required && !group.required)
            || removed_choice
        {
            return Err(McpError::InvalidArguments);
        }
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::UpsertOptionGroup {
            group,
            active,
            expected_revision,
        },
    })
}

fn prepare_deactivate_option_group(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let group_id = parse_positive_i64_arg(args, "group_id")?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    check_expected_revision(
        store,
        group_id,
        Some(expected_revision),
        snapshot
            .option_group
            .as_ref()
            .map(|g| (g.store, g.group.id, g.revision)),
    )?;
    if snapshot.option_group.as_ref().is_none_or(|g| !g.active) {
        return Err(McpError::InvalidArguments);
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::DeactivateOptionGroup {
            group_id,
            expected_revision,
        },
    })
}

fn prepare_upsert_fee_override(
    snapshot: &CatalogSnapshot,
    args: &Arguments,
) -> Result<CatalogCommand, McpError> {
    let store = ensure_store(snapshot)?;
    let product_id = parse_positive_i64_arg(args, "product_id")?;
    let group_id = parse_positive_i64_arg(args, "group_id")?;
    let choice_id = parse_positive_i64_arg(args, "choice_id")?;
    let fee_minor = parse_non_negative_i64(args.text("fee_minor")?)?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    match (expected_revision, &snapshot.fee_override) {
        (None, None) => {}
        (Some(expected), Some(prev))
            if prev.store == store
                && prev.override_rule.product_id == product_id
                && prev.override_rule.group_id == group_id
                && prev.override_rule.choice_id == choice_id
                && prev.revision == expected => {}
        _ => return Err(McpError::InvalidArguments),
    }
    Ok(CatalogCommand {
        store,
        action: CatalogAction::UpsertFeeOverride {
            override_rule: ProductFeeOverride {
                product_id,
                group_id,
                choice_id,
                fee_minor,
            },
            expected_revision,
        },
    })
}

/// Build the closed set of catalog MCP tools. For Browse, supply the trusted
/// store and dispatch to [`crate::list_products_page`], [`crate::list_variants_for_product`],
/// [`crate::load_variant`] or [`crate::list_taxonomy_terms`] (only [`crate::CATEGORY_TAXONOMY`]).
/// Dispatch choice reads with [`get_variant_choices`]. Rebuild replacements
/// from current records at review and confirmation. Only send confirmed
/// terms to [`crate::upsert_variant_choices`].
/// Apply host visibility and field restrictions before returning results.
pub fn tools() -> Vec<Tool<CatalogCommand, CatalogSnapshot>> {
    vec![
        Tool {
            name: "catalog.list_products",
            description: "List permitted products by ascending ID with a limit of 1 to 500. Pass empty after_product_id for the first page or the last ID as text.",
            permission: CatalogPermission::Browse,
            inputs: &[
                Input::Text("after_product_id", 20),
                Input::Positive("limit"),
            ],
            prepare: |snapshot, args| {
                let cursor = args.text("after_product_id")?;
                let after_product_id = (!cursor.is_empty())
                    .then(|| parse_non_negative_i64(cursor))
                    .transpose()?;
                let limit = parse_positive_i64_arg(args, "limit")?;
                crate::products::product_cursor(after_product_id, limit)
                    .map_err(|_| McpError::InvalidArguments)?;
                Ok(CatalogCommand {
                    store: ensure_store(snapshot)?,
                    action: CatalogAction::ListProducts {
                        after_product_id,
                        limit,
                    },
                })
            },
        },
        Tool {
            name: "catalog.list_variants",
            description: "List permitted variants of one product with their IDs and SKUs.",
            permission: CatalogPermission::Browse,
            inputs: GET_PRODUCT_INPUTS,
            prepare: |snapshot, args| {
                Ok(CatalogCommand {
                    store: ensure_store(snapshot)?,
                    action: CatalogAction::ListVariants {
                        product_id: parse_positive_i64_arg(args, "product_id")?,
                    },
                })
            },
        },
        Tool {
            name: "catalog.get_variant",
            description: "Read a variant by ID with its current revision and permitted details.",
            permission: CatalogPermission::Browse,
            inputs: &[Input::Positive("variant_id")],
            prepare: |snapshot, args| {
                Ok(CatalogCommand {
                    store: ensure_store(snapshot)?,
                    action: CatalogAction::GetVariant {
                        variant_id: parse_positive_i64_arg(args, "variant_id")?,
                    },
                })
            },
        },
        Tool {
            name: "catalog.list_categories",
            description: "List permitted product categories and their parent IDs in this store.",
            permission: CatalogPermission::Browse,
            inputs: &[],
            prepare: |snapshot, _| {
                Ok(CatalogCommand {
                    store: ensure_store(snapshot)?,
                    action: CatalogAction::ListCategories,
                })
            },
        },
        Tool {
            name: "catalog.get_product",
            description: "Read a catalog product by ID within the authorized store.",
            permission: CatalogPermission::Read,
            inputs: GET_PRODUCT_INPUTS,
            prepare: prepare_get_product,
        },
        Tool {
            name: "catalog.get_variant_choices",
            description: "Read the ordered definition, revision and reachable combinations by variant for one product. Stock requires separate inventory access.",
            permission: CatalogPermission::Read,
            inputs: GET_PRODUCT_INPUTS,
            prepare: prepare_get_variant_choices,
        },
        Tool {
            name: "catalog.get_grouped",
            description: "Read a grouped definition and its revision within the authorized store.",
            permission: CatalogPermission::Read,
            inputs: &[Input::Positive("parent_variant_id")],
            prepare: |snapshot, args| {
                Ok(CatalogCommand {
                    store: ensure_store(snapshot)?,
                    action: CatalogAction::GetGrouped {
                        parent_variant_id: parse_positive_i64_arg(args, "parent_variant_id")?,
                    },
                })
            },
        },
        Tool {
            name: "catalog.replace_grouped",
            description: "Request confirmation to create or replace a grouped definition at its observed revision.",
            permission: CatalogPermission::ReplaceGrouped,
            inputs: &[
                Input::Text("definition_json", 32_768),
                Input::Text("expected_revision", 20),
            ],
            prepare: prepare_replace_grouped,
        },
        Tool {
            name: "catalog.pause_grouped",
            description: "Request confirmation to pause a grouped definition at its observed revision.",
            permission: CatalogPermission::DeactivateBundle,
            inputs: DEACTIVATE_BUNDLE_INPUTS,
            prepare: prepare_pause_grouped,
        },
        Tool {
            name: "catalog.replace_variant_choices",
            description: "Request confirmation to replace all attributes and variant assignments. Supply choices_json with ordered attributes and variants, and the choice revision as text (empty to create).",
            permission: CatalogPermission::ReplaceVariantChoices,
            inputs: &[
                Input::Positive("product_id"),
                Input::Text("choices_json", CHOICE_JSON_LIMIT),
                Input::Text("expected_revision", 20),
            ],
            prepare: prepare_replace_variant_choices,
        },
        Tool {
            name: "catalog.upsert_product",
            description: "Save a non-archived product at the expected revision. Supply both descriptions and the purchase note. Empty text clears a field.",
            permission: CatalogPermission::UpsertProduct,
            inputs: UPSERT_PRODUCT_INPUTS,
            prepare: prepare_upsert_product,
        },
        Tool {
            name: "catalog.archive_product",
            description: "Request confirmation to archive a catalog product at its expected revision.",
            permission: CatalogPermission::ArchiveProduct,
            inputs: ARCHIVE_PRODUCT_INPUTS,
            prepare: prepare_archive_product,
        },
        Tool {
            name: "catalog.upsert_variant",
            description: "Save a non-archived variant at the expected revision. Include description in variant_json. Empty text clears it.",
            permission: CatalogPermission::UpsertVariant,
            inputs: UPSERT_VARIANT_INPUTS,
            prepare: prepare_upsert_variant,
        },
        Tool {
            name: "catalog.archive_variant",
            description: "Request confirmation to archive a catalog variant at its expected revision.",
            permission: CatalogPermission::ArchiveVariant,
            inputs: ARCHIVE_VARIANT_INPUTS,
            prepare: prepare_archive_variant,
        },
        Tool {
            name: "catalog.edit_gallery",
            description: "Apply an ordered gallery edit at the expected revision; allowed photos are resolved server-side by the host adapter.",
            permission: CatalogPermission::EditGallery,
            inputs: EDIT_GALLERY_INPUTS,
            prepare: prepare_edit_gallery,
        },
        Tool {
            name: "catalog.upsert_bundle",
            description: "Insert or update an active Pick-N bundle with optimistic revision checking.",
            permission: CatalogPermission::UpsertBundle,
            inputs: UPSERT_BUNDLE_INPUTS,
            prepare: prepare_upsert_bundle,
        },
        Tool {
            name: "catalog.deactivate_bundle",
            description: "Request confirmation to deactivate a Pick-N bundle at its expected revision.",
            permission: CatalogPermission::DeactivateBundle,
            inputs: DEACTIVATE_BUNDLE_INPUTS,
            prepare: prepare_deactivate_bundle,
        },
        Tool {
            name: "catalog.upsert_option_group",
            description: "Insert or update an option group with optimistic revision checking.",
            permission: CatalogPermission::UpsertOptionGroup,
            inputs: UPSERT_OPTION_GROUP_INPUTS,
            prepare: prepare_upsert_option_group,
        },
        Tool {
            name: "catalog.deactivate_option_group",
            description: "Request confirmation to deactivate an option group at its expected revision.",
            permission: CatalogPermission::DeactivateOptionGroup,
            inputs: DEACTIVATE_OPTION_GROUP_INPUTS,
            prepare: prepare_deactivate_option_group,
        },
        Tool {
            name: "catalog.upsert_fee_override",
            description: "Insert or update a product-specific option fee override (including zero).",
            permission: CatalogPermission::UpsertFeeOverride,
            inputs: UPSERT_FEE_OVERRIDE_INPUTS,
            prepare: prepare_upsert_fee_override,
        },
    ]
}
