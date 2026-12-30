//! Optional passkey-gated MCP tool suite for specialist SEO workflows.

use std::collections::BTreeSet;

use baskrel_access::{Actor, Authorized, Operation, Permission, Protection};
use baskrel_mcp::{Arguments, Error as McpError, Field, Input, Output, Tool};
use baskrel_previews::Document;
use baskrel_seo::audit::{
    AuditedRoute, RedirectConflict, RedirectConflictKind, audit_redirects, audit_routes,
};
use baskrel_seo::editorial::{
    EditorialOverride, RobotsDirective, SiteSeoSettings, apply_editorial_with_options,
};
use baskrel_seo::preview::{PreviewMeta, render_serp_preview};
use baskrel_seo::redirects::{RedirectKind, RedirectRule, RedirectStatus};
use baskrel_seo::social::TwitterCard;
use baskrel_seo::{HeadOptions, Page, validate_https_origin, validate_same_origin};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    Error, StoredEditorial, StoredRedirect, StoredSiteSettings, Tx, delete_editorial,
    delete_redirect, load_editorial, load_redirects, load_site_settings, upsert_editorial,
    upsert_redirect, upsert_site_settings,
};

const UNTRUSTED_SOURCE: &str = "baskrel_seo";
const EDITORIAL_TARGET_TAG: &str = "baskrel-seo-editorial";
const SETTINGS_TARGET_TAG: &str = "baskrel-seo-settings";

const INSPECT_INPUTS: &[Input] = &[Input::Text("path", 2048)];
const PREVIEW_INPUTS: &[Input] = &[
    Input::Text("path", 2048),
    Input::Text("expected_revision", 20),
    Input::Text("patch_json", 32_768),
];
const UPSERT_EDITORIAL_INPUTS: &[Input] = &[
    Input::Text("path", 2048),
    Input::Text("expected_revision", 20),
    Input::Text("patch_json", 32_768),
];
const RESET_EDITORIAL_INPUTS: &[Input] = &[
    Input::Text("path", 2048),
    Input::Text("expected_revision", 20),
];
const LIST_REDIRECTS_INPUTS: &[Input] = &[Input::Flag("include_disabled")];
const UPSERT_REDIRECT_INPUTS: &[Input] = &[
    Input::Text("rule_json", 16_384),
    Input::Text("expected_revision", 20),
];
const DELETE_REDIRECT_INPUTS: &[Input] = &[
    Input::Positive("rule_id"),
    Input::Text("expected_revision", 20),
];
const UPSERT_SITE_SETTINGS_INPUTS: &[Input] = &[
    Input::Text("settings_json", 32_768),
    Input::Text("expected_revision", 20),
];

/// Exhaustive permission set for SEO MCP tools.
///
/// Read, preview, and audit operations are `Protection::Routine`; every live
/// storefront SEO mutation requires `Protection::Confirm` passkey approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SeoPermission {
    Read,
    EditEditorial,
    ResetEditorial,
    ManageRedirects,
    EditSiteSettings,
}

impl Permission for SeoPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Read => Protection::Routine,
            Self::EditEditorial
            | Self::ResetEditorial
            | Self::ManageRedirects
            | Self::EditSiteSettings => Protection::Confirm,
        }
    }
}

/// Partial editorial SEO override patch where omitted keys preserve existing
/// values and explicit JSON `null` clears the corresponding field.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorialPatch {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub title_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub description_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub focus_keyword: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub secondary_keywords: Option<Option<Vec<String>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub meta_keywords_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub og_title_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub og_description_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub og_image_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub og_image_alt_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub twitter_card_override: Option<Option<TwitterCard>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub twitter_title_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub twitter_description_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub twitter_image_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub robots: Option<Option<RobotsDirective>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub primary_category: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub canonical_url_override: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub sitemap_exclude: Option<Option<bool>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub notes: Option<Option<String>>,
}

impl EditorialPatch {
    /// Merge this patch onto `base`, leaving omitted fields intact and clearing explicit `null` fields.
    pub fn apply_to(&self, base: &EditorialOverride) -> EditorialOverride {
        let mut next = base.clone();
        apply_opt(&mut next.title_override, &self.title_override);
        apply_opt(&mut next.description_override, &self.description_override);
        apply_opt(&mut next.focus_keyword, &self.focus_keyword);
        if let Some(keywords) = &self.secondary_keywords {
            next.secondary_keywords = keywords.clone().unwrap_or_default();
        }
        apply_opt(
            &mut next.meta_keywords_override,
            &self.meta_keywords_override,
        );
        apply_opt(&mut next.og_title_override, &self.og_title_override);
        apply_opt(
            &mut next.og_description_override,
            &self.og_description_override,
        );
        apply_opt(&mut next.og_image_override, &self.og_image_override);
        apply_opt(&mut next.og_image_alt_override, &self.og_image_alt_override);
        apply_opt(&mut next.twitter_card_override, &self.twitter_card_override);
        apply_opt(
            &mut next.twitter_title_override,
            &self.twitter_title_override,
        );
        apply_opt(
            &mut next.twitter_description_override,
            &self.twitter_description_override,
        );
        apply_opt(
            &mut next.twitter_image_override,
            &self.twitter_image_override,
        );
        apply_opt(&mut next.robots, &self.robots);
        apply_opt(&mut next.primary_category, &self.primary_category);
        apply_opt(
            &mut next.canonical_url_override,
            &self.canonical_url_override,
        );
        apply_opt(&mut next.sitemap_exclude, &self.sitemap_exclude);
        apply_opt(&mut next.notes, &self.notes);
        next
    }
}

