//! Ordered gallery edits for one product. The first photo is the cover.
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Photo {
    pub id: i64,
    pub alt: String,
    pub variant: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gallery {
    pub product: i64,
    pub revision: i64,
    pub photos: Vec<Photo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Append a photo. Its optional variant must be unassigned.
    Add(Photo),
    Remove(i64),
    /// Position in the resulting list, starting at one.
    Move {
        photo: i64,
        position: usize,
    },
    Alt {
        photo: i64,
        alt: String,
    },
    /// Transfer a variant to this photo, or clear the link with None.
    Assign {
        photo: i64,
        variant: Option<i64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidAlt,
    Conflict,
    IneligiblePhoto,
    IneligibleVariant,
    DuplicatePhoto,
    DuplicateVariant,
    Unchanged,
    MissingPhoto,
    InvalidPosition,
    EmptyGallery,
    RevisionOverflow,
}

fn validate_new_alt(alt: &str) -> Result<(), Error> {
    if alt.is_empty() || alt.trim() != alt {
        return Err(Error::InvalidAlt);
    }
    Ok(())
}

impl Gallery {
    fn index(&self, id: i64) -> Result<usize, Error> {
        self.photos
            .iter()
            .position(|p| p.id == id)
            .ok_or(Error::MissingPhoto)
    }

    fn validate(&self, allowed_photos: &[i64], allowed_variants: &[i64]) -> Result<(), Error> {
        let mut photos = BTreeSet::new();
        let mut variants = BTreeSet::new();
        for photo in &self.photos {
            // Imported photos can lack a description. Enforce size and safety
            // for every photo, including unchanged entries.
            if photo.alt.chars().any(char::is_control) || photo.alt.chars().count() > 250 {
                return Err(Error::InvalidAlt);
            }
            if photo.id <= 0 || !allowed_photos.contains(&photo.id) {
                return Err(Error::IneligiblePhoto);
            }
            if !photos.insert(photo.id) {
                return Err(Error::DuplicatePhoto);
            }
            if let Some(variant) = photo.variant {
                if variant <= 0 || !allowed_variants.contains(&variant) {
                    return Err(Error::IneligibleVariant);
                }
                if !variants.insert(variant) {
                    return Err(Error::DuplicateVariant);
                }
            }
        }
        Ok(())
    }

    /// Supply the currently eligible IDs for this product from trusted store data.
    /// Persist the returned gallery only if the original revision is still current.
    pub fn apply(
        &self,
        product: i64,
        expected_revision: i64,
        edit: Edit,
        allowed_photos: &[i64],
        allowed_variants: &[i64],
    ) -> Result<Gallery, Error> {
        if product <= 0
            || product != self.product
            || expected_revision <= 0
            || expected_revision != self.revision
        {
            return Err(Error::Conflict);
        }
        self.validate(allowed_photos, allowed_variants)?;
        let mut next = self.clone();
        match edit {
            Edit::Add(photo) => {
                validate_new_alt(&photo.alt)?;
                next.photos.push(photo);
            }
            Edit::Alt { photo, alt } => {
                validate_new_alt(&alt)?;
                next.photos[self.index(photo)?].alt = alt;
            }
            Edit::Assign { photo, variant } => {
                let target = self.index(photo)?;
                if variant.is_some()
                    && let Some(previous) = next.photos.iter_mut().find(|p| p.variant == variant)
                {
                    previous.variant = None;
                }
                next.photos[target].variant = variant;
            }
            Edit::Remove(id) => {
                next.photos.remove(self.index(id)?);
                if next.photos.is_empty() {
                    return Err(Error::EmptyGallery);
                }
            }
            Edit::Move { photo, position } => {
                if !(1..=self.photos.len()).contains(&position) {
                    return Err(Error::InvalidPosition);
                }
                let moved = next.photos.remove(self.index(photo)?);
                next.photos.insert(position - 1, moved);
            }
        }
        next.validate(allowed_photos, allowed_variants)?;
        if next.photos == self.photos {
            return Err(Error::Unchanged);
        }
        next.revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::RevisionOverflow)?;
        Ok(next)
    }
}
