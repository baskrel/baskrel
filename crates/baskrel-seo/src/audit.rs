//! Diagnostic route and redirect audits for storefront SEO specialists.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use url::{Origin, Url};

use crate::redirects::{CompiledRedirectSet, RedirectKind, RedirectRule, RedirectStatus};
use crate::{Error, origin};

const TITLE_MIN_CHARS: usize = 15;
const TITLE_MAX_CHARS: usize = 60;
const DESCRIPTION_MIN_CHARS: usize = 50;
const DESCRIPTION_MAX_CHARS: usize = 160;
const MAX_REDIRECT_HOPS: usize = 8;

/// Normalized summary of a single storefront route for [`audit_routes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditedRoute {
    pub path: String,
    pub canonical: String,
    pub title: String,
    pub description: String,
    pub indexable: bool,
    pub in_sitemap: bool,
    pub focus_keyword: Option<String>,
    pub missing_alt_count: u32,
}

/// Classification of a title or meta description length issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LengthIssueKind {
    Missing,
    TooShort,
    TooLong,
}

/// Route failing title or meta description length thresholds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LengthIssue {
    pub path: String,
    pub kind: LengthIssueKind,
    pub char_count: usize,
}

/// Routes sharing the same normalized title, description, or focus keyword.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DuplicateGroup {
    pub value: String,
    pub paths: Vec<String>,
}

/// Aggregated SEO diagnostics for a set of storefront routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteAuditReport {
    pub route_count: usize,
    pub indexable_count: usize,
    pub noindex_paths: Vec<String>,
    pub title_issues: Vec<LengthIssue>,
    pub description_issues: Vec<LengthIssue>,
    pub duplicate_titles: Vec<DuplicateGroup>,
    pub duplicate_descriptions: Vec<DuplicateGroup>,
    pub keyword_cannibalization: Vec<DuplicateGroup>,
    pub missing_keyword_in_copy: Vec<String>,
    pub missing_alt_paths: Vec<(String, u32)>,
    pub sitemap_contradictions: Vec<String>,
}

/// Classification of a redirect rule conflict or misconfiguration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedirectConflictKind {
    ShadowsLiveRoute,
    MissingDestination,
    Chain,
    Cycle,
    SelfLoop,
    InvalidRule,
}

/// Single diagnostic finding for a redirect rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RedirectConflict {
    pub rule_id: u64,
    pub pattern: String,
    pub target: Option<String>,
    pub kind: RedirectConflictKind,
    pub detail: String,
}

/// Aggregated diagnostics across enabled and disabled redirect rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RedirectAuditReport {
    pub total_rules: usize,
    pub enabled_rules: usize,
    pub disabled_rules: usize,
    pub conflicts: Vec<RedirectConflict>,
}