/// Closed store-scoped SEO action authorized via `baskrel-access`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeoAction {
    Inspect {
        canonical_path: String,
    },
    Preview {
        canonical_path: String,
        expected_revision: u64,
        candidate: Box<EditorialOverride>,
    },
    AuditRoutes,
    UpsertEditorial {
        entry: Box<EditorialOverride>,
        expected_revision: u64,
    },
    ResetEditorial {
        canonical_path: String,
        expected_revision: u64,
    },
    ListRedirects {
        include_disabled: bool,
    },
    AuditRedirects,
    /// Upsert a redirect rule.
    ///
    /// Live graph re-validation in [`execute`] acquires `pg_advisory_xact_lock`
    /// and reloads persisted rules, which assumes PostgreSQL's default
    /// `READ COMMITTED` transaction isolation.
    UpsertRedirect {
        rule: RedirectRule,
        expected_revision: u64,
    },
    DeleteRedirect {
        rule_id: u64,
        expected_revision: u64,
    },
    GetSiteSettings,
    UpsertSiteSettings {
        settings: Box<SiteSeoSettings>,
        expected_revision: u64,
    },
}

/// Authorized SEO command bound to one store and one exact operation payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeoCommand {
    pub store: u64,
    pub action: SeoAction,
}

impl Operation for SeoCommand {
    type Permission = SeoPermission;

    fn permission(&self) -> Self::Permission {
        match &self.action {
            SeoAction::Inspect { .. }
            | SeoAction::Preview { .. }
            | SeoAction::AuditRoutes
            | SeoAction::ListRedirects { .. }
            | SeoAction::AuditRedirects
            | SeoAction::GetSiteSettings => SeoPermission::Read,
            SeoAction::UpsertEditorial { .. } => SeoPermission::EditEditorial,
            SeoAction::ResetEditorial { .. } => SeoPermission::ResetEditorial,
            SeoAction::UpsertRedirect { .. } | SeoAction::DeleteRedirect { .. } => {
                SeoPermission::ManageRedirects
            }
            SeoAction::UpsertSiteSettings { .. } => SeoPermission::EditSiteSettings,
        }
    }

    fn target(&self) -> u64 {
        match &self.action {
            SeoAction::Inspect { canonical_path }
            | SeoAction::Preview { canonical_path, .. }
            | SeoAction::ResetEditorial { canonical_path, .. } => {
                hashed_target(EDITORIAL_TARGET_TAG, canonical_path)
            }
            SeoAction::UpsertEditorial { entry, .. } => {
                hashed_target(EDITORIAL_TARGET_TAG, &entry.canonical_path)
            }
            SeoAction::AuditRoutes => {
                hashed_target(SETTINGS_TARGET_TAG, &format!("{}:audit_routes", self.store))
            }
            SeoAction::ListRedirects { .. } => hashed_target(
                SETTINGS_TARGET_TAG,
                &format!("{}:list_redirects", self.store),
            ),
            SeoAction::AuditRedirects => hashed_target(
                SETTINGS_TARGET_TAG,
                &format!("{}:audit_redirects", self.store),
            ),
            SeoAction::GetSiteSettings | SeoAction::UpsertSiteSettings { .. } => {
                hashed_target(SETTINGS_TARGET_TAG, &self.store.to_string())
            }
            SeoAction::UpsertRedirect { rule, .. } => rule.id,
            SeoAction::DeleteRedirect { rule_id, .. } => *rule_id,
        }
    }

    fn in_scope(&self, actor: Actor, _grants: &BTreeSet<Self::Permission>) -> bool {
        actor.store == self.store
    }
}

/// Authoritative locked snapshot passed to SEO MCP tool preparation and preview rendering.
#[derive(Clone, Debug, Default)]
pub struct SeoSnapshot {
    pub store: u64,
    pub site_origin: String,
    pub live_paths: BTreeSet<String>,
    pub editorial: Option<StoredEditorial>,
    pub base_page: Option<Page>,
    pub base_options: HeadOptions,
    pub audited_routes: Vec<AuditedRoute>,
    pub redirects: Vec<StoredRedirect>,
    pub site_settings: Option<StoredSiteSettings>,
}

