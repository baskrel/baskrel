use crate::{
    CATEGORY_TAXONOMY, Error, Tx, digest_from_bytes, is_foreign_key_violation, is_unique_violation,
    next_revision_i64, require_positive_i64, require_read_committed, to_positive_i64,
    to_positive_u64, validate_media_type, validate_text,
};
use baskrel_catalog::CatalogError;
use baskrel_catalog::options::{
    AttachmentBinding, OptionChoice, OptionGroup, OptionScope, OptionSelection, ProductFeeOverride,
    ResolvedOptions, SelectionMode, resolve_options,
};
use baskrel_media_store::MediaDigest;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredOptionGroup {
    pub store: u64,
    pub group: OptionGroup,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredFeeOverride {
    pub store: u64,
    pub override_rule: ProductFeeOverride,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentRecord {
    pub digest: MediaDigest,
    pub media_type: String,
    pub byte_len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundOptionSelection {
    pub group_id: i64,
    pub choice_ids: Vec<i64>,
    pub attachment: Option<AttachmentRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredAttachment {
    pub store: u64,
    pub order_id: i64,
    pub line_id: u64,
    pub group_id: i64,
    pub choice_id: i64,
    pub digest: MediaDigest,
    pub media_type: String,
    pub byte_len: u64,
    pub bound_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct OptionGroupRow {
    store: i64,
    group_id: i64,
    scope_kind: String,
    scope_id: i64,
    name: String,
    required: bool,
    selection_mode: String,
    min_choices: Option<i32>,
    max_choices: Option<i32>,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct OptionGroupWithChoicesRow {
    store: i64,
    group_id: i64,
    scope_kind: String,
    scope_id: i64,
    name: String,
    required: bool,
    selection_mode: String,
    min_choices: Option<i32>,
    max_choices: Option<i32>,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
    choices_json: String,
}

impl OptionGroupWithChoicesRow {
    fn into_parts(self) -> (OptionGroupRow, String) {
        (
            OptionGroupRow {
                store: self.store,
                group_id: self.group_id,
                scope_kind: self.scope_kind,
                scope_id: self.scope_id,
                name: self.name,
                required: self.required,
                selection_mode: self.selection_mode,
                min_choices: self.min_choices,
                max_choices: self.max_choices,
                active: self.active,
                revision: self.revision,
                updated_by: self.updated_by,
                updated_at_ms: self.updated_at_ms,
            },
            self.choices_json,
        )
    }
}

#[derive(serde::Deserialize)]
struct OptionChoiceJson {
    choice_id: i64,
    label: String,
    default_fee_minor: i64,
    requires_attachment: bool,
    allowed_media_types: Vec<String>,
}

#[derive(serde::Deserialize)]
struct OptionGroupWithChoicesJson {
    store: i64,
    group_id: i64,
    scope_kind: String,
    scope_id: i64,
    name: String,
    required: bool,
    selection_mode: String,
    min_choices: Option<i32>,
    max_choices: Option<i32>,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
    choices: Vec<OptionChoiceJson>,
}

#[derive(serde::Deserialize)]
struct FeeOverrideJson {
    product_id: i64,
    group_id: i64,
    choice_id: i64,
    fee_minor: i64,
}

#[derive(sqlx::FromRow)]
struct FeeOverrideRow {
    store: i64,
    product_id: i64,
    group_id: i64,
    choice_id: i64,
    fee_minor: i64,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct AttachmentRow {
    store: i64,
    order_id: i64,
    line_id_text: String,
    group_id: i64,
    choice_id: i64,
    digest: Vec<u8>,
    media_type: String,
    byte_len: i64,
    bound_at_ms: i64,
}

impl AttachmentRow {
    fn into_stored(self) -> Result<StoredAttachment, Error> {
        let line_id = self
            .line_id_text
            .parse::<u64>()
            .map_err(|_| Error::Invalid)?;
        Ok(StoredAttachment {
            store: to_positive_u64(self.store)?,
            order_id: require_positive_i64(self.order_id)?,
            line_id,
            group_id: require_positive_i64(self.group_id)?,
            choice_id: require_positive_i64(self.choice_id)?,
            digest: digest_from_bytes(&self.digest)?,
            media_type: validate_media_type(&self.media_type)?,
            byte_len: to_positive_u64(self.byte_len)?,
            bound_at_ms: self.bound_at_ms,
        })
    }
}

pub(crate) fn validate_option_group(group: &OptionGroup) -> Result<(), Error> {
    let scope_id = match group.scope {
        OptionScope::Category(id) | OptionScope::Product(id) => id,
    };
    if group.id <= 0 || scope_id <= 0 || group.choices.is_empty() {
        return Err(CatalogError::InvalidOptionGroup.into());
    }
    validate_text(&group.name, 256)?;
    if let SelectionMode::Multiple { min, max } = group.mode {
        if max == 0
            || min > max
            || (min as usize) > group.choices.len()
            || (group.required && min == 0)
        {
            return Err(CatalogError::InvalidOptionGroup.into());
        }
        i32::try_from(min).map_err(|_| Error::Invalid)?;
        i32::try_from(max).map_err(|_| Error::Invalid)?;
    }
    let mut seen_choices = BTreeSet::new();
    for choice in &group.choices {
        if choice.id <= 0 {
            return Err(CatalogError::InvalidOptionGroup.into());
        }
        validate_text(&choice.label, 256)?;
        if choice.default_fee_minor < 0 {
            return Err(CatalogError::InvalidPrice.into());
        }
        if choice.requires_attachment && choice.allowed_media_types.is_empty() {
            return Err(CatalogError::InvalidOptionGroup.into());
        }
        for mt in &choice.allowed_media_types {
            validate_media_type(mt)?;
        }
        if !seen_choices.insert(choice.id) {
            return Err(CatalogError::InvalidOptionGroup.into());
        }
    }
    Ok(())
}

fn scope_parts(scope: OptionScope) -> (&'static str, i64) {
    match scope {
        OptionScope::Category(id) => (CATEGORY_TAXONOMY, id),
        OptionScope::Product(id) => ("product", id),
    }
}

fn mode_parts(mode: SelectionMode) -> Result<(&'static str, Option<i32>, Option<i32>), Error> {
    match mode {
        SelectionMode::Single => Ok(("single", None, None)),
        SelectionMode::Multiple { min, max } => Ok((
            "multiple",
            Some(i32::try_from(min).map_err(|_| Error::Invalid)?),
            Some(i32::try_from(max).map_err(|_| Error::Invalid)?),
        )),
    }
}

fn decode_group_row(
    row: OptionGroupRow,
    choices: Vec<OptionChoice>,
) -> Result<StoredOptionGroup, Error> {
    let scope = match row.scope_kind.as_str() {
        CATEGORY_TAXONOMY => OptionScope::Category(row.scope_id),
        "product" => OptionScope::Product(row.scope_id),
        _ => return Err(Error::Invalid),
    };
    let mode = match (
        row.selection_mode.as_str(),
        row.min_choices,
        row.max_choices,
    ) {
        ("single", None, None) => SelectionMode::Single,
        ("multiple", Some(min), Some(max)) => SelectionMode::Multiple {
            min: u32::try_from(min).map_err(|_| Error::Invalid)?,
            max: u32::try_from(max).map_err(|_| Error::Invalid)?,
        },
        _ => return Err(Error::Invalid),
    };
    let group = OptionGroup {
        id: require_positive_i64(row.group_id)?,
        scope,
        name: row.name,
        required: row.required,
        mode,
        choices,
    };
    validate_option_group(&group)?;
    Ok(StoredOptionGroup {
        store: to_positive_u64(row.store)?,
        group,
        active: row.active,
        revision: to_positive_u64(row.revision)?,
        updated_by: to_positive_u64(row.updated_by)?,
        updated_at_ms: row.updated_at_ms,
    })
}

fn map_opt_err(err: sqlx::Error) -> Error {
    if is_unique_violation(&err) {
        Error::Conflict
    } else if is_foreign_key_violation(&err) {
        Error::Missing
    } else {
        Error::Storage(err)
    }
}

async fn sync_choices(
    tx: &mut Tx<'_>,
    store_i64: i64,
    group_id: i64,
    choices: &[OptionChoice],
) -> Result<(), Error> {
    let next_ids: BTreeSet<i64> = choices.iter().map(|c| c.id).collect();
    let existing: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT choice_id, position
         FROM baskrel_catalog.option_choices
         WHERE store = $1 AND group_id = $2",
    )
    .bind(store_i64)
    .bind(group_id)
    .fetch_all(&mut **tx)
    .await?;

    let max_existing = existing.iter().map(|&(_, pos)| pos).max().unwrap_or(0);
    let removed_ids: Vec<i64> = existing
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| !next_ids.contains(id))
        .collect();
    if !removed_ids.is_empty() {
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM baskrel_catalog.product_option_fee_overrides
                 WHERE store = $1 AND group_id = $2 AND choice_id = ANY($3)
             ) OR EXISTS(
                 SELECT 1 FROM baskrel_catalog.order_line_attachments
                 WHERE store = $1 AND group_id = $2 AND choice_id = ANY($3)
             )",
        )
        .bind(store_i64)
        .bind(group_id)
        .bind(&removed_ids)
        .fetch_one(&mut **tx)
        .await?;
        if referenced {
            return Err(Error::Conflict);
        }
        sqlx::query(
            "DELETE FROM baskrel_catalog.option_choices
             WHERE store = $1 AND group_id = $2 AND choice_id = ANY($3)",
        )
        .bind(store_i64)
        .bind(group_id)
        .bind(&removed_ids)
        .execute(&mut **tx)
        .await?;
    }

    // Shift existing positions upward while staying >= 1 so reordering never collides on UNIQUE (store, group_id, position).
    if max_existing > 0 {
        let next_len = i32::try_from(choices.len()).map_err(|_| Error::Invalid)?;
        let offset = max_existing.max(next_len);
        max_existing.checked_add(offset).ok_or(Error::Invalid)?;
        sqlx::query(
            "UPDATE baskrel_catalog.option_choices
             SET position = position + $3
             WHERE store = $1 AND group_id = $2",
        )
        .bind(store_i64)
        .bind(group_id)
        .bind(offset)
        .execute(&mut **tx)
        .await?;
    }

    for (idx, choice) in choices.iter().enumerate() {
        let position = i32::try_from(idx + 1).map_err(|_| Error::Invalid)?;
        let normalized_media: Vec<String> = choice
            .allowed_media_types
            .iter()
            .map(|m| validate_media_type(m))
            .collect::<Result<_, _>>()?;
        let media_json = serde_json::to_string(&normalized_media).map_err(|_| Error::Invalid)?;
        sqlx::query(
            "INSERT INTO baskrel_catalog.option_choices
             (store, group_id, choice_id, position, label, default_fee_minor,
              requires_attachment, allowed_media_types)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::jsonb)
             ON CONFLICT (store, group_id, choice_id) DO UPDATE
             SET position = EXCLUDED.position,
                 label = EXCLUDED.label,
                 default_fee_minor = EXCLUDED.default_fee_minor,
                 requires_attachment = EXCLUDED.requires_attachment,
                 allowed_media_types = EXCLUDED.allowed_media_types",
        )
        .bind(store_i64)
        .bind(group_id)
        .bind(choice.id)
        .bind(position)
        .bind(&choice.label)
        .bind(choice.default_fee_minor)
        .bind(choice.requires_attachment)
        .bind(&media_json)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_option_group(
    tx: &mut Tx<'_>,
    store: u64,
    group: &OptionGroup,
    active: bool,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredOptionGroup, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    require_positive_i64(now_ms)?;
    validate_option_group(group)?;
    let (scope_kind, scope_id) = scope_parts(group.scope);
    let (selection_mode, min_choices, max_choices) = mode_parts(group.mode)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    let row = match expected_i64 {
        None => sqlx::query_as::<_, OptionGroupRow>(
            "INSERT INTO baskrel_catalog.option_groups
             (store, group_id, scope_kind, scope_id, name, required, selection_mode,
              min_choices, max_choices, active, revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             RETURNING store, group_id, scope_kind, scope_id, name, required, selection_mode,
                       min_choices, max_choices, active, revision, updated_by, updated_at_ms",
        )
        .bind(store_i64)
        .bind(group.id)
        .bind(scope_kind)
        .bind(scope_id)
        .bind(&group.name)
        .bind(group.required)
        .bind(selection_mode)
        .bind(min_choices)
        .bind(max_choices)
        .bind(active)
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_opt_err)?,
        Some(expected) => {
            let locked: Option<(String, i64, i64)> = sqlx::query_as(
                "SELECT scope_kind, scope_id, revision
                 FROM baskrel_catalog.option_groups
                 WHERE store = $1 AND group_id = $2
                 FOR UPDATE",
            )
            .bind(store_i64)
            .bind(group.id)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((old_scope_kind, old_scope_id, current_rev)) = locked else {
                return Err(Error::Missing);
            };
            if current_rev != expected {
                return Err(Error::Conflict);
            }
            if old_scope_kind != scope_kind || old_scope_id != scope_id {
                let incompatible: bool = match group.scope {
                    OptionScope::Product(pid) => {
                        sqlx::query_scalar(
                            "SELECT EXISTS(
                                 SELECT 1
                                 FROM baskrel_catalog.product_option_fee_overrides
                                 WHERE store = $1 AND group_id = $2 AND product_id <> $3
                             )",
                        )
                        .bind(store_i64)
                        .bind(group.id)
                        .bind(pid)
                        .fetch_one(&mut **tx)
                        .await?
                    }
                    OptionScope::Category(cat_id) => {
                        sqlx::query_scalar(
                            "SELECT EXISTS(
                                 SELECT 1
                                 FROM baskrel_catalog.product_option_fee_overrides o
                                 WHERE o.store = $1
                                   AND o.group_id = $2
                                   AND NOT EXISTS (
                                       SELECT 1
                                       FROM baskrel_catalog.product_terms pt
                                       JOIN baskrel_catalog.taxonomy_terms tt
                                         ON tt.store = pt.store AND tt.term_id = pt.term_id
                                       WHERE pt.store = o.store
                                         AND pt.product_id = o.product_id
                                         AND tt.taxonomy = $4
                                         AND tt.term_id = $3
                                   )
                             )",
                        )
                        .bind(store_i64)
                        .bind(group.id)
                        .bind(cat_id)
                        .bind(CATEGORY_TAXONOMY)
                        .fetch_one(&mut **tx)
                        .await?
                    }
                };
                if incompatible {
                    return Err(Error::Conflict);
                }
            }
            sqlx::query_as::<_, OptionGroupRow>(
                "UPDATE baskrel_catalog.option_groups
                 SET scope_kind = $4,
                     scope_id = $5,
                     name = $6,
                     required = $7,
                     selection_mode = $8,
                     min_choices = $9,
                     max_choices = $10,
                     active = $11,
                     revision = $12,
                     updated_by = $13,
                     updated_at_ms = $14
                 WHERE store = $1 AND group_id = $2 AND revision = $3
                 RETURNING store, group_id, scope_kind, scope_id, name, required, selection_mode,
                           min_choices, max_choices, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i64)
            .bind(group.id)
            .bind(expected)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(&group.name)
            .bind(group.required)
            .bind(selection_mode)
            .bind(min_choices)
            .bind(max_choices)
            .bind(active)
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_opt_err)?
            .ok_or(Error::Conflict)?
        }
    };

    sync_choices(tx, store_i64, group.id, &group.choices).await?;
    decode_group_row(row, group.choices.clone())
}

pub async fn load_option_group(
    tx: &mut Tx<'_>,
    store: u64,
    group_id: i64,
) -> Result<Option<StoredOptionGroup>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(group_id)?;
    let row = sqlx::query_as::<_, OptionGroupWithChoicesRow>(
        "SELECT g.store, g.group_id, g.scope_kind, g.scope_id, g.name, g.required,
                g.selection_mode, g.min_choices, g.max_choices, g.active, g.revision,
                g.updated_by, g.updated_at_ms,
                COALESCE((
                    SELECT jsonb_agg(
                        jsonb_build_object(
                            'choice_id', c.choice_id,
                            'label', c.label,
                            'default_fee_minor', c.default_fee_minor,
                            'requires_attachment', c.requires_attachment,
                            'allowed_media_types', c.allowed_media_types
                        )
                        ORDER BY c.position ASC
                    )
                    FROM baskrel_catalog.option_choices c
                    WHERE c.store = g.store AND c.group_id = g.group_id
                ), '[]'::jsonb)::text AS choices_json
         FROM baskrel_catalog.option_groups g
         WHERE g.store = $1 AND g.group_id = $2",
    )
    .bind(store_i64)
    .bind(group_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let (group_row, choices_json) = row.into_parts();
    let choice_rows: Vec<OptionChoiceJson> =
        serde_json::from_str(&choices_json).map_err(|_| Error::Invalid)?;
    let choices = choice_rows
        .into_iter()
        .map(|c| {
            Ok(OptionChoice {
                id: require_positive_i64(c.choice_id)?,
                label: c.label,
                default_fee_minor: c.default_fee_minor,
                requires_attachment: c.requires_attachment,
                allowed_media_types: c.allowed_media_types,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    decode_group_row(group_row, choices).map(Some)
}

pub async fn upsert_product_fee_override(
    tx: &mut Tx<'_>,
    store: u64,
    fee_override: ProductFeeOverride,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredFeeOverride, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    require_positive_i64(now_ms)?;
    require_positive_i64(fee_override.product_id)?;
    require_positive_i64(fee_override.group_id)?;
    require_positive_i64(fee_override.choice_id)?;
    if fee_override.fee_minor < 0 {
        return Err(CatalogError::InvalidPrice.into());
    }

    let scope: Option<(String, i64)> = sqlx::query_as(
        "SELECT scope_kind, scope_id
         FROM baskrel_catalog.option_groups
         WHERE store = $1 AND group_id = $2
         FOR SHARE",
    )
    .bind(store_i64)
    .bind(fee_override.group_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((scope_kind, scope_id)) = scope else {
        return Err(Error::Missing);
    };
    if scope_kind == "product" && scope_id != fee_override.product_id {
        return Err(CatalogError::InvalidOptionGroup.into());
    }

    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;
    let row = match expected_i64 {
        None => sqlx::query_as::<_, FeeOverrideRow>(
            "INSERT INTO baskrel_catalog.product_option_fee_overrides
             (store, product_id, group_id, choice_id, fee_minor, revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING store, product_id, group_id, choice_id, fee_minor,
                       revision, updated_by, updated_at_ms",
        )
        .bind(store_i64)
        .bind(fee_override.product_id)
        .bind(fee_override.group_id)
        .bind(fee_override.choice_id)
        .bind(fee_override.fee_minor)
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_opt_err)?,
        Some(expected) => {
            let updated = sqlx::query_as::<_, FeeOverrideRow>(
                "UPDATE baskrel_catalog.product_option_fee_overrides
                 SET fee_minor = $6,
                     revision = $7,
                     updated_by = $8,
                     updated_at_ms = $9
                 WHERE store = $1 AND product_id = $2 AND group_id = $3
                   AND choice_id = $4 AND revision = $5
                 RETURNING store, product_id, group_id, choice_id, fee_minor,
                           revision, updated_by, updated_at_ms",
            )
            .bind(store_i64)
            .bind(fee_override.product_id)
            .bind(fee_override.group_id)
            .bind(fee_override.choice_id)
            .bind(expected)
            .bind(fee_override.fee_minor)
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_opt_err)?;
            match updated {
                Some(row) => row,
                None => {
                    let exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS(
                             SELECT 1 FROM baskrel_catalog.product_option_fee_overrides
                             WHERE store = $1 AND product_id = $2 AND group_id = $3 AND choice_id = $4
                         )",
                    )
                    .bind(store_i64)
                    .bind(fee_override.product_id)
                    .bind(fee_override.group_id)
                    .bind(fee_override.choice_id)
                    .fetch_one(&mut **tx)
                    .await?;
                    return Err(if exists {
                        Error::Conflict
                    } else {
                        Error::Missing
                    });
                }
            }
        }
    };

    Ok(StoredFeeOverride {
        store: to_positive_u64(row.store)?,
        override_rule: ProductFeeOverride {
            product_id: row.product_id,
            group_id: row.group_id,
            choice_id: row.choice_id,
            fee_minor: row.fee_minor,
        },
        revision: to_positive_u64(row.revision)?,
        updated_by: to_positive_u64(row.updated_by)?,
        updated_at_ms: row.updated_at_ms,
    })
}

pub async fn load_product_fee_override(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    group_id: i64,
    choice_id: i64,
) -> Result<Option<StoredFeeOverride>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    require_positive_i64(group_id)?;
    require_positive_i64(choice_id)?;
    let row = sqlx::query_as::<_, FeeOverrideRow>(
        "SELECT store, product_id, group_id, choice_id, fee_minor,
                revision, updated_by, updated_at_ms
         FROM baskrel_catalog.product_option_fee_overrides
         WHERE store = $1 AND product_id = $2 AND group_id = $3 AND choice_id = $4",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(group_id)
    .bind(choice_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|r| {
        Ok(StoredFeeOverride {
            store: to_positive_u64(r.store)?,
            override_rule: ProductFeeOverride {
                product_id: r.product_id,
                group_id: r.group_id,
                choice_id: r.choice_id,
                fee_minor: r.fee_minor,
            },
            revision: to_positive_u64(r.revision)?,
            updated_by: to_positive_u64(r.updated_by)?,
            updated_at_ms: r.updated_at_ms,
        })
    })
    .transpose()
}

async fn load_applicable_groups_and_overrides(
    tx: &mut Tx<'_>,
    store_i64: i64,
    product_id: i64,
) -> Result<(Vec<OptionGroup>, Vec<ProductFeeOverride>), Error> {
    // Load applicable active groups, their choices, and matching product fee overrides
    // in ONE single SQL statement so READ COMMITTED sees a single consistent MVCC snapshot
    // without FOR SHARE lock skew against concurrent group+override mutations.
    let (groups_json, overrides_json): (String, String) = sqlx::query_as(
        "WITH applicable_groups AS (
             SELECT g.store, g.group_id, g.scope_kind, g.scope_id, g.name, g.required,
                    g.selection_mode, g.min_choices, g.max_choices, g.active, g.revision,
                    g.updated_by, g.updated_at_ms
               FROM baskrel_catalog.option_groups g
              WHERE g.store = $1
                AND g.active
                AND (
                    (g.scope_kind = 'product' AND g.scope_id = $2)
                    OR (g.scope_kind = $3 AND g.scope_id IN (
                        SELECT tt.term_id
                          FROM baskrel_catalog.product_terms pt
                          JOIN baskrel_catalog.taxonomy_terms tt
                            ON tt.store = pt.store AND tt.term_id = pt.term_id
                         WHERE pt.store = $1 AND pt.product_id = $2 AND tt.taxonomy = $3
                    ))
                )
              ORDER BY g.group_id ASC
         )
         SELECT
             COALESCE((
                 SELECT jsonb_agg(
                     jsonb_build_object(
                         'store', g.store,
                         'group_id', g.group_id,
                         'scope_kind', g.scope_kind,
                         'scope_id', g.scope_id,
                         'name', g.name,
                         'required', g.required,
                         'selection_mode', g.selection_mode,
                         'min_choices', g.min_choices,
                         'max_choices', g.max_choices,
                         'active', g.active,
                         'revision', g.revision,
                         'updated_by', g.updated_by,
                         'updated_at_ms', g.updated_at_ms,
                         'choices', COALESCE((
                             SELECT jsonb_agg(
                                 jsonb_build_object(
                                     'choice_id', c.choice_id,
                                     'label', c.label,
                                     'default_fee_minor', c.default_fee_minor,
                                     'requires_attachment', c.requires_attachment,
                                     'allowed_media_types', c.allowed_media_types
                                 )
                                 ORDER BY c.position ASC
                             )
                             FROM baskrel_catalog.option_choices c
                             WHERE c.store = g.store AND c.group_id = g.group_id
                         ), '[]'::jsonb)
                     )
                     ORDER BY g.group_id ASC
                 )
                 FROM applicable_groups g
             ), '[]'::jsonb)::text AS groups_json,
             COALESCE((
                 SELECT jsonb_agg(
                     jsonb_build_object(
                         'product_id', o.product_id,
                         'group_id', o.group_id,
                         'choice_id', o.choice_id,
                         'fee_minor', o.fee_minor
                     )
                     ORDER BY o.group_id ASC, o.choice_id ASC
                 )
                 FROM baskrel_catalog.product_option_fee_overrides o
                 WHERE o.store = $1
                   AND o.product_id = $2
                   AND o.group_id IN (SELECT g.group_id FROM applicable_groups g)
             ), '[]'::jsonb)::text AS overrides_json",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(CATEGORY_TAXONOMY)
    .fetch_one(&mut **tx)
    .await?;

    let group_items: Vec<OptionGroupWithChoicesJson> =
        serde_json::from_str(&groups_json).map_err(|_| Error::Invalid)?;
    let groups = group_items
        .into_iter()
        .map(|g| {
            let choices = g
                .choices
                .into_iter()
                .map(|c| {
                    Ok(OptionChoice {
                        id: require_positive_i64(c.choice_id)?,
                        label: c.label,
                        default_fee_minor: c.default_fee_minor,
                        requires_attachment: c.requires_attachment,
                        allowed_media_types: c.allowed_media_types,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?;
            let group_row = OptionGroupRow {
                store: g.store,
                group_id: g.group_id,
                scope_kind: g.scope_kind,
                scope_id: g.scope_id,
                name: g.name,
                required: g.required,
                selection_mode: g.selection_mode,
                min_choices: g.min_choices,
                max_choices: g.max_choices,
                active: g.active,
                revision: g.revision,
                updated_by: g.updated_by,
                updated_at_ms: g.updated_at_ms,
            };
            Ok(decode_group_row(group_row, choices)?.group)
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let override_items: Vec<FeeOverrideJson> =
        serde_json::from_str(&overrides_json).map_err(|_| Error::Invalid)?;
    let overrides = override_items
        .into_iter()
        .map(|r| ProductFeeOverride {
            product_id: r.product_id,
            group_id: r.group_id,
            choice_id: r.choice_id,
            fee_minor: r.fee_minor,
        })
        .collect();
    Ok((groups, overrides))
}

#[allow(clippy::too_many_arguments)]
pub async fn resolve_and_bind_options(
    tx: &mut Tx<'_>,
    store: u64,
    order_id: i64,
    line_id: u64,
    product_id: i64,
    currency: [u8; 3],
    selections: &[BoundOptionSelection],
    now_ms: i64,
) -> Result<ResolvedOptions<[u8; 3]>, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(order_id)?;
    let line_id_text = line_id.to_string();
    require_positive_i64(product_id)?;
    require_positive_i64(now_ms)?;

    let product_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_catalog.products
             WHERE store = $1 AND product_id = $2
         )",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_one(&mut **tx)
    .await?;
    if !product_exists {
        return Err(Error::Missing);
    }

    let (groups, overrides) =
        load_applicable_groups_and_overrides(tx, store_i64, product_id).await?;

    let mut option_selections = Vec::with_capacity(selections.len());
    let mut byte_lens = BTreeMap::new();
    for sel in selections {
        let attachment = match &sel.attachment {
            Some(rec) => {
                byte_lens.insert(sel.group_id, rec.byte_len);
                Some(AttachmentBinding {
                    digest: *rec.digest.as_bytes(),
                    media_type: rec.media_type.to_ascii_lowercase(),
                })
            }
            None => None,
        };
        option_selections.push(OptionSelection {
            group_id: sel.group_id,
            choice_ids: sel.choice_ids.clone(),
            attachment,
        });
    }

    let resolved = resolve_options(
        &groups,
        &overrides,
        product_id,
        currency,
        &option_selections,
    )?;

    let mut desired = BTreeMap::new();
    for (group_id, choice_id, binding) in &resolved.attachments {
        let byte_len = byte_lens.get(group_id).copied().ok_or(Error::Invalid)?;
        let byte_len_i64 = to_positive_i64(byte_len)?;
        if binding.digest == [0u8; 32] {
            return Err(CatalogError::MissingAttachment.into());
        }
        let media_type = validate_media_type(&binding.media_type)?;
        desired.insert(
            *group_id,
            (*choice_id, binding.digest, media_type, byte_len_i64),
        );
    }

    let lock_key = format!("{store_i64}:{order_id}:{line_id_text}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 744))")
        .bind(&lock_key)
        .execute(&mut **tx)
        .await?;

    let desired_count = i32::try_from(desired.len()).map_err(|_| Error::Invalid)?;
    let prior_count: Option<i32> = sqlx::query_scalar(
        "SELECT binding_count
         FROM baskrel_catalog.order_line_option_bindings
         WHERE store = $1 AND order_id = $2 AND line_id = $3::text::numeric",
    )
    .bind(store_i64)
    .bind(order_id)
    .bind(&line_id_text)
    .fetch_optional(&mut **tx)
    .await?;

    let existing_rows = sqlx::query_as::<_, AttachmentRow>(
        "SELECT store, order_id, line_id::text AS line_id_text, group_id, choice_id, digest, media_type, byte_len, bound_at_ms
         FROM baskrel_catalog.order_line_attachments
         WHERE store = $1 AND order_id = $2 AND line_id = $3::text::numeric
         ORDER BY group_id ASC
         FOR UPDATE",
    )
    .bind(store_i64)
    .bind(order_id)
    .bind(&line_id_text)
    .fetch_all(&mut **tx)
    .await?;

    if let Some(binding_count) = prior_count {
        if binding_count != desired_count || existing_rows.len() != desired.len() {
            return Err(Error::Conflict);
        }
        for row in existing_rows {
            let stored = row.into_stored()?;
            let Some(&(choice_id, digest, ref media_type, byte_len_i64)) =
                desired.get(&stored.group_id)
            else {
                return Err(Error::Conflict);
            };
            if stored.choice_id != choice_id
                || stored.digest.as_bytes() != &digest
                || stored.media_type != *media_type
                || stored.byte_len != byte_len_i64 as u64
            {
                return Err(Error::Conflict);
            }
        }
        return Ok(resolved);
    }

    if !existing_rows.is_empty() {
        return Err(Error::Conflict);
    }

    sqlx::query(
        "INSERT INTO baskrel_catalog.order_line_option_bindings
         (store, order_id, line_id, binding_count)
         VALUES ($1, $2, $3::text::numeric, $4)",
    )
    .bind(store_i64)
    .bind(order_id)
    .bind(&line_id_text)
    .bind(desired_count)
    .execute(&mut **tx)
    .await?;

    for (group_id, (choice_id, digest, media_type, byte_len_i64)) in desired {
        sqlx::query(
            "INSERT INTO baskrel_catalog.order_line_attachments
             (store, order_id, line_id, group_id, choice_id, digest, media_type, byte_len, bound_at_ms)
             VALUES ($1, $2, $3::text::numeric, $4, $5, $6, $7, $8, $9)",
        )
        .bind(store_i64)
        .bind(order_id)
        .bind(&line_id_text)
        .bind(group_id)
        .bind(choice_id)
        .bind(&digest[..])
        .bind(&media_type)
        .bind(byte_len_i64)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
    }

    Ok(resolved)
}

pub async fn load_order_line_attachments(
    tx: &mut Tx<'_>,
    store: u64,
    order_id: i64,
    line_id: u64,
) -> Result<Vec<StoredAttachment>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(order_id)?;
    let line_id_text = line_id.to_string();
    let rows = sqlx::query_as::<_, AttachmentRow>(
        "SELECT store, order_id, line_id::text AS line_id_text, group_id, choice_id, digest, media_type, byte_len, bound_at_ms
         FROM baskrel_catalog.order_line_attachments
         WHERE store = $1 AND order_id = $2 AND line_id = $3::text::numeric
         ORDER BY group_id ASC",
    )
    .bind(store_i64)
    .bind(order_id)
    .bind(&line_id_text)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(AttachmentRow::into_stored).collect()
}
