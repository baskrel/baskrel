//! Category/product option groups, fee overrides, and conditional attachments.
use crate::{CatalogError, is_clean_label};
use baskrel_values::Money;
use std::collections::{BTreeMap, BTreeSet};

/// Whether an option group applies to a category or directly to one product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionScope {
    Category(i64),
    Product(i64),
}

/// Allowed number of choices within one option group selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMode {
    Single,
    Multiple { min: u32, max: u32 },
}

/// One selectable choice inside an [`OptionGroup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionChoice {
    pub id: i64,
    pub label: String,
    pub default_fee_minor: i64,
    pub requires_attachment: bool,
    pub allowed_media_types: Vec<String>,
}

/// A configurable option group scoped to a category or product.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionGroup {
    pub id: i64,
    pub scope: OptionScope,
    pub name: String,
    pub required: bool,
    pub mode: SelectionMode,
    pub choices: Vec<OptionChoice>,
}

/// Product-specific fee override for a single `(group_id, choice_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProductFeeOverride {
    pub product_id: i64,
    pub group_id: i64,
    pub choice_id: i64,
    pub fee_minor: i64,
}

/// Content-addressed attachment bound to a choice requiring an upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentBinding {
    pub digest: [u8; 32],
    pub media_type: String,
}

/// Shopper selection for one option group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionSelection {
    pub group_id: i64,
    pub choice_ids: Vec<i64>,
    pub attachment: Option<AttachmentBinding>,
}

/// Positive fee add-on ready to emit as `baskrel-cart::Kind::Fee`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFeeAddon<C> {
    pub group_id: i64,
    pub choice_id: i64,
    pub label: String,
    pub fee: Money<C>,
}

/// Validated fee add-ons and attachment bindings sorted by `(group_id, choice_id)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedOptions<C> {
    pub product_id: i64,
    /// Only choices whose effective fee is strictly positive (`fee_minor > 0`).
    pub fee_addons: Vec<ResolvedFeeAddon<C>>,
    /// Validated attachment bindings as `(group_id, choice_id, binding)`.
    pub attachments: Vec<(i64, i64, AttachmentBinding)>,
}

fn is_clean_media_type(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(';')
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

type GroupIndex<'a> = BTreeMap<i64, (&'a OptionGroup, BTreeMap<i64, &'a OptionChoice>)>;

fn validate_groups(
    groups: &[OptionGroup],
    product_id: i64,
) -> Result<GroupIndex<'_>, CatalogError> {
    if product_id <= 0 {
        return Err(CatalogError::InvalidOptionGroup);
    }
    let mut validated = BTreeMap::new();
    for group in groups {
        let valid_scope = match group.scope {
            OptionScope::Category(id) => id > 0,
            OptionScope::Product(id) => id > 0 && id == product_id,
        };
        if group.id <= 0 || !valid_scope || !is_clean_label(&group.name) || group.choices.is_empty()
        {
            return Err(CatalogError::InvalidOptionGroup);
        }
        if let SelectionMode::Multiple { min, max } = group.mode
            && (max == 0
                || min > max
                || (min as usize) > group.choices.len()
                || (group.required && min == 0))
        {
            return Err(CatalogError::InvalidOptionGroup);
        }
        let mut choices = BTreeMap::new();
        for choice in &group.choices {
            if choice.id <= 0 || !is_clean_label(&choice.label) {
                return Err(CatalogError::InvalidOptionGroup);
            }
            if choice.default_fee_minor < 0 {
                return Err(CatalogError::InvalidPrice);
            }
            if choice.requires_attachment
                && (choice.allowed_media_types.is_empty()
                    || choice
                        .allowed_media_types
                        .iter()
                        .any(|m| !is_clean_media_type(m)))
            {
                return Err(CatalogError::InvalidOptionGroup);
            }
            if choices.insert(choice.id, choice).is_some() {
                return Err(CatalogError::InvalidOptionGroup);
            }
        }
        if validated.insert(group.id, (group, choices)).is_some() {
            return Err(CatalogError::InvalidOptionGroup);
        }
    }
    Ok(validated)
}

fn collect_overrides(
    overrides: &[ProductFeeOverride],
    product_id: i64,
    groups: &GroupIndex<'_>,
) -> Result<BTreeMap<(i64, i64), i64>, CatalogError> {
    let mut seen = BTreeSet::new();
    let mut applicable = BTreeMap::new();
    for ov in overrides {
        if ov.product_id <= 0 || ov.group_id <= 0 || ov.choice_id <= 0 {
            return Err(CatalogError::InvalidOptionGroup);
        }
        if ov.fee_minor < 0 {
            return Err(CatalogError::InvalidPrice);
        }
        if !seen.insert((ov.product_id, ov.group_id, ov.choice_id)) {
            return Err(CatalogError::InvalidOptionGroup);
        }
        if ov.product_id != product_id {
            continue;
        }
        let Some((_, choices)) = groups.get(&ov.group_id) else {
            return Err(CatalogError::InvalidOptionGroup);
        };
        if !choices.contains_key(&ov.choice_id) {
            return Err(CatalogError::InvalidOptionGroup);
        }
        applicable.insert((ov.group_id, ov.choice_id), ov.fee_minor);
    }
    Ok(applicable)
}

