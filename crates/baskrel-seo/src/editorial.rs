//! Editorial SEO overrides, site-wide defaults, and structured robots directives.

use std::collections::BTreeSet;

use crate::crawl::RobotsTxt;
use crate::safe_regex::MAX_INPUT_LEN;
use crate::schema::MerchantEntity;
use crate::social::{ImageMeta, SocialMeta, TwitterCard};
use crate::{
    Error, HeadOptions, MAX_META_KEYWORDS_CHARS, Page, local, origin, valid_bounded_text,
    valid_label,
};
use serde::{Deserialize, Serialize};
use url::Origin;

pub(crate) const MAX_TITLE_LEN: usize = 512;
pub(crate) const MAX_DESCRIPTION_LEN: usize = 2048;
pub(crate) const MAX_CATEGORY_LEN: usize = 256;
pub const MAX_SECONDARY_KEYWORDS: usize = 20;

const MAX_KEYWORD_CHARS: usize = 120;
const MAX_SOCIAL_TITLE_CHARS: usize = 512;
const MAX_SOCIAL_DESCRIPTION_CHARS: usize = 2048;
const MAX_IMAGE_ALT_CHARS: usize = 512;
const MAX_NOTES_CHARS: usize = 2000;
const MAX_TITLE_TEMPLATE_CHARS: usize = 128;
const TITLE_PLACEHOLDER: &str = "{title}";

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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorialOverride {
    pub canonical_path: String,
    #[serde(default)]
    pub title_override: Option<String>,
    #[serde(default)]
    pub description_override: Option<String>,
    #[serde(default)]
    pub robots: Option<RobotsDirective>,
    #[serde(default)]
    pub primary_category: Option<String>,
    #[serde(default)]
    pub canonical_url_override: Option<String>,
    #[serde(default)]
    pub og_image_override: Option<String>,
    #[serde(default)]
    pub focus_keyword: Option<String>,
    #[serde(default)]
    pub secondary_keywords: Vec<String>,
    #[serde(default)]
    pub meta_keywords_override: Option<String>,
    #[serde(default)]
    pub og_title_override: Option<String>,
    #[serde(default)]
    pub og_description_override: Option<String>,
    #[serde(default)]
    pub og_image_alt_override: Option<String>,
    #[serde(default)]
    pub twitter_card_override: Option<TwitterCard>,
    #[serde(default)]
    pub twitter_title_override: Option<String>,
    #[serde(default)]
    pub twitter_description_override: Option<String>,
    #[serde(default)]
    pub twitter_image_override: Option<String>,
    #[serde(default)]
    pub sitemap_exclude: Option<bool>,
    #[serde(default)]
    pub notes: Option<String>,
}

impl EditorialOverride {
    /// Construct an empty override targeting `canonical_path`.
    pub fn for_path(path: impl Into<String>) -> Self {
        Self {
            canonical_path: path.into(),
            ..Self::default()
        }
    }

    /// Return `true` when no override field is populated beyond `canonical_path`.
    pub fn is_empty_overrides(&self) -> bool {
        self.title_override.is_none()
            && self.description_override.is_none()
            && self.robots.is_none()
            && self.primary_category.is_none()
            && self.canonical_url_override.is_none()
            && self.og_image_override.is_none()
            && self.focus_keyword.is_none()
            && self.secondary_keywords.is_empty()
            && self.meta_keywords_override.is_none()
            && self.og_title_override.is_none()
            && self.og_description_override.is_none()
            && self.og_image_alt_override.is_none()
            && self.twitter_card_override.is_none()
            && self.twitter_title_override.is_none()
            && self.twitter_description_override.is_none()
            && self.twitter_image_override.is_none()
            && self.sitemap_exclude.is_none()
            && self.notes.is_none()
    }

    /// Validate path format, text safety, length limits, uniqueness, and HTTPS URLs.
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
        validate_optional_url(&self.canonical_url_override)?;
        validate_optional_url(&self.og_image_override)?;
        validate_optional_url(&self.twitter_image_override)?;