/// Result returned by [`execute`], distinguishing JSON tool payloads from HTML previews.
pub enum SeoResult {
    Output(Output<SeoPermission>),
    Preview(Document),
}

/// Register the 11 specialist SEO MCP tools.
pub fn seo_tools() -> Vec<Tool<SeoCommand, SeoSnapshot>> {
    vec![
        Tool {
            name: "seo.inspect",
            description: "Inspect stored editorial overrides and effective SEO metadata for a canonical path.",
            permission: SeoPermission::Read,
            inputs: INSPECT_INPUTS,
            prepare: prepare_inspect,
        },
        Tool {
            name: "seo.preview",
            description: "Render a non-persistent, escaped HTML SERP and social card preview for a candidate editorial patch.",
            permission: SeoPermission::Read,
            inputs: PREVIEW_INPUTS,
            prepare: prepare_preview,
        },
        Tool {
            name: "seo.audit",
            description: "Audit storefront routes for length issues, duplicate metadata, keyword cannibalization, missing alt text, and sitemap contradictions.",
            permission: SeoPermission::Read,
            inputs: &[],
            prepare: prepare_audit_routes,
        },
        Tool {
            name: "seo.upsert_editorial",
            description: "Request passkey-confirmed creation or update of editorial SEO overrides for a canonical path.",
            permission: SeoPermission::EditEditorial,
            inputs: UPSERT_EDITORIAL_INPUTS,
            prepare: prepare_upsert_editorial,
        },
        Tool {
            name: "seo.reset_editorial",
            description: "Request passkey-confirmed removal of editorial SEO overrides at the expected revision.",
            permission: SeoPermission::ResetEditorial,
            inputs: RESET_EDITORIAL_INPUTS,
            prepare: prepare_reset_editorial,
        },
        Tool {
            name: "seo.list_redirects",
            description: "List redirect and tombstone rules for the authorized store.",
            permission: SeoPermission::Read,
            inputs: LIST_REDIRECTS_INPUTS,
            prepare: prepare_list_redirects,
        },
        Tool {
            name: "seo.audit_redirects",
            description: "Audit redirect rules against live storefront routes for shadowing, loops, chains, and invalid rules.",
            permission: SeoPermission::Read,
            inputs: &[],
            prepare: prepare_audit_redirects,
        },
        Tool {
            name: "seo.upsert_redirect",
            description: "Request passkey-confirmed creation or update of a redirect rule after shadowing, loop, and chain checks.",
            permission: SeoPermission::ManageRedirects,
            inputs: UPSERT_REDIRECT_INPUTS,
            prepare: prepare_upsert_redirect,
        },
        Tool {
            name: "seo.delete_redirect",
            description: "Request passkey-confirmed deletion of a redirect rule at the expected revision.",
            permission: SeoPermission::ManageRedirects,
            inputs: DELETE_REDIRECT_INPUTS,
            prepare: prepare_delete_redirect,
        },
        Tool {
            name: "seo.get_site_settings",
            description: "Fetch store-wide SEO defaults including title template, robots.txt, and merchant entity settings.",
            permission: SeoPermission::Read,
            inputs: &[],
            prepare: prepare_get_site_settings,
        },
        Tool {
            name: "seo.upsert_site_settings",
            description: "Request passkey-confirmed creation or update of store-wide SEO defaults.",
            permission: SeoPermission::EditSiteSettings,
            inputs: UPSERT_SITE_SETTINGS_INPUTS,
            prepare: prepare_upsert_site_settings,
        },
    ]
}

/// Render an escaped, CSP-safe HTML preview document for a [`SeoAction::Preview`] command.
pub fn render_preview(snapshot: &SeoSnapshot, command: &SeoCommand) -> Result<Document, McpError> {
    if snapshot.store == 0 || snapshot.store != command.store {
        return Err(McpError::InvalidArguments);
    }
    let SeoAction::Preview {
        canonical_path,
        candidate,
        ..
    } = &command.action
    else {
        return Err(McpError::InvalidArguments);
    };
    render_preview_inner(snapshot, canonical_path, candidate)
        .map_err(|_| McpError::InvalidArguments)
}