/// Trim, collapse ASCII whitespace to single spaces, and Unicode-lowercase
/// text for keyword, title, and description grouping.
pub fn normalize_text(raw: &str) -> String {
    raw.split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Audit routes for length problems, duplicate metadata, keyword cannibalization,
/// missing alt text, and sitemap/canonical contradictions.
pub fn audit_routes(routes: &[AuditedRoute]) -> RouteAuditReport {
    let mut indexable_count = 0;
    let mut noindex_paths = Vec::new();
    let mut title_issues = Vec::new();
    let mut description_issues = Vec::new();
    let mut titles: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut descriptions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut keywords: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut missing_keyword_in_copy = Vec::new();
    let mut missing_alt_paths = Vec::new();
    let mut sitemap_contradictions = Vec::new();

    for route in routes {
        if route.indexable {
            indexable_count += 1;
        } else {
            noindex_paths.push(route.path.clone());
        }

        if let Some(issue) =
            check_length(&route.path, &route.title, TITLE_MIN_CHARS, TITLE_MAX_CHARS)
        {
            title_issues.push(issue);
        }
        if let Some(issue) = check_length(
            &route.path,
            &route.description,
            DESCRIPTION_MIN_CHARS,
            DESCRIPTION_MAX_CHARS,
        ) {
            description_issues.push(issue);
        }

        let norm_title = normalize_text(&route.title);
        if !norm_title.is_empty() {
            titles
                .entry(norm_title.clone())
                .or_default()
                .push(route.path.clone());
        }
        let norm_desc = normalize_text(&route.description);
        if !norm_desc.is_empty() {
            descriptions
                .entry(norm_desc.clone())
                .or_default()
                .push(route.path.clone());
        }
        if let Some(raw_kw) = route.focus_keyword.as_deref() {
            let norm_kw = normalize_text(raw_kw);
            if !norm_kw.is_empty() {
                if route.indexable {
                    keywords
                        .entry(norm_kw.clone())
                        .or_default()
                        .push(route.path.clone());
                }
                if !norm_title.contains(&norm_kw) && !norm_desc.contains(&norm_kw) {
                    missing_keyword_in_copy.push(route.path.clone());
                }
            }
        }
        if route.missing_alt_count > 0 {
            missing_alt_paths.push((route.path.clone(), route.missing_alt_count));
        }
        if has_sitemap_contradiction(route) {
            sitemap_contradictions.push(route.path.clone());
        }
    }

    noindex_paths.sort();
    missing_keyword_in_copy.sort();
    missing_alt_paths.sort_by(|a, b| a.0.cmp(&b.0));
    sitemap_contradictions.sort();

    RouteAuditReport {
        route_count: routes.len(),
        indexable_count,
        noindex_paths,
        title_issues,
        description_issues,
        duplicate_titles: collect_duplicates(titles),
        duplicate_descriptions: collect_duplicates(descriptions),
        keyword_cannibalization: collect_duplicates(keywords),
        missing_keyword_in_copy,
        missing_alt_paths,
        sitemap_contradictions,
    }
}

/// Audit redirect rules against `live_paths` for invalid rules, self-loops,
/// live-route shadowing, chains, cycles, and missing destinations.
///
/// Enabled `Exact` and `Prefix` rules with relative or same-origin HTTPS targets
/// are statically traced for live-route shadowing, self-loops, chains, cycles,
/// and missing destinations. `Regex` rules are validated individually, but their
/// target reachability is not statically traced.
pub fn audit_redirects(
    live_paths: &BTreeSet<String>,
    rules: &[RedirectRule],
    site_origin: &str,
) -> Result<RedirectAuditReport, Error> {
    let site = origin(site_origin)?;
    let mut enabled_rules = 0;
    let mut disabled_rules = 0;
    let mut conflicts = Vec::new();
    let mut valid_rules = Vec::new();

    for rule in rules {
        if rule.enabled {
            enabled_rules += 1;
        } else {
            disabled_rules += 1;
        }
        match CompiledRedirectSet::with_origin(std::slice::from_ref(rule), site_origin) {
            Ok(_) => valid_rules.push(rule.clone()),
            Err(Error::RedirectLoop) => conflicts.push(conflict(
                rule,
                RedirectConflictKind::SelfLoop,
                format!("rule {} redirects to itself", rule.pattern),
            )),
            Err(err) => conflicts.push(conflict(
                rule,
                RedirectConflictKind::InvalidRule,
                format!("invalid rule ({err:?})"),
            )),
        }
    }

    let compiled = CompiledRedirectSet::with_origin(&valid_rules, site_origin)?;
    for rule in valid_rules.iter().filter(|r| r.enabled) {
        match rule.kind {
            RedirectKind::Exact => {
                if live_paths.contains(&rule.pattern) {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::ShadowsLiveRoute,
                        format!("exact rule shadows live route {}", rule.pattern),
                    ));
                }
                if let Some(target) = rule.target.as_deref()
                    && let Some(local_target) = local_target_path(target, &site)
                {
                    trace_target(
                        rule,
                        local_target,
                        live_paths,
                        &compiled,
                        &site,
                        &mut conflicts,
                    );
                }
            }
            RedirectKind::Prefix => {
                if let Some(shadowed) = live_paths.iter().find(|p| p.starts_with(&rule.pattern)) {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::ShadowsLiveRoute,
                        format!("prefix rule shadows live route {shadowed}"),
                    ));
                }
                if let Some(target) = rule.target.as_deref()
                    && let Some(local_target) = local_target_path(target, &site)
                {
                    if local_target.starts_with(&rule.pattern) {
                        conflicts.push(conflict(
                            rule,
                            RedirectConflictKind::SelfLoop,
                            format!(
                                "prefix rule {} redirects into itself ({local_target})",
                                rule.pattern
                            ),
                        ));
                    } else {
                        trace_target(
                            rule,
                            local_target,
                            live_paths,
                            &compiled,
                            &site,
                            &mut conflicts,
                        );
                    }
                }
            }
            RedirectKind::Regex => {}
        }
    }

    Ok(RedirectAuditReport {
        total_rules: rules.len(),
        enabled_rules,
        disabled_rules,
        conflicts,
    })
}

