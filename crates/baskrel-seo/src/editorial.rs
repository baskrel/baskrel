//! Editorial SEO overrides and structured robots directives.

use crate::safe_regex::MAX_INPUT_LEN;
use crate::{Error, Page, local, origin, valid_label};
use serde::{Deserialize, Serialize};

pub(crate) const MAX_TITLE_LEN: usize = 512;
pub(crate) const MAX_DESCRIPTION_LEN: usize = 2048;
pub(crate) const MAX_CATEGORY_LEN: usize = 256;

/// Maximum size of an image preview shown in search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxImagePreview {
    None,
    Standard,
    Large,
}

impl MaxImagePreview {
    /// Return the robots directive token value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Standard => "standard",
            Self::Large => "large",
        }
    }

    /// Parse `"none"`, `"standard"`, or `"large"`.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "none" => Ok(Self::None),
            "standard" => Ok(Self::Standard),
            "large" => Ok(Self::Large),
            _ => Err(Error::Robots),
        }
    }
}

/// Explicit robots meta and `X-Robots-Tag` directives for a rendered page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RobotsDirective {
    pub index: bool,
    pub follow: bool,
    #[serde(default)]
    pub noarchive: bool,
    #[serde(default)]
    pub nosnippet: bool,
    #[serde(default)]
    pub noimageindex: bool,
    #[serde(default)]
    pub max_snippet: Option<i32>,
    #[serde(default)]
    pub max_image_preview: Option<MaxImagePreview>,
    #[serde(default)]
    pub max_video_preview: Option<i32>,
}

impl Default for RobotsDirective {
    fn default() -> Self {
        Self::index_follow()
    }
}

impl RobotsDirective {
    /// Return the standard `index, follow` directive with no extra restrictions.
    pub fn index_follow() -> Self {
        Self {
            index: true,
            follow: true,
            noarchive: false,
            nosnippet: false,
            noimageindex: false,
            max_snippet: None,
            max_image_preview: None,
            max_video_preview: None,
        }
    }

    /// Return the standard `noindex, nofollow` directive with no extra restrictions.
    pub fn noindex_nofollow() -> Self {
        Self {
            index: false,
            follow: false,
            noarchive: false,
            nosnippet: false,
            noimageindex: false,
            max_snippet: None,
            max_image_preview: None,
            max_video_preview: None,
        }
    }

    /// Validate numeric snippet and video preview limits (`>= -1`).
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_snippet.is_some_and(|n| n < -1)
            || self.max_video_preview.is_some_and(|n| n < -1)
        {
            return Err(Error::Robots);
        }
        Ok(())
    }

    /// Format as a comma-separated HTML `robots` meta content attribute value.
    pub fn as_meta_content(&self) -> String {
        let mut parts = Vec::with_capacity(8);
        parts.push(if self.index { "index" } else { "noindex" }.to_owned());
        parts.push(if self.follow { "follow" } else { "nofollow" }.to_owned());
        if self.noarchive {
            parts.push("noarchive".to_owned());
        }
        if self.nosnippet {
            parts.push("nosnippet".to_owned());
        }
        if self.noimageindex {
            parts.push("noimageindex".to_owned());
        }
        if let Some(limit) = self.max_snippet {
            parts.push(format!("max-snippet:{limit}"));
        }
        if let Some(preview) = self.max_image_preview {
            parts.push(format!("max-image-preview:{}", preview.as_str()));
        }
        if let Some(limit) = self.max_video_preview {
            parts.push(format!("max-video-preview:{limit}"));
        }
        parts.join(", ")
    }

    /// Format as an HTTP `X-Robots-Tag` header value.
    pub fn as_x_robots_tag(&self) -> String {
        self.as_meta_content()
    }
}

/// Optional per-path editorial overrides layered on top of a generated [`Page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorialOverride {
    pub canonical_path: String,
    pub title_override: Option<String>,
    pub description_override: Option<String>,
    pub robots: Option<RobotsDirective>,
    pub primary_category: Option<String>,
    pub canonical_url_override: Option<String>,
    pub og_image_override: Option<String>,
}

impl EditorialOverride {
    /// Validate path format, text safety, length limits, and HTTPS URLs.
    pub fn validate(&self) -> Result<(), Error> {
        if self.canonical_path.is_empty()
            || self.canonical_path.len() > MAX_INPUT_LEN
            || !self.canonical_path.starts_with('/')
            || self.canonical_path.starts_with("//")
            || self.canonical_path.contains('\\')
            || self
                .canonical_path
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::Url);
        }
        if let Some(title) = &self.title_override
            && (!valid_label(title) || title.len() > MAX_TITLE_LEN)
        {
            return Err(Error::Text);
        }
        if let Some(description) = &self.description_override
            && (description.contains('\0') || description.len() > MAX_DESCRIPTION_LEN)
        {
            return Err(Error::Text);
        }
        if let Some(robots) = self.robots {
            robots.validate()?;
        }
        if let Some(category) = &self.primary_category
            && (!valid_label(category) || category.len() > MAX_CATEGORY_LEN)
        {
            return Err(Error::Text);
        }
        if let Some(canonical_url) = &self.canonical_url_override {
            if canonical_url.len() > MAX_INPUT_LEN {
                return Err(Error::Url);
            }
            origin(canonical_url)?;
        }
        if let Some(og_image) = &self.og_image_override {
            if og_image.len() > MAX_INPUT_LEN {
                return Err(Error::Url);
            }
            origin(og_image)?;
        }
        Ok(())
    }
}

/// Merge a validated [`EditorialOverride`] onto a base [`Page`].
///
/// Same-origin validation is enforced for `canonical_url_override` against
/// `base.canonical`, while `og_image_override` may use any valid HTTPS origin.
pub fn apply_editorial(
    base: &Page,
    entry: &EditorialOverride,
) -> Result<(Page, Option<RobotsDirective>), Error> {
    entry.validate()?;
    let base_site = origin(&base.canonical)?;
    let mut page = base.clone();

    if let Some(title) = &entry.title_override {
        page.title = title.clone();
    }
    if let Some(description) = &entry.description_override {
        page.description = description.clone();
    }
    if let Some(canonical_url) = &entry.canonical_url_override {
        local(canonical_url, &base_site)?;
        page.canonical = canonical_url.clone();
    }
    if let Some(og_image) = &entry.og_image_override {
        page.image = Some(og_image.clone());
    }
    if let Some(robots) = entry.robots {
        page.indexable = robots.index;
    }

    Ok((page, entry.robots))
}