/// Execute an authorized [`SeoCommand`] inside the caller's PostgreSQL transaction.
///
/// All JSON outputs are wrapped in `Field::Untrusted { source: "baskrel_seo", text }`.
/// `SeoAction::Preview` returns `SeoResult::Preview(Document::Html(_))` without touching `tx`.
pub async fn execute(
    tx: &mut Tx<'_>,
    permit: Authorized<SeoCommand>,
    snapshot: &SeoSnapshot,
    now_ms: i64,
) -> Result<SeoResult, Error> {
    let (actor, command) = permit.into_parts();
    if actor.store != command.store || snapshot.store != command.store {
        return Err(Error::Invalid);
    }

    match command.action {
        SeoAction::Inspect { canonical_path } => {
            let stored = load_editorial(tx, command.store, &canonical_path).await?;
            let site_settings = load_site_settings(tx, command.store).await?;
            let output = format_inspect(
                &canonical_path,
                stored.as_ref(),
                site_settings.as_ref(),
                snapshot,
            )?;
            Ok(SeoResult::Output(output))
        }
        SeoAction::Preview {
            canonical_path,
            candidate,
            ..
        } => {
            let doc = render_preview_inner(snapshot, &canonical_path, &candidate)?;
            Ok(SeoResult::Preview(doc))
        }
        SeoAction::AuditRoutes => {
            let report = audit_routes(&snapshot.audited_routes);
            Ok(SeoResult::Output(format_json_output(&report)?))
        }
        SeoAction::UpsertEditorial {
            entry,
            expected_revision,
        } => {
            validate_https_origin(&snapshot.site_origin).map_err(|_| Error::Invalid)?;
            if let Some(canonical_override) = &entry.canonical_url_override {
                validate_same_origin(canonical_override, &snapshot.site_origin)
                    .map_err(|_| Error::Invalid)?;
            }
            let stored =
                upsert_editorial(tx, command.store, &entry, expected_revision, now_ms).await?;
            Ok(SeoResult::Output(format_editorial_output(&stored)?))
        }
        SeoAction::ResetEditorial {
            canonical_path,
            expected_revision,
        } => {
            delete_editorial(tx, command.store, &canonical_path, expected_revision).await?;
            Ok(SeoResult::Output(format_json_output(&json!({
                "canonical_path": canonical_path,
                "deleted": true,
                "previous_revision": expected_revision.to_string(),
            }))?))
        }
        SeoAction::ListRedirects { include_disabled } => {
            let redirects = load_redirects(tx, command.store, include_disabled).await?;
            Ok(SeoResult::Output(format_redirects_output(&redirects)?))
        }
        SeoAction::AuditRedirects => {
            let stored = load_redirects(tx, command.store, true).await?;
            let rules: Vec<RedirectRule> = stored.into_iter().map(|s| s.rule).collect();
            let report = audit_redirects(&snapshot.live_paths, &rules, &snapshot.site_origin)?;
            Ok(SeoResult::Output(format_json_output(&report)?))
        }
        SeoAction::UpsertRedirect {
            rule,
            expected_revision,
        } => {
            validate_https_origin(&snapshot.site_origin)?;
            rule.validate()?;
            acquire_redirect_lock(tx, command.store).await?;
            let live_redirects = load_redirects(tx, command.store, true).await?;
            reject_blocking_redirect_conflicts(
                &snapshot.live_paths,
                &live_redirects,
                &rule,
                &snapshot.site_origin,
            )
            .map_err(|_| Error::Conflict)?;
            let stored =
                upsert_redirect(tx, command.store, &rule, expected_revision, now_ms).await?;
            Ok(SeoResult::Output(format_redirect_output(&stored)?))
        }
        SeoAction::DeleteRedirect {
            rule_id,
            expected_revision,
        } => {
            delete_redirect(tx, command.store, rule_id, expected_revision).await?;
            Ok(SeoResult::Output(format_json_output(&json!({
                "rule_id": rule_id,
                "deleted": true,
                "previous_revision": expected_revision.to_string(),
            }))?))
        }
        SeoAction::GetSiteSettings => {
            let stored = load_site_settings(tx, command.store).await?;
            Ok(SeoResult::Output(format_site_settings_output(
                stored.as_ref(),
            )?))
        }
        SeoAction::UpsertSiteSettings {
            settings,
            expected_revision,
        } => {
            validate_https_origin(&snapshot.site_origin).map_err(|_| Error::Invalid)?;
            if let Some(entity) = &settings.merchant_entity {
                validate_same_origin(&entity.url, &snapshot.site_origin)
                    .map_err(|_| Error::Invalid)?;
            }
            let stored =
                upsert_site_settings(tx, command.store, &settings, expected_revision, now_ms)
                    .await?;
            Ok(SeoResult::Output(format_site_settings_output(Some(
                &stored,
            ))?))
        }
    }
}

/// Acquire the per-store advisory transaction lock for redirect graph checks.
///
/// Reloading live redirects after acquiring this lock assumes PostgreSQL's
/// default `READ COMMITTED` transaction isolation so commits made by the
/// previous lock holder are visible.
async fn acquire_redirect_lock(tx: &mut Tx<'_>, store: u64) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 750))")
        .bind(format!("baskrel_seo:redirects:{store}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn apply_opt<T: Clone>(target: &mut Option<T>, patch: &Option<Option<T>>) {
    if let Some(next) = patch {
        *target = next.clone();
    }
}

fn hashed_target(domain: &str, value: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0u8]);
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    let raw = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]);
    if raw == 0 { 1 } else { raw }
}