fn collect_selections<'a>(
    selections: &'a [OptionSelection],
    groups: &GroupIndex<'_>,
) -> Result<BTreeMap<i64, &'a OptionSelection>, CatalogError> {
    let mut by_group = BTreeMap::new();
    for selection in selections {
        if !groups.contains_key(&selection.group_id) {
            return Err(CatalogError::InvalidOptionSelection);
        }
        if by_group.insert(selection.group_id, selection).is_some() {
            return Err(CatalogError::InvalidOptionSelection);
        }
    }
    Ok(by_group)
}

fn validate_cardinality(mode: SelectionMode, count: usize) -> Result<(), CatalogError> {
    let valid = match mode {
        SelectionMode::Single => count == 1,
        SelectionMode::Multiple { min, max } => count >= min as usize && count <= max as usize,
    };
    if !valid {
        return Err(CatalogError::InvalidOptionSelection);
    }
    Ok(())
}

fn validate_attachment(
    requiring: &[&OptionChoice],
    attachment: Option<&AttachmentBinding>,
) -> Result<Option<(i64, AttachmentBinding)>, CatalogError> {
    match requiring {
        [] => {
            if attachment.is_some() {
                return Err(CatalogError::UnexpectedAttachment);
            }
            Ok(None)
        }
        [choice] => {
            let binding = attachment.ok_or(CatalogError::MissingAttachment)?;
            if binding.digest == [0u8; 32] {
                return Err(CatalogError::MissingAttachment);
            }
            let allowed = is_clean_media_type(&binding.media_type)
                && choice
                    .allowed_media_types
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&binding.media_type));
            if !allowed {
                return Err(CatalogError::DisallowedMediaType);
            }
            Ok(Some((choice.id, binding.clone())))
        }
        _ => Err(CatalogError::InvalidOptionSelection),
    }
}

/// Resolve option groups, per-product fee overrides, selections, and
/// conditional attachment bindings. Only choices with effective `fee_minor > 0`
/// are emitted in `fee_addons`.
pub fn resolve_options<C: Copy + Eq>(
    groups: &[OptionGroup],
    overrides: &[ProductFeeOverride],
    product_id: i64,
    currency: C,
    selections: &[OptionSelection],
) -> Result<ResolvedOptions<C>, CatalogError> {
    let group_map = validate_groups(groups, product_id)?;
    let override_map = collect_overrides(overrides, product_id, &group_map)?;
    let selection_map = collect_selections(selections, &group_map)?;

    let mut fee_addons = Vec::new();
    let mut attachments = Vec::new();

    for (&group_id, &(group, ref choice_map)) in &group_map {
        let selection = selection_map.get(&group_id).copied();
        let Some(selection) = selection.filter(|s| !s.choice_ids.is_empty()) else {
            if group.required {
                return Err(CatalogError::MissingRequiredOption);
            }
            if selection.is_some_and(|s| s.attachment.is_some()) {
                return Err(CatalogError::UnexpectedAttachment);
            }
            continue;
        };

        validate_cardinality(group.mode, selection.choice_ids.len())?;

        let mut picked = BTreeMap::new();
        for &choice_id in &selection.choice_ids {
            let choice = choice_map
                .get(&choice_id)
                .copied()
                .ok_or(CatalogError::InvalidOptionSelection)?;
            if picked.insert(choice_id, choice).is_some() {
                return Err(CatalogError::InvalidOptionSelection);
            }
        }

        let requiring: Vec<&OptionChoice> = picked
            .values()
            .copied()
            .filter(|choice| choice.requires_attachment)
            .collect();
        if let Some((choice_id, binding)) =
            validate_attachment(&requiring, selection.attachment.as_ref())?
        {
            attachments.push((group_id, choice_id, binding));
        }

        for (choice_id, choice) in picked {
            let fee_minor = override_map
                .get(&(group_id, choice_id))
                .copied()
                .unwrap_or(choice.default_fee_minor);
            if fee_minor > 0 {
                fee_addons.push(ResolvedFeeAddon {
                    group_id,
                    choice_id,
                    label: choice.label.clone(),
                    fee: Money::from_minor(fee_minor, currency),
                });
            }
        }
    }

    Ok(ResolvedOptions {
        product_id,
        fee_addons,
        attachments,
    })
}