fn check_length(path: &str, raw: &str, min_chars: usize, max_chars: usize) -> Option<LengthIssue> {
    let count = raw.trim().chars().count();
    let kind = if count == 0 {
        LengthIssueKind::Missing
    } else if count < min_chars {
        LengthIssueKind::TooShort
    } else if count > max_chars {
        LengthIssueKind::TooLong
    } else {
        return None;
    };
    Some(LengthIssue {
        path: path.to_owned(),
        kind,
        char_count: count,
    })
}

fn collect_duplicates(groups: BTreeMap<String, Vec<String>>) -> Vec<DuplicateGroup> {
    groups
        .into_iter()
        .filter_map(|(value, mut paths)| {
            if paths.len() <= 1 {
                return None;
            }
            paths.sort();
            Some(DuplicateGroup { value, paths })
        })
        .collect()
}

fn has_sitemap_contradiction(route: &AuditedRoute) -> bool {
    if !route.in_sitemap {
        return false;
    }
    if !route.indexable {
        return true;
    }
    if origin(&route.canonical).is_err() {
        return true;
    }
    let Ok(parsed) = Url::parse(&route.canonical) else {
        return true;
    };
    let canonical_path = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    canonical_path != route.path
}

fn conflict(rule: &RedirectRule, kind: RedirectConflictKind, detail: String) -> RedirectConflict {
    RedirectConflict {
        rule_id: rule.id,
        pattern: rule.pattern.clone(),
        target: rule.target.clone(),
        kind,
        detail,
    }
}

fn local_target_path(target: &str, site: &Origin) -> Option<String> {
    let parsed = if target.starts_with('/') {
        let base = Url::parse("https://audit.invalid/").ok()?;
        let joined = base.join(target).ok()?;
        if joined.origin() != base.origin() {
            return None;
        }
        joined
    } else {
        let url = Url::parse(target).ok()?;
        if &url.origin() != site {
            return None;
        }
        url
    };
    Some(match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    })
}

fn strip_query(path_with_query: &str) -> &str {
    path_with_query
        .split_once('?')
        .map_or(path_with_query, |(path, _)| path)
}

fn trace_target(
    rule: &RedirectRule,
    initial_target: String,
    live_paths: &BTreeSet<String>,
    compiled: &CompiledRedirectSet,
    site: &Origin,
    conflicts: &mut Vec<RedirectConflict>,
) {
    let mut visited = BTreeSet::from([rule.pattern.clone()]);
    if !visited.insert(initial_target.clone()) {
        conflicts.push(conflict(
            rule,
            RedirectConflictKind::Cycle,
            format!("redirect cycle detected via {initial_target}"),
        ));
        return;
    }

    let mut current = initial_target;
    for hops in 0..MAX_REDIRECT_HOPS {
        match compiled.resolve(&current) {
            Ok(Some(next)) => {
                if next.status == RedirectStatus::Gone {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::MissingDestination,
                        format!(
                            "target {current} resolves to 410 Gone rule {}",
                            next.rule_id
                        ),
                    ));
                    return;
                }
                let Some(next_loc) = next.location.as_deref() else {
                    return;
                };
                let Some(next_path) = local_target_path(next_loc, site) else {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::Chain,
                        format!("redirects through {current} to external target {next_loc}"),
                    ));
                    return;
                };
                if !visited.insert(next_path.clone()) {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::Cycle,
                        format!("redirect cycle detected via {next_path}"),
                    ));
                    return;
                }
                current = next_path;
            }
            Ok(None) => {
                if hops > 0 {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::Chain,
                        format!("redirects through {hops} extra hop(s) before {current}"),
                    ));
                }
                let dest = strip_query(&current);
                if !live_paths.contains(dest) {
                    conflicts.push(conflict(
                        rule,
                        RedirectConflictKind::MissingDestination,
                        format!("destination {dest} is not in live routes"),
                    ));
                }
                return;
            }
            Err(Error::RedirectLoop) => {
                conflicts.push(conflict(
                    rule,
                    RedirectConflictKind::Cycle,
                    format!("target {current} triggers a redirect loop"),
                ));
                return;
            }
            Err(err) => {
                conflicts.push(conflict(
                    rule,
                    RedirectConflictKind::InvalidRule,
                    format!("target {current} failed resolution ({err:?})"),
                ));
                return;
            }
        }
    }

    conflicts.push(conflict(
        rule,
        RedirectConflictKind::Chain,
        format!("redirect chain exceeds {MAX_REDIRECT_HOPS} hops"),
    ));
}