fn ensure_snapshot(snapshot: &SeoSnapshot) -> Result<u64, McpError> {
    if snapshot.store == 0 {
        return Err(McpError::InvalidArguments);
    }
    validate_https_origin(&snapshot.site_origin).map_err(|_| McpError::InvalidArguments)?;
    Ok(snapshot.store)
}

fn validate_path(path: &str) -> Result<(), McpError> {
    EditorialOverride::for_path(path)
        .validate()
        .map_err(|_| McpError::InvalidArguments)
}

fn parse_revision(raw: &str) -> Result<u64, McpError> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return Err(McpError::InvalidArguments);
    }
    let rev = raw.parse::<u64>().map_err(|_| McpError::InvalidArguments)?;
    i64::try_from(rev).map_err(|_| McpError::InvalidArguments)?;
    Ok(rev)
}

fn check_revision_match(expected: u64, existing: Option<u64>) -> Result<(), McpError> {
    match (expected, existing) {
        (0, None) => Ok(()),
        (exp, Some(actual)) if exp > 0 && exp == actual => Ok(()),
        _ => Err(McpError::InvalidArguments),
    }
}

fn check_editorial_snapshot(
    snapshot: &SeoSnapshot,
    path: &str,
    expected_revision: u64,
) -> Result<(), McpError> {
    if let Some(existing) = &snapshot.editorial
        && existing.entry.canonical_path != path
    {
        return Err(McpError::InvalidArguments);
    }
    check_revision_match(
        expected_revision,
        snapshot.editorial.as_ref().map(|e| e.revision),
    )
}

fn build_patched_editorial(
    snapshot: &SeoSnapshot,
    path: &str,
    expected_revision: u64,
    patch_json: &str,
) -> Result<EditorialOverride, McpError> {
    validate_path(path)?;
    check_editorial_snapshot(snapshot, path, expected_revision)?;
    let patch: EditorialPatch =
        serde_json::from_str(patch_json).map_err(|_| McpError::InvalidArguments)?;
    let base = snapshot
        .editorial
        .as_ref()
        .map(|s| s.entry.clone())
        .unwrap_or_else(|| EditorialOverride::for_path(path));
    let merged = patch.apply_to(&base);
    merged.validate().map_err(|_| McpError::InvalidArguments)?;
    if let Some(canonical_override) = &merged.canonical_url_override {
        validate_same_origin(canonical_override, &snapshot.site_origin)
            .map_err(|_| McpError::InvalidArguments)?;
    }
    Ok(merged)
}

fn prepare_inspect(snapshot: &SeoSnapshot, args: &Arguments) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let path = args.text("path")?;
    validate_path(path)?;
    if let Some(existing) = &snapshot.editorial
        && existing.entry.canonical_path != path
    {
        return Err(McpError::InvalidArguments);
    }
    Ok(SeoCommand {
        store,
        action: SeoAction::Inspect {
            canonical_path: path.to_owned(),
        },
    })
}

fn prepare_preview(snapshot: &SeoSnapshot, args: &Arguments) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let path = args.text("path")?;
    let expected_revision = parse_revision(args.text("expected_revision")?)?;
    let candidate =
        build_patched_editorial(snapshot, path, expected_revision, args.text("patch_json")?)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::Preview {
            canonical_path: path.to_owned(),
            expected_revision,
            candidate: Box::new(candidate),
        },
    })
}

fn prepare_audit_routes(snapshot: &SeoSnapshot, _args: &Arguments) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::AuditRoutes,
    })
}

fn prepare_upsert_editorial(
    snapshot: &SeoSnapshot,
    args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let path = args.text("path")?;
    validate_path(path)?;
    if !snapshot.live_paths.is_empty() && !snapshot.live_paths.contains(path) {
        return Err(McpError::InvalidArguments);
    }
    let expected_revision = parse_revision(args.text("expected_revision")?)?;
    let entry =
        build_patched_editorial(snapshot, path, expected_revision, args.text("patch_json")?)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::UpsertEditorial {
            entry: Box::new(entry),
            expected_revision,
        },
    })
}

fn prepare_reset_editorial(
    snapshot: &SeoSnapshot,
    args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let path = args.text("path")?;
    validate_path(path)?;
    let expected_revision = parse_revision(args.text("expected_revision")?)?;
    if expected_revision == 0 {
        return Err(McpError::InvalidArguments);
    }
    check_editorial_snapshot(snapshot, path, expected_revision)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::ResetEditorial {
            canonical_path: path.to_owned(),
            expected_revision,
        },
    })
}

fn prepare_list_redirects(
    snapshot: &SeoSnapshot,
    args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::ListRedirects {
            include_disabled: args.flag("include_disabled")?,
        },
    })
}