        if let Some(keyword) = &self.focus_keyword
            && !valid_bounded_text(keyword, MAX_KEYWORD_CHARS)
        {
            return Err(Error::Text);
        }
        if self.secondary_keywords.len() > MAX_SECONDARY_KEYWORDS {
            return Err(Error::Text);
        }
        let mut seen_keywords = BTreeSet::new();
        for keyword in &self.secondary_keywords {
            if !valid_bounded_text(keyword, MAX_KEYWORD_CHARS)
                || !seen_keywords.insert(crate::audit::normalize_text(keyword))
            {
                return Err(Error::Text);
            }
        }
        for (value, limit) in [
            (&self.meta_keywords_override, MAX_META_KEYWORDS_CHARS),
            (&self.og_title_override, MAX_SOCIAL_TITLE_CHARS),
            (&self.twitter_title_override, MAX_SOCIAL_TITLE_CHARS),
            (&self.og_description_override, MAX_SOCIAL_DESCRIPTION_CHARS),
            (
                &self.twitter_description_override,
                MAX_SOCIAL_DESCRIPTION_CHARS,
            ),
            (&self.og_image_alt_override, MAX_IMAGE_ALT_CHARS),
        ] {
            if let Some(text) = value
                && !valid_bounded_text(text, limit)
            {
                return Err(Error::Text);
            }
        }
        if let Some(notes) = &self.notes
            && (notes.trim().is_empty()
                || notes.chars().count() > MAX_NOTES_CHARS
                || notes.chars().any(|c| c.is_control() && c != '\n'))
        {
            return Err(Error::Text);
        }
        Ok(())
    }
}

/// Store-wide SEO defaults applied beneath per-page editorial overrides.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SiteSeoSettings {
    pub title_template: Option<String>,
    pub default_og_image: Option<String>,
    pub default_og_image_alt: Option<String>,
    pub twitter_site: Option<String>,
    pub robots_txt: Option<RobotsTxt>,
    pub merchant_entity: Option<MerchantEntity>,
}

impl SiteSeoSettings {
    /// Validate title template, default image/alt, Twitter handle, `robots.txt`, and merchant entity.
    pub fn validate(&self) -> Result<(), Error> {
        if let Some(template) = &self.title_template
            && (!template.contains(TITLE_PLACEHOLDER)
                || template.chars().count() > MAX_TITLE_TEMPLATE_CHARS
                || template.chars().any(char::is_control))
        {
            return Err(Error::Settings);
        }
        validate_optional_url(&self.default_og_image)?;
        if let Some(alt) = &self.default_og_image_alt
            && !valid_bounded_text(alt, MAX_IMAGE_ALT_CHARS)
        {
            return Err(Error::Settings);
        }
        if let Some(handle) = &self.twitter_site {
            SocialMeta {
                twitter_site: Some(handle.clone()),
                ..SocialMeta::default()
            }
            .validate()
            .map_err(|_| Error::Settings)?;
        }
        if let Some(robots_txt) = &self.robots_txt {
            robots_txt.validate()?;
        }
        if let Some(entity) = &self.merchant_entity {
            entity.validate()?;
        }
        Ok(())
    }

