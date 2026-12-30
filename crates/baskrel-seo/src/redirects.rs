//! Safe redirect rule validation, precedence resolution, and loop protection.

use std::cmp::Reverse;

use url::Origin;

use crate::safe_regex::{MAX_INPUT_LEN, SafeRegex};
use crate::{Error, origin};

/// How a redirect rule matches incoming request paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RedirectKind {
    Exact,
    Prefix,
    Regex,
}

/// HTTP status code emitted for a matched redirect rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RedirectStatus {
    MovedPermanently,
    Found,
    Gone,
}

impl RedirectStatus {
    /// Return the numeric HTTP status code (`301`, `302`, or `410`).
    pub fn code(self) -> u16 {
        match self {
            Self::MovedPermanently => 301,
            Self::Found => 302,
            Self::Gone => 410,
        }
    }

    /// Parse a numeric HTTP status code (`301`, `302`, or `410`).
    pub fn from_code(code: u16) -> Result<Self, Error> {
        match code {
            301 => Ok(Self::MovedPermanently),
            302 => Ok(Self::Found),
            410 => Ok(Self::Gone),
            _ => Err(Error::Redirect),
        }
    }
}

/// Store-defined redirect or tombstoned (`410 Gone`) rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectRule {
    pub id: u64,
    pub pattern: String,
    pub kind: RedirectKind,
    pub status: RedirectStatus,
    pub target: Option<String>,
    pub priority: i32,
    pub enabled: bool,
}

/// Outcome of resolving a request path against a [`CompiledRedirectSet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRedirect {
    pub rule_id: u64,
    pub status: RedirectStatus,
    pub location: Option<String>,
    pub kind: RedirectKind,
}