fn prepare_audit_redirects(
    snapshot: &SeoSnapshot,
    _args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::AuditRedirects,
    })
}

fn prepare_upsert_redirect(
    snapshot: &SeoSnapshot,
    args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let expected_revision = parse_revision(args.text("expected_revision")?)?;
    let dto: RedirectRuleDto =
        serde_json::from_str(args.text("rule_json")?).map_err(|_| McpError::InvalidArguments)?;
    let rule = dto.into_rule()?;
    if rule.id == 0 || i64::try_from(rule.id).is_err() {
        return Err(McpError::InvalidArguments);
    }
    let existing = snapshot.redirects.iter().find(|r| r.rule.id == rule.id);
    check_revision_match(expected_revision, existing.map(|r| r.revision))?;
    if snapshot
        .redirects
        .iter()
        .any(|r| r.rule.id != rule.id && r.rule.kind == rule.kind && r.rule.pattern == rule.pattern)
    {
        return Err(McpError::InvalidArguments);
    }
    reject_blocking_redirect_conflicts(
        &snapshot.live_paths,
        &snapshot.redirects,
        &rule,
        &snapshot.site_origin,
    )?;
    Ok(SeoCommand {
        store,
        action: SeoAction::UpsertRedirect {
            rule,
            expected_revision,
        },
    })
}

fn prepare_delete_redirect(
    snapshot: &SeoSnapshot,
    args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let rule_id = args.positive("rule_id")?;
    let expected_revision = parse_revision(args.text("expected_revision")?)?;
    if expected_revision == 0 {
        return Err(McpError::InvalidArguments);
    }
    let existing = snapshot.redirects.iter().find(|r| r.rule.id == rule_id);
    check_revision_match(expected_revision, existing.map(|r| r.revision))?;
    Ok(SeoCommand {
        store,
        action: SeoAction::DeleteRedirect {
            rule_id,
            expected_revision,
        },
    })
}

fn prepare_get_site_settings(
    snapshot: &SeoSnapshot,
    _args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    Ok(SeoCommand {
        store,
        action: SeoAction::GetSiteSettings,
    })
}

fn prepare_upsert_site_settings(
    snapshot: &SeoSnapshot,
    args: &Arguments,
) -> Result<SeoCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let expected_revision = parse_revision(args.text("expected_revision")?)?;
    check_revision_match(
        expected_revision,
        snapshot.site_settings.as_ref().map(|s| s.revision),
    )?;
    let settings: SiteSeoSettings = serde_json::from_str(args.text("settings_json")?)
        .map_err(|_| McpError::InvalidArguments)?;
    settings
        .validate()
        .map_err(|_| McpError::InvalidArguments)?;
    if let Some(entity) = &settings.merchant_entity {
        validate_same_origin(&entity.url, &snapshot.site_origin)
            .map_err(|_| McpError::InvalidArguments)?;
    }
    Ok(SeoCommand {
        store,
        action: SeoAction::UpsertSiteSettings {
            settings: Box::new(settings),
            expected_revision,
        },
    })
}

fn is_blocking_conflict(kind: RedirectConflictKind) -> bool {
    matches!(
        kind,
        RedirectConflictKind::ShadowsLiveRoute
            | RedirectConflictKind::Chain
            | RedirectConflictKind::Cycle
            | RedirectConflictKind::SelfLoop
            | RedirectConflictKind::InvalidRule
    )
}

fn conflict_key(conflict: &RedirectConflict) -> (u64, &'static str, &str, Option<&str>, &str) {
    let kind = match conflict.kind {
        RedirectConflictKind::ShadowsLiveRoute => "shadows_live_route",
        RedirectConflictKind::MissingDestination => "missing_destination",
        RedirectConflictKind::Chain => "chain",
        RedirectConflictKind::Cycle => "cycle",
        RedirectConflictKind::SelfLoop => "self_loop",
        RedirectConflictKind::InvalidRule => "invalid_rule",
    };
    (
        conflict.rule_id,
        kind,
        conflict.pattern.as_str(),
        conflict.target.as_deref(),
        conflict.detail.as_str(),
    )
}

fn reject_blocking_redirect_conflicts(
    live_paths: &BTreeSet<String>,
    existing: &[StoredRedirect],
    candidate: &RedirectRule,
    site_origin: &str,
) -> Result<(), McpError> {
    candidate
        .validate()
        .map_err(|_| McpError::InvalidArguments)?;
    let baseline_rules: Vec<RedirectRule> = existing.iter().map(|s| s.rule.clone()).collect();
    let baseline_report = audit_redirects(live_paths, &baseline_rules, site_origin)
        .map_err(|_| McpError::InvalidArguments)?;
    let baseline_blocking: BTreeSet<_> = baseline_report
        .conflicts
        .iter()
        .filter(|c| is_blocking_conflict(c.kind))
        .map(conflict_key)
        .collect();

    let mut candidate_rules: Vec<RedirectRule> = existing
        .iter()
        .filter(|s| s.rule.id != candidate.id)
        .map(|s| s.rule.clone())
        .collect();
    candidate_rules.push(candidate.clone());
    let candidate_report = audit_redirects(live_paths, &candidate_rules, site_origin)
        .map_err(|_| McpError::InvalidArguments)?;
    for conflict in &candidate_report.conflicts {
        if !is_blocking_conflict(conflict.kind) {
            continue;
        }
        if conflict.rule_id == candidate.id || !baseline_blocking.contains(&conflict_key(conflict))
        {
            return Err(McpError::InvalidArguments);
        }
    }
    Ok(())
}

