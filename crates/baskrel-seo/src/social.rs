//! Social sharing metadata overrides and image metadata validation.

use crate::{Error, origin, valid_bounded_text};
use serde::{Deserialize, Serialize};

const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_SOCIAL_TITLE_CHARS: usize = 512;
const MAX_SOCIAL_DESCRIPTION_CHARS: usize = 2048;
const MAX_IMAGE_ALT_CHARS: usize = 512;
const MAX_TWITTER_HANDLE_LEN: usize = 30;

/// Supported Twitter/X card types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TwitterCard {
    Summary,
    SummaryLargeImage,
}

impl TwitterCard {
    /// Return the HTML `twitter:card` attribute value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::SummaryLargeImage => "summary_large_image",
        }
    }

    /// Parse `"summary"` or `"summary_large_image"`.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "summary" => Ok(Self::Summary),
            "summary_large_image" => Ok(Self::SummaryLargeImage),
            _ => Err(Error::Social),
        }
    }
}

/// HTTPS social sharing image with optional alt text and pixel dimensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageMeta {
    pub url: String,
    pub alt: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl ImageMeta {
    /// Validate the HTTPS image URL, pixel dimension bounds, and alt text safety.
    pub fn validate(&self) -> Result<(), Error> {
        origin(&self.url)?;
        validate_dimension(self.width)?;
        validate_dimension(self.height)?;
        if let Some(alt) = &self.alt {
            validate_text(alt, MAX_IMAGE_ALT_CHARS)?;
        }
        Ok(())
    }
}

/// Optional Open Graph and Twitter/X metadata overrides for a rendered page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocialMeta {
    pub og_title: Option<String>,
    pub og_description: Option<String>,
    pub og_image: Option<ImageMeta>,
    pub twitter_card: Option<TwitterCard>,
    pub twitter_title: Option<String>,
    pub twitter_description: Option<String>,
    pub twitter_image: Option<ImageMeta>,
    pub twitter_site: Option<String>,
    pub twitter_creator: Option<String>,
}

impl SocialMeta {
    /// Validate every configured social text field, image, and handle.
    pub fn validate(&self) -> Result<(), Error> {
        for title in [&self.og_title, &self.twitter_title].into_iter().flatten() {
            validate_text(title, MAX_SOCIAL_TITLE_CHARS)?;
        }
        for description in [&self.og_description, &self.twitter_description]
            .into_iter()
            .flatten()
        {
            validate_text(description, MAX_SOCIAL_DESCRIPTION_CHARS)?;
        }
        if let Some(image) = &self.og_image {
            image.validate()?;
        }
        if let Some(image) = &self.twitter_image {
            image.validate()?;
        }
        for handle in [&self.twitter_site, &self.twitter_creator]
            .into_iter()
            .flatten()
        {
            validate_twitter_handle(handle)?;
        }
        Ok(())
    }
}

fn validate_dimension(value: Option<u32>) -> Result<(), Error> {
    if let Some(px) = value
        && !(1..=MAX_IMAGE_DIMENSION).contains(&px)
    {
        return Err(Error::Social);
    }
    Ok(())
}

fn validate_text(value: &str, max_chars: usize) -> Result<(), Error> {
    if !valid_bounded_text(value, max_chars) {
        return Err(Error::Social);
    }
    Ok(())
}

fn validate_twitter_handle(handle: &str) -> Result<(), Error> {
    let Some(rest) = handle.strip_prefix('@') else {
        return Err(Error::Social);
    };
    if rest.is_empty()
        || rest.len() > MAX_TWITTER_HANDLE_LEN
        || !rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(Error::Social);
    }
    Ok(())
}
