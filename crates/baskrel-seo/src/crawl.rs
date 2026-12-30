//! Crawl directives (`robots.txt`, `X-Robots-Tag`, and pagination link relations).

use crate::{Error, local, origin};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use url::Origin;

/// Default `X-Robots-Tag` header value for staging and preview environments.
pub const STAGING_X_ROBOTS_TAG: &str = "noindex, nofollow, noarchive";

const MAX_RULES: usize = 64;
const MAX_DIRECTIVES_PER_RULE: usize = 256;
const MAX_SITEMAPS: usize = 32;
const MAX_CRAWL_DELAY_SECS: u32 = 3600;
const MAX_USER_AGENT_CHARS: usize = 256;
const MAX_RULE_PATH_LEN: usize = 2048;

/// Optional same-origin pagination relations emitted as `<link rel="prev">` / `<link rel="next">`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaginationLinks {
    #[serde(default)]
    pub prev: Option<String>,
    #[serde(default)]
    pub next: Option<String>,
}

impl PaginationLinks {
    pub(crate) fn validate(&self, site: &Origin) -> Result<(), Error> {
        if let Some(prev) = &self.prev {
            local(prev, site)?;
        }
        if let Some(next) = &self.next {
            local(next, site)?;
        }
        Ok(())
    }
}

/// One `User-agent` group inside a `robots.txt` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RobotsRule {
    pub user_agent: String,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub disallow: Vec<String>,
    #[serde(default)]
    pub crawl_delay_secs: Option<u32>,
}

/// Validated `robots.txt` generator for staging and production storefronts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RobotsTxt {
    #[serde(default)]
    pub rules: Vec<RobotsRule>,
    #[serde(default)]
    pub sitemaps: Vec<String>,
}

impl RobotsTxt {
    /// Return a `robots.txt` blocking all crawlers (suitable for staging environments).
    pub fn disallow_all() -> Self {
        Self {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: Vec::new(),
                disallow: vec!["/".into()],
                crawl_delay_secs: None,
            }],
            sitemaps: Vec::new(),
        }
    }

    /// Validate line safety, rule/directive counts, path syntax, crawl delays, and sitemap URLs.
    pub fn validate(&self) -> Result<(), Error> {
        if self.rules.is_empty() || self.rules.len() > MAX_RULES {
            return Err(Error::Robots);
        }
        if self.sitemaps.len() > MAX_SITEMAPS {
            return Err(Error::Robots);
        }
        for rule in &self.rules {
            if rule.user_agent.trim().is_empty()
                || rule.user_agent.chars().count() > MAX_USER_AGENT_CHARS
                || rule.user_agent.contains('#')
                || rule.user_agent.chars().any(char::is_control)
            {
                return Err(Error::Robots);
            }
            if rule.allow.len() + rule.disallow.len() > MAX_DIRECTIVES_PER_RULE {
                return Err(Error::Robots);
            }
            for path in rule.disallow.iter().chain(rule.allow.iter()) {
                validate_rule_path(path)?;
            }
            if let Some(delay) = rule.crawl_delay_secs
                && !(1..=MAX_CRAWL_DELAY_SECS).contains(&delay)
            {
                return Err(Error::Robots);
            }
        }
        for sitemap_url in &self.sitemaps {
            origin(sitemap_url).map_err(|_| Error::Robots)?;
        }
        Ok(())
    }

    /// Validate and render a deterministic UTF-8 `robots.txt` body.
    pub fn render(&self) -> Result<String, Error> {
        self.validate()?;
        let mut out = String::new();
        for (i, rule) in self.rules.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            writeln!(out, "User-agent: {}", rule.user_agent).unwrap();
            for path in &rule.disallow {
                writeln!(out, "Disallow: {path}").unwrap();
            }
            for path in &rule.allow {
                writeln!(out, "Allow: {path}").unwrap();
            }
            if let Some(delay) = rule.crawl_delay_secs {
                writeln!(out, "Crawl-delay: {delay}").unwrap();
            }
        }
        if !self.sitemaps.is_empty() {
            out.push('\n');
            for sitemap_url in &self.sitemaps {
                writeln!(out, "Sitemap: {sitemap_url}").unwrap();
            }
        }
        Ok(out)
    }
}

fn validate_rule_path(path: &str) -> Result<(), Error> {
    if path.is_empty() {
        return Ok(());
    }
    if path.len() > MAX_RULE_PATH_LEN
        || !path.starts_with('/')
        || path.contains('#')
        || path.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Robots);
    }
    Ok(())
}