fn canonical_path_matches(canonical_url: &str, canonical_path: &str) -> bool {
    let Some(rest) = canonical_url.strip_prefix("https://") else {
        return false;
    };
    let Some(slash_idx) = rest.find('/') else {
        return false;
    };
    let url_path_and_query = &rest[slash_idx..];
    if canonical_path.contains('?') {
        url_path_and_query == canonical_path
    } else {
        let url_path = url_path_and_query
            .split_once('?')
            .map_or(url_path_and_query, |(path, _)| path);
        url_path == canonical_path
    }
}

fn validate_base_page(page: &Page, site_origin: &str, canonical_path: &str) -> Result<(), Error> {
    validate_same_origin(&page.canonical, site_origin).map_err(|_| Error::Invalid)?;
    if !canonical_path_matches(&page.canonical, canonical_path) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn render_preview_inner(
    snapshot: &SeoSnapshot,
    canonical_path: &str,
    candidate: &EditorialOverride,
) -> Result<Document, Error> {
    validate_https_origin(&snapshot.site_origin)?;
    candidate.validate()?;
    if candidate.canonical_path != canonical_path {
        return Err(Error::Invalid);
    }
    if let Some(canonical_override) = &candidate.canonical_url_override {
        validate_same_origin(canonical_override, &snapshot.site_origin)?;
    }

    let base_page = match &snapshot.base_page {
        Some(page) => {
            validate_base_page(page, &snapshot.site_origin, canonical_path)?;
            page.clone()
        }
        None => synthetic_base_page(&snapshot.site_origin, canonical_path, candidate)?,
    };

    let (page, options) = apply_editorial_with_options(
        &base_page,
        &snapshot.base_options,
        snapshot.site_settings.as_ref().map(|s| &s.settings),
        Some(candidate),
    )?;
    let meta = PreviewMeta {
        focus_keyword: candidate.focus_keyword.as_deref(),
        secondary_keywords: &candidate.secondary_keywords,
        notes: candidate.notes.as_deref(),
    };
    let html = render_serp_preview(&page, &options, &meta)?;
    Ok(Document::Html(html))
}

fn synthetic_base_page(
    site_origin: &str,
    canonical_path: &str,
    candidate: &EditorialOverride,
) -> Result<Page, Error> {
    let rest = site_origin
        .strip_prefix("https://")
        .ok_or(baskrel_seo::Error::Url)?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin_only = &site_origin[.."https://".len() + authority_end];
    let canonical = format!("{origin_only}{canonical_path}");
    validate_same_origin(&canonical, site_origin)?;
    Ok(Page {
        title: candidate
            .title_override
            .clone()
            .unwrap_or_else(|| canonical_path.to_owned()),
        description: String::new(),
        canonical,
        language: "en".to_owned(),
        indexable: true,
        image: None,
        breadcrumbs: Vec::new(),
        alternates: Vec::new(),
        product: None,
    })
}

fn format_json_output<T: Serialize>(value: &T) -> Result<Output<SeoPermission>, Error> {
    let text = serde_json::to_string(value).map_err(|_| Error::Invalid)?;
    Ok(Output::from([(
        "result",
        Field::Untrusted {
            source: UNTRUSTED_SOURCE,
            text,
        },
    )]))
}

fn format_inspect(
    canonical_path: &str,
    stored: Option<&StoredEditorial>,
    site_settings: Option<&StoredSiteSettings>,
    snapshot: &SeoSnapshot,
) -> Result<Output<SeoPermission>, Error> {
    let effective = match &snapshot.base_page {
        Some(base_page) => {
            validate_base_page(base_page, &snapshot.site_origin, canonical_path)?;
            let (page, options) = apply_editorial_with_options(
                base_page,
                &snapshot.base_options,
                site_settings.map(|s| &s.settings),
                stored.map(|s| &s.entry),
            )?;
            let robots = match options.robots {
                Some(directive) => directive.as_meta_content(),
                None if page.indexable => "index, follow".to_owned(),
                None => "noindex, nofollow".to_owned(),
            };
            let social = options.social.as_ref();
            let og_image = social.and_then(|s| s.og_image.as_ref());
            let tw_image = social.and_then(|s| s.twitter_image.as_ref()).or(og_image);
            let og_image_url = og_image
                .map(|img| img.url.as_str())
                .or(page.image.as_deref());
            let tw_image_url = tw_image
                .map(|img| img.url.as_str())
                .or(page.image.as_deref());
            Some(json!({
                "title": page.title,
                "description": page.description,
                "canonical": page.canonical,
                "indexable": page.indexable,
                "robots": robots,
                "meta_keywords": options.meta_keywords,
                "og_image": og_image_url,
                "og_image_alt": og_image.and_then(|img| img.alt.as_deref()),
                "og_title": social.and_then(|s| s.og_title.as_deref()),
                "og_description": social.and_then(|s| s.og_description.as_deref()),
                "twitter_card": social.and_then(|s| s.twitter_card.map(TwitterCard::as_str)),
                "twitter_site": social.and_then(|s| s.twitter_site.as_deref()),
                "twitter_creator": social.and_then(|s| s.twitter_creator.as_deref()),
                "twitter_title": social.and_then(|s| s.twitter_title.as_deref()),
                "twitter_description": social.and_then(|s| s.twitter_description.as_deref()),
                "twitter_image": tw_image_url,
                "twitter_image_alt": tw_image.and_then(|img| img.alt.as_deref()),
            }))
        }
        None => None,
    };

    let revision = stored.map_or(0, |s| s.revision).to_string();
    format_json_output(&json!({
        "canonical_path": canonical_path,
        "revision": revision,
        "updated_at_ms": stored.map(|s| s.updated_at_ms),
        "override": stored.map(|s| &s.entry),
        "effective": effective,
    }))
}

fn format_editorial_output(stored: &StoredEditorial) -> Result<Output<SeoPermission>, Error> {
    format_json_output(&json!({
        "canonical_path": stored.entry.canonical_path,
        "revision": stored.revision.to_string(),
        "updated_at_ms": stored.updated_at_ms,
        "override": stored.entry,
    }))
}

fn format_redirect_output(stored: &StoredRedirect) -> Result<Output<SeoPermission>, Error> {
    format_json_output(&StoredRedirectDto::from_stored(stored))
}

fn format_redirects_output(redirects: &[StoredRedirect]) -> Result<Output<SeoPermission>, Error> {
    let items: Vec<_> = redirects
        .iter()
        .map(StoredRedirectDto::from_stored)
        .collect();
    format_json_output(&json!({ "redirects": items }))
}

fn format_site_settings_output(
    stored: Option<&StoredSiteSettings>,
) -> Result<Output<SeoPermission>, Error> {
    format_json_output(&json!({
        "revision": stored.map_or(0, |s| s.revision).to_string(),
        "updated_at_ms": stored.map(|s| s.updated_at_ms),
        "settings": stored.map(|s| &s.settings),
    }))
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RedirectKindDto {
    Exact,
    Prefix,
    Regex,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedirectRuleDto {
    id: u64,
    pattern: String,
    kind: RedirectKindDto,
    status: u16,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    priority: i32,
    #[serde(default = "default_true")]
    enabled: bool,
}

impl RedirectRuleDto {
    fn into_rule(self) -> Result<RedirectRule, McpError> {
        let kind = match self.kind {
            RedirectKindDto::Exact => RedirectKind::Exact,
            RedirectKindDto::Prefix => RedirectKind::Prefix,
            RedirectKindDto::Regex => RedirectKind::Regex,
        };
        let status =
            RedirectStatus::from_code(self.status).map_err(|_| McpError::InvalidArguments)?;
        Ok(RedirectRule {
            id: self.id,
            pattern: self.pattern,
            kind,
            status,
            target: self.target,
            priority: self.priority,
            enabled: self.enabled,
        })
    }
}

#[derive(Serialize)]
struct StoredRedirectDto<'a> {
    id: u64,
    pattern: &'a str,
    kind: &'static str,
    status: u16,
    target: Option<&'a str>,
    priority: i32,
    enabled: bool,
    hit_count: u64,
    last_hit_ms: Option<i64>,
    revision: String,
    updated_at_ms: i64,
}

impl<'a> StoredRedirectDto<'a> {
    fn from_stored(stored: &'a StoredRedirect) -> Self {
        let kind = match stored.rule.kind {
            RedirectKind::Exact => "exact",
            RedirectKind::Prefix => "prefix",
            RedirectKind::Regex => "regex",
        };
        Self {
            id: stored.rule.id,
            pattern: &stored.rule.pattern,
            kind,
            status: stored.rule.status.code(),
            target: stored.rule.target.as_deref(),
            priority: stored.rule.priority,
            enabled: stored.rule.enabled,
            hit_count: stored.hit_count,
            last_hit_ms: stored.last_hit_ms,
            revision: stored.revision.to_string(),
            updated_at_ms: stored.updated_at_ms,
        }
    }
}