fn has_unsafe_chars(s: &str) -> bool {
    s.contains('\\') || s.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn validate_path(path: &str) -> Result<(), Error> {
    if path.is_empty()
        || path.len() > MAX_INPUT_LEN
        || !path.starts_with('/')
        || path.starts_with("//")
        || has_unsafe_chars(path)
    {
        return Err(Error::Redirect);
    }
    Ok(())
}

fn validate_target(target: &str) -> Result<Option<Origin>, Error> {
    if target.is_empty() || target.len() > MAX_INPUT_LEN || has_unsafe_chars(target) {
        return Err(Error::Redirect);
    }
    if target.starts_with('/') {
        if target.starts_with("//") {
            return Err(Error::Redirect);
        }
        Ok(None)
    } else {
        Ok(Some(origin(target).map_err(|_| Error::Redirect)?))
    }
}

fn validate_regex_target(target: &str) -> Result<Option<Origin>, Error> {
    let resolved_origin = validate_target(target)?;
    if let Some(rest) = target.strip_prefix("https://") {
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        if rest[..authority_end].contains('$') {
            return Err(Error::Redirect);
        }
    }
    Ok(resolved_origin)
}

impl RedirectRule {
    /// Validate pattern syntax, status/target pairing, target safety, and static loops.
    pub fn validate(&self) -> Result<(), Error> {
        let compiled_regex = match self.kind {
            RedirectKind::Exact | RedirectKind::Prefix => {
                validate_path(&self.pattern)?;
                None
            }
            RedirectKind::Regex => {
                if self.pattern.is_empty() {
                    return Err(Error::Redirect);
                }
                Some(SafeRegex::compile(&self.pattern)?)
            }
        };

        match (self.status, self.target.as_deref()) {
            (RedirectStatus::Gone, None) => Ok(()),
            (RedirectStatus::Gone, Some(_))
            | (RedirectStatus::MovedPermanently | RedirectStatus::Found, None) => {
                Err(Error::Redirect)
            }
            (RedirectStatus::MovedPermanently | RedirectStatus::Found, Some(target)) => {
                if let Some(regex) = compiled_regex {
                    validate_regex_target(target)?;
                    regex.validate_replacement(target)?;
                } else {
                    validate_target(target)?;
                    if self.kind == RedirectKind::Exact && target == self.pattern {
                        return Err(Error::RedirectLoop);
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone)]
struct ExactEntry {
    id: u64,
    pattern: String,
    status: RedirectStatus,
    target: Option<String>,
    priority: i32,
}

#[derive(Debug, Clone)]
struct RegexEntry {
    id: u64,
    regex: SafeRegex,
    status: RedirectStatus,
    target: Option<String>,
    expected_origin: Option<Origin>,
    priority: i32,
}

/// Pre-validated, precedence-sorted redirect table.
///
/// Precedence: `Exact` (`priority ASC, id ASC`), then longest `Prefix`
/// (`len DESC, priority ASC, id ASC`), then `Regex` (`priority ASC, id ASC`).
#[derive(Debug, Clone)]
pub struct CompiledRedirectSet {
    exact: Vec<ExactEntry>,
    prefix: Vec<ExactEntry>,
    regex: Vec<RegexEntry>,
}

impl CompiledRedirectSet {
    /// Validate every rule and compile enabled rules in precedence order.
    pub fn new(rules: &[RedirectRule]) -> Result<Self, Error> {
        let mut exact = Vec::new();
        let mut prefix = Vec::new();
        let mut regex = Vec::new();

        for rule in rules {
            rule.validate()?;
            if !rule.enabled {
                continue;
            }
            match rule.kind {
                RedirectKind::Exact => exact.push(ExactEntry {
                    id: rule.id,
                    pattern: rule.pattern.clone(),
                    status: rule.status,
                    target: rule.target.clone(),
                    priority: rule.priority,
                }),
                RedirectKind::Prefix => prefix.push(ExactEntry {
                    id: rule.id,
                    pattern: rule.pattern.clone(),
                    status: rule.status,
                    target: rule.target.clone(),
                    priority: rule.priority,
                }),
                RedirectKind::Regex => {
                    let expected_origin = match rule.target.as_deref() {
                        Some(target) => validate_regex_target(target)?,
                        None => None,
                    };
                    regex.push(RegexEntry {
                        id: rule.id,
                        regex: SafeRegex::compile(&rule.pattern)?,
                        status: rule.status,
                        target: rule.target.clone(),
                        expected_origin,
                        priority: rule.priority,
                    });
                }
            }
        }

        exact.sort_by_key(|r| (r.priority, r.id));
        prefix.sort_by_key(|r| (Reverse(r.pattern.len()), r.priority, r.id));
        regex.sort_by_key(|r| (r.priority, r.id));

        Ok(Self {
            exact,
            prefix,
            regex,
        })
    }

    /// Resolve `path` against enabled rules, re-validating targets and guarding self-loops.
    pub fn resolve(&self, path: &str) -> Result<Option<ResolvedRedirect>, Error> {
        validate_path(path)?;

        if let Some(rule) = self.exact.iter().find(|r| r.pattern == path) {
            return finalize(
                rule.id,
                rule.status,
                rule.target.clone(),
                RedirectKind::Exact,
                path,
                None,
            );
        }

        if let Some(rule) = self.prefix.iter().find(|r| path.starts_with(&r.pattern)) {
            return finalize(
                rule.id,
                rule.status,
                rule.target.clone(),
                RedirectKind::Prefix,
                path,
                None,
            );
        }

        for rule in &self.regex {
            match (rule.status, rule.target.as_deref()) {
                (RedirectStatus::Gone, None) => {
                    if rule.regex.is_match(path)? {
                        return Ok(Some(ResolvedRedirect {
                            rule_id: rule.id,
                            status: RedirectStatus::Gone,
                            location: None,
                            kind: RedirectKind::Regex,
                        }));
                    }
                }
                (RedirectStatus::MovedPermanently | RedirectStatus::Found, Some(template)) => {
                    if let Some(location) = rule.regex.substitute(path, template)? {
                        return finalize(
                            rule.id,
                            rule.status,
                            Some(location),
                            RedirectKind::Regex,
                            path,
                            rule.expected_origin.as_ref(),
                        );
                    }
                }
                _ => return Err(Error::Redirect),
            }
        }

        Ok(None)
    }
}

fn finalize(
    rule_id: u64,
    status: RedirectStatus,
    location: Option<String>,
    kind: RedirectKind,
    input_path: &str,
    expected_origin: Option<&Origin>,
) -> Result<Option<ResolvedRedirect>, Error> {
    match (status, location) {
        (RedirectStatus::Gone, None) => Ok(Some(ResolvedRedirect {
            rule_id,
            status: RedirectStatus::Gone,
            location: None,
            kind,
        })),
        (RedirectStatus::MovedPermanently | RedirectStatus::Found, Some(loc)) => {
            let resolved_origin = validate_target(&loc)?;
            if let Some(expected) = expected_origin
                && resolved_origin.as_ref() != Some(expected)
            {
                return Err(Error::Redirect);
            }
            if loc == input_path {
                return Err(Error::RedirectLoop);
            }
            Ok(Some(ResolvedRedirect {
                rule_id,
                status,
                location: Some(loc),
                kind,
            }))
        }
        _ => Err(Error::Redirect),
    }
}