    /// Format `page_title` using `title_template`, falling back to `page_title` if unset or missing `{title}`.
    pub fn format_title(&self, page_title: &str) -> String {
        match &self.title_template {
            Some(template) if template.contains(TITLE_PLACEHOLDER) => {
                template.replace(TITLE_PLACEHOLDER, page_title)
            }
            _ => page_title.to_owned(),
        }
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

/// Layer optional [`SiteSeoSettings`] defaults and an [`EditorialOverride`] onto a base page and options.
pub fn apply_editorial_with_options(
    base: &Page,
    base_options: &HeadOptions,
    settings: Option<&SiteSeoSettings>,
    entry: Option<&EditorialOverride>,
) -> Result<(Page, HeadOptions), Error> {
    let base_site = origin(&base.canonical)?;
    if let Some(s) = settings {
        s.validate()?;
    }
    if let Some(e) = entry {
        e.validate()?;
    }

    let mut page = base.clone();
    let mut options = base_options.clone();

    if let Some(s) = settings {
        apply_site_defaults(base, &mut page, &mut options, s, entry, &base_site)?;
    }
    if let Some(e) = entry {
        apply_override_fields(&mut page, &mut options, e, &base_site)?;
    }

    Ok((page, options))
}

fn apply_site_defaults(
    base: &Page,
    page: &mut Page,
    options: &mut HeadOptions,
    settings: &SiteSeoSettings,
    entry: Option<&EditorialOverride>,
    base_site: &Origin,
) -> Result<(), Error> {
    let has_title_override = entry.is_some_and(|e| e.title_override.is_some());
    if !has_title_override {
        page.title = settings.format_title(&base.title);
    }
    if options.merchant.is_none()
        && let Some(entity) = &settings.merchant_entity
    {
        entity.validate_with_origin(base_site)?;
        options.merchant = Some(entity.clone());
    }
    if let Some(handle) = &settings.twitter_site {
        let social = options.social.get_or_insert_with(SocialMeta::default);
        if social.twitter_site.is_none() {
            social.twitter_site = Some(handle.clone());
        }
    }
    let has_og_image = page.image.is_some()
        || options
            .social
            .as_ref()
            .is_some_and(|s| s.og_image.is_some())
        || entry.is_some_and(|e| e.og_image_override.is_some());
    if !has_og_image && let Some(default_url) = &settings.default_og_image {
        page.image = Some(default_url.clone());
        if let Some(default_alt) = &settings.default_og_image_alt {
            let social = options.social.get_or_insert_with(SocialMeta::default);
            social.og_image = Some(ImageMeta {
                url: default_url.clone(),
                alt: Some(default_alt.clone()),
                width: None,
                height: None,
            });
        }
    }
    Ok(())
}

fn apply_override_fields(
    page: &mut Page,
    options: &mut HeadOptions,
    entry: &EditorialOverride,
    base_site: &Origin,
) -> Result<(), Error> {
    if let Some(title) = &entry.title_override {
        page.title = title.clone();
    }
    if let Some(description) = &entry.description_override {
        page.description = description.clone();
    }
    if let Some(canonical_url) = &entry.canonical_url_override {
        local(canonical_url, base_site)?;
        page.canonical = canonical_url.clone();
    }
    if let Some(robots) = entry.robots {
        options.robots = Some(robots);
        page.indexable = robots.index;
    }
    if let Some(keywords) = &entry.meta_keywords_override {
        options.meta_keywords = Some(keywords.clone());
    }
    apply_override_images(page, options, entry);
    apply_override_social(options, entry);
    Ok(())
}

fn apply_override_images(page: &mut Page, options: &mut HeadOptions, entry: &EditorialOverride) {
    if let Some(url) = &entry.og_image_override {
        page.image = Some(url.clone());
        let social = options.social.get_or_insert_with(SocialMeta::default);
        match social.og_image.as_mut() {
            Some(existing) if existing.url == *url => {
                if let Some(alt) = &entry.og_image_alt_override {
                    existing.alt = Some(alt.clone());
                }
            }
            _ => {
                social.og_image = Some(ImageMeta {
                    url: url.clone(),
                    alt: entry.og_image_alt_override.clone(),
                    width: None,
                    height: None,
                });
            }
        }
    } else if let Some(alt) = &entry.og_image_alt_override {
        if let Some(existing) = options.social.as_mut().and_then(|s| s.og_image.as_mut()) {
            existing.alt = Some(alt.clone());
        } else if let Some(url) = page.image.clone() {
            let social = options.social.get_or_insert_with(SocialMeta::default);
            social.og_image = Some(ImageMeta {
                url,
                alt: Some(alt.clone()),
                width: None,
                height: None,
            });
        }
    }
}

fn apply_override_social(options: &mut HeadOptions, entry: &EditorialOverride) {
    let has_social_override = entry.og_title_override.is_some()
        || entry.og_description_override.is_some()
        || entry.twitter_card_override.is_some()
        || entry.twitter_title_override.is_some()
        || entry.twitter_description_override.is_some()
        || entry.twitter_image_override.is_some();
    if !has_social_override {
        return;
    }
    let social = options.social.get_or_insert_with(SocialMeta::default);
    if let Some(v) = &entry.og_title_override {
        social.og_title = Some(v.clone());
    }
    if let Some(v) = &entry.og_description_override {
        social.og_description = Some(v.clone());
    }
    if let Some(v) = entry.twitter_card_override {
        social.twitter_card = Some(v);
    }
    if let Some(v) = &entry.twitter_title_override {
        social.twitter_title = Some(v.clone());
    }
    if let Some(v) = &entry.twitter_description_override {
        social.twitter_description = Some(v.clone());
    }
    if let Some(url) = &entry.twitter_image_override {
        let same_url = social
            .twitter_image
            .as_ref()
            .is_some_and(|existing| existing.url == *url);
        if !same_url {
            social.twitter_image = Some(ImageMeta {
                url: url.clone(),
                alt: None,
                width: None,
                height: None,
            });
        }
    }
}

fn validate_optional_url(raw: &Option<String>) -> Result<(), Error> {
    if let Some(url) = raw {
        if url.len() > MAX_INPUT_LEN {
            return Err(Error::Url);
        }
        origin(url)?;
    }
    Ok(())
}
