use crate::{
    Error, Tx, is_foreign_key_violation, is_unique_violation, require_positive_i64,
    require_read_committed, to_positive_i64,
};
use baskrel_catalog::gallery::{Edit, Error as GalleryError, Gallery, Photo};
use std::collections::BTreeSet;

#[derive(sqlx::FromRow, serde::Deserialize)]
struct PhotoRow {
    photo_id: i64,
    alt: String,
    variant_id: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct GallerySnapshotRow {
    revision: i64,
    photos_json: String,
}

async fn load_allowed_variants(
    tx: &mut Tx<'_>,
    store_i64: i64,
    product_id: i64,
) -> Result<Vec<i64>, Error> {
    let variants = sqlx::query_scalar(
        "SELECT variant_id
         FROM baskrel_catalog.variants
         WHERE store = $1 AND product_id = $2
         ORDER BY variant_id ASC",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(variants)
}

async fn load_photos(
    tx: &mut Tx<'_>,
    store_i64: i64,
    product_id: i64,
) -> Result<Vec<Photo>, Error> {
    let rows = sqlx::query_as::<_, PhotoRow>(
        "SELECT photo_id, alt, variant_id
         FROM baskrel_catalog.product_gallery_photos
         WHERE store = $1 AND product_id = $2
         ORDER BY position ASC",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Photo {
            id: row.photo_id,
            alt: row.alt,
            variant: row.variant_id,
        })
        .collect())
}

async fn insert_photos(
    tx: &mut Tx<'_>,
    store_i64: i64,
    product_id: i64,
    photos: &[Photo],
) -> Result<(), Error> {
    for (idx, photo) in photos.iter().enumerate() {
        let position = i32::try_from(idx + 1).map_err(|_| Error::Invalid)?;
        sqlx::query(
            "INSERT INTO baskrel_catalog.product_gallery_photos
             (store, product_id, photo_id, position, alt, variant_id)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(store_i64)
        .bind(product_id)
        .bind(photo.id)
        .bind(position)
        .bind(&photo.alt)
        .bind(photo.variant)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn create_gallery(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    photos: Vec<Photo>,
    allowed_photos: &[i64],
    actor: u64,
    now_ms: i64,
) -> Result<Gallery, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    require_positive_i64(product_id)?;
    require_positive_i64(now_ms)?;
    if photos.is_empty() {
        return Err(Error::Gallery(GalleryError::EmptyGallery));
    }

    let allowed_variants = load_allowed_variants(tx, store_i64, product_id).await?;
    let mut seen_photos = BTreeSet::new();
    let mut seen_variants = BTreeSet::new();
    for photo in &photos {
        if photo.alt.chars().any(char::is_control) || photo.alt.chars().count() > 250 {
            return Err(Error::Gallery(GalleryError::InvalidAlt));
        }
        if photo.id <= 0 || !allowed_photos.contains(&photo.id) {
            return Err(Error::Gallery(GalleryError::IneligiblePhoto));
        }
        if !seen_photos.insert(photo.id) {
            return Err(Error::Gallery(GalleryError::DuplicatePhoto));
        }
        if let Some(variant) = photo.variant {
            if variant <= 0 || !allowed_variants.contains(&variant) {
                return Err(Error::Gallery(GalleryError::IneligibleVariant));
            }
            if !seen_variants.insert(variant) {
                return Err(Error::Gallery(GalleryError::DuplicateVariant));
            }
        }
    }

    sqlx::query(
        "INSERT INTO baskrel_catalog.product_galleries
         (store, product_id, revision, updated_by, updated_at_ms)
         VALUES ($1, $2, 1, $3, $4)",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(actor_i64)
    .bind(now_ms)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else if is_foreign_key_violation(&err) {
            Error::Missing
        } else {
            Error::Storage(err)
        }
    })?;

    insert_photos(tx, store_i64, product_id, &photos).await?;
    Ok(Gallery {
        product: product_id,
        revision: 1,
        photos,
    })
}

pub async fn load_gallery(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
) -> Result<Option<Gallery>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    let row = sqlx::query_as::<_, GallerySnapshotRow>(
        "SELECT g.revision,
                COALESCE((
                    SELECT jsonb_agg(
                        jsonb_build_object(
                            'photo_id', p.photo_id,
                            'alt', p.alt,
                            'variant_id', p.variant_id
                        )
                        ORDER BY p.position ASC
                    )
                    FROM baskrel_catalog.product_gallery_photos p
                    WHERE p.store = g.store AND p.product_id = g.product_id
                ), '[]'::jsonb)::text AS photos_json
         FROM baskrel_catalog.product_galleries g
         WHERE g.store = $1 AND g.product_id = $2",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let rows: Vec<PhotoRow> = serde_json::from_str(&row.photos_json).map_err(|_| Error::Invalid)?;
    let photos = rows
        .into_iter()
        .map(|photo| Photo {
            id: photo.photo_id,
            alt: photo.alt,
            variant: photo.variant_id,
        })
        .collect();
    Ok(Some(Gallery {
        product: product_id,
        revision: row.revision,
        photos,
    }))
}

/// Apply an edit to a product gallery at `expected_revision`.
///
/// The trusted host adapter must resolve `allowed_photos` server-side from
/// authoritative store data under the transaction lock (never from untrusted
/// MCP or client input).
#[allow(clippy::too_many_arguments)]
pub async fn apply_gallery_edit(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    expected_revision: i64,
    edit: Edit,
    allowed_photos: &[i64],
    actor: u64,
    now_ms: i64,
) -> Result<Gallery, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    require_positive_i64(product_id)?;
    require_positive_i64(now_ms)?;

    let current_revision: Option<i64> = sqlx::query_scalar(
        "SELECT revision
         FROM baskrel_catalog.product_galleries
         WHERE store = $1 AND product_id = $2
         FOR UPDATE",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_optional(&mut **tx)
    .await?;
    let current_revision = current_revision.ok_or(Error::Missing)?;
    let photos = load_photos(tx, store_i64, product_id).await?;
    let current = Gallery {
        product: product_id,
        revision: current_revision,
        photos,
    };
    let allowed_variants = load_allowed_variants(tx, store_i64, product_id).await?;
    let next = current.apply(
        product_id,
        expected_revision,
        edit,
        allowed_photos,
        &allowed_variants,
    )?;

    let updated = sqlx::query(
        "UPDATE baskrel_catalog.product_galleries
         SET revision = $3, updated_by = $4, updated_at_ms = $5
         WHERE store = $1 AND product_id = $2 AND revision = $6",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(next.revision)
    .bind(actor_i64)
    .bind(now_ms)
    .bind(current_revision)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }

    sqlx::query(
        "DELETE FROM baskrel_catalog.product_gallery_photos
         WHERE store = $1 AND product_id = $2",
    )
    .bind(store_i64)
    .bind(product_id)
    .execute(&mut **tx)
    .await?;
    insert_photos(tx, store_i64, product_id, &next.photos).await?;
    Ok(next)
}
