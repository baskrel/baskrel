#![cfg(feature = "mcp")]

use std::collections::BTreeSet;

use baskrel_access::{Access, Actor, Challenge, Denied, Outcome, Profile, Request, Verifier};
use baskrel_mcp::{Error as McpError, Field, Registry, Staff};
use baskrel_postgres::transaction;
use baskrel_previews::Document;
use baskrel_seo::Page;
use baskrel_seo::audit::AuditedRoute;
use baskrel_seo::crawl::{RobotsRule, RobotsTxt};
use baskrel_seo::editorial::{
    EditorialOverride, MaxImagePreview, RobotsDirective, SiteSeoSettings,
};
use baskrel_seo::redirects::{RedirectKind, RedirectRule, RedirectStatus};
use baskrel_seo::schema::{MerchantEntity, MerchantKind};
use baskrel_seo::social::{ImageMeta, SocialMeta, TwitterCard};
use baskrel_seo_postgres::mcp::{
    SeoAction, SeoCommand, SeoPermission, SeoResult, SeoSnapshot, execute, render_preview,
    seo_tools,
};
use baskrel_seo_postgres::{
    Error, StoredEditorial, StoredRedirect, load_editorial, load_redirects, load_site_settings,
    migrate,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

const STORE: u64 = 7;
const OTHER_STORE: u64 = 8;
const ORIGIN: &str = "https://shop.example/";
const NOW_MS: i64 = 1_750_000_000_000;
const EXPIRES_MS: i64 = NOW_MS + 60_000;
const SESSION_EXPIRES_MS: i64 = NOW_MS + 600_000;

struct TestVerifier(bool);

impl Verifier for TestVerifier {
    type Proof = ();

    fn verify(&self, _challenge: Challenge, _proof: &Self::Proof) -> bool {
        self.0
    }
}

fn actor(store: u64, person: u64) -> Actor {
    Actor {
        store,
        person,
        profile: Profile::Admin,
        client: 1,
    }
}

fn all_permissions() -> [SeoPermission; 5] {
    [
        SeoPermission::Read,
        SeoPermission::EditEditorial,
        SeoPermission::ResetEditorial,
        SeoPermission::ManageRedirects,
        SeoPermission::EditSiteSettings,
    ]
}

fn base_page(path: &str, title: &str, description: &str) -> Page {
    Page {
        title: title.to_owned(),
        description: description.to_owned(),
        canonical: format!("https://shop.example{path}"),
        language: "en".to_owned(),
        indexable: true,
        image: None,
        breadcrumbs: Vec::new(),
        alternates: Vec::new(),
        product: None,
    }
}

fn base_snapshot() -> SeoSnapshot {
    SeoSnapshot {
        store: STORE,
        site_origin: ORIGIN.to_owned(),
        live_paths: BTreeSet::from([
            "/".to_owned(),
            "/products/canvas-tote".to_owned(),
            "/products/linen-apron".to_owned(),
            "/collections/bags".to_owned(),
        ]),
        editorial: None,
        base_page: Some(base_page(
            "/products/canvas-tote",
            "Canvas Tote Bag",
            "Durable everyday cotton canvas tote bag with reinforced handles and interior pocket.",
        )),
        ..SeoSnapshot::default()
    }
}

fn redirect_rule(
    id: u64,
    pattern: &str,
    kind: RedirectKind,
    status: RedirectStatus,
    target: Option<&str>,
    enabled: bool,
) -> RedirectRule {
    RedirectRule {
        id,
        pattern: pattern.to_owned(),
        kind,
        status,
        target: target.map(str::to_owned),
        priority: 0,
        enabled,
    }
}

fn stored_redirect(rule: RedirectRule, revision: u64) -> StoredRedirect {
    StoredRedirect {
        rule,
        hit_count: 0,
        last_hit_ms: None,
        revision,
        updated_at_ms: NOW_MS,
    }
}

fn extract_untrusted_json(result: SeoResult) -> Value {
    match result {
        SeoResult::Output(output) => {
            assert_eq!(output.len(), 1);
            match output.get("result") {
                Some(Field::Untrusted { source, text }) => {
                    assert_eq!(*source, "baskrel_seo");
                    serde_json::from_str(text).expect("valid JSON payload")
                }
                _ => panic!("expected untrusted result field"),
            }
        }
        SeoResult::Preview(_) => panic!("expected Output, got Preview"),
    }
}

fn prepare_tool(
    name: &str,
    snapshot: &SeoSnapshot,
    raw_args: &str,
) -> Result<SeoCommand, McpError> {
    let tools = seo_tools();
    let tool = tools
        .into_iter()
        .find(|t| t.name == name)
        .expect("registered tool");
    let mut access = Access::bootstrap(STORE, 1, all_permissions(), 1, TestVerifier(true));
    let session = access
        .sign_in(actor(STORE, 1), NOW_MS, SESSION_EXPIRES_MS)
        .unwrap();
    let registry = Registry::new(seo_tools()).unwrap();
    let call = registry
        .begin(
            Staff {
                access: Some(&mut access),
                session,
                now_ms: NOW_MS,
                expires_ms: EXPIRES_MS,
            },
            name,
            raw_args,
        )
        .unwrap();
    (tool.prepare)(snapshot, call.arguments())
}

fn tool_names(list_value: &Value) -> Vec<String> {
    list_value["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect()
}

fn base_db_url() -> String {
    std::env::var("BASKREL_TEST_DATABASE_URL").expect("BASKREL_TEST_DATABASE_URL")
}

fn db_url_for(db_name: &str) -> String {
    let base = base_db_url();
    let replaced = base.replacen("/postgres?", &format!("/{db_name}?"), 1);
    assert_ne!(replaced, base, "expected /postgres? in test database URL");
    replaced
}

async fn connect_isolated(db_name: &str) -> (String, PgConnection) {
    let mut admin = PgConnection::connect(&base_db_url()).await.unwrap();
    let create = format!("CREATE DATABASE \"{db_name}\"");
    sqlx::query(AssertSqlSafe(create))
        .execute(&mut admin)
        .await
        .unwrap();
    let url = db_url_for(db_name);
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    (url, db)
}

#[test]
fn registry_discovers_only_granted_tools_and_enforces_routine_vs_confirm_separation() {
    let registry = Registry::new(seo_tools()).unwrap();
    let snapshot = base_snapshot();

    // Staff with Read-only grant sees only the 6 Routine tools.
    let mut read_access =
        Access::bootstrap(STORE, 1, [SeoPermission::Read], 10, TestVerifier(true));
    let read_session = read_access
        .sign_in(actor(STORE, 1), NOW_MS, SESSION_EXPIRES_MS)
        .unwrap();
    let listed = registry
        .list(Staff {
            access: Some(&mut read_access),
            session: read_session,
            now_ms: NOW_MS,
            expires_ms: EXPIRES_MS,
        })
        .unwrap();
    assert_eq!(
        tool_names(&listed),
        vec![
            "seo.audit",
            "seo.audit_redirects",
            "seo.get_site_settings",
            "seo.inspect",
            "seo.list_redirects",
            "seo.preview",
        ]
    );

    let err = registry
        .begin(
            Staff {
                access: Some(&mut read_access),
                session: read_session,
                now_ms: NOW_MS,
                expires_ms: EXPIRES_MS,
            },
            "seo.upsert_editorial",
            &json!({
                "path": "/products/canvas-tote",
                "expected_revision": "0",
                "patch_json": "{}"
            })
            .to_string(),
        )
        .err()
        .expect("read-only user must not access write tool");
    assert_eq!(err, McpError::UnknownTool);

    // Full-grant user gets Reply::Ready on all 6 Routine tools and Reply::Pending on all 5 Confirm tools.
    let mut access = Access::bootstrap(STORE, 2, all_permissions(), 20, TestVerifier(true));
    let session = access
        .sign_in(actor(STORE, 2), NOW_MS, SESSION_EXPIRES_MS)
        .unwrap();
    let full_list = registry
        .list(Staff {
            access: Some(&mut access),
            session,
            now_ms: NOW_MS,
            expires_ms: EXPIRES_MS,
        })
        .unwrap();
    assert_eq!(tool_names(&full_list).len(), 11);

    let routine_calls = [
        ("seo.inspect", json!({ "path": "/products/canvas-tote" })),
        (
            "seo.preview",
            json!({
                "path": "/products/canvas-tote",
                "expected_revision": "0",
                "patch_json": r#"{"title_override":"Draft"}"#
            }),
        ),
        ("seo.audit", json!({})),
        ("seo.list_redirects", json!({ "include_disabled": true })),
        ("seo.audit_redirects", json!({})),
        ("seo.get_site_settings", json!({})),
    ];
    for (name, args) in routine_calls {
        let reply = registry
            .call(
                Staff {
                    access: Some(&mut access),
                    session,
                    now_ms: NOW_MS,
                    expires_ms: EXPIRES_MS,
                },
                name,
                &args.to_string(),
                &snapshot,
                |_permit| Ok(Default::default()),
            )
            .unwrap();
        assert!(
            reply.challenge().is_none(),
            "{name} must dispatch as Routine without challenge"
        );
    }

    let mut confirm_snapshot = snapshot.clone();
    confirm_snapshot.editorial = Some(StoredEditorial {
        entry: EditorialOverride::for_path("/products/canvas-tote"),
        revision: 1,
        updated_at_ms: NOW_MS,
    });
    confirm_snapshot.redirects = vec![stored_redirect(
        redirect_rule(
            42,
            "/legacy",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/products/canvas-tote"),
            true,
        ),
        1,
    )];

    let confirm_calls = [
        (
            "seo.upsert_editorial",
            json!({
                "path": "/products/canvas-tote",
                "expected_revision": "1",
                "patch_json": r#"{"title_override":"Updated Tote"}"#
            }),
        ),
        (
            "seo.reset_editorial",
            json!({
                "path": "/products/canvas-tote",
                "expected_revision": "1"
            }),
        ),
        (
            "seo.upsert_redirect",
            json!({
                "rule_json": r#"{"id":99,"pattern":"/old-bag","kind":"exact","status":301,"target":"/products/canvas-tote","priority":0,"enabled":true}"#,
                "expected_revision": "0"
            }),
        ),
        (
            "seo.delete_redirect",
            json!({
                "rule_id": 42,
                "expected_revision": "1"
            }),
        ),
        (
            "seo.upsert_site_settings",
            json!({
                "settings_json": r#"{"title_template":"{title} | Example Shop"}"#,
                "expected_revision": "0"
            }),
        ),
    ];
    for (name, args) in confirm_calls {
        let reply = registry
            .call(
                Staff {
                    access: Some(&mut access),
                    session,
                    now_ms: NOW_MS,
                    expires_ms: EXPIRES_MS,
                },
                name,
                &args.to_string(),
                &confirm_snapshot,
                |_permit| panic!("{name} must not run before passkey confirmation"),
            )
            .unwrap();
        assert!(
            reply.challenge().is_some(),
            "{name} must require Confirm passkey approval"
        );
        assert_eq!(
            reply.result()["structuredContent"]["status"],
            "approval_required"
        );
    }

    // Cross-store command must be denied with Denied::Scope.
    let mut cross_snapshot = snapshot.clone();
    cross_snapshot.store = OTHER_STORE;
    let err = registry
        .call(
            Staff {
                access: Some(&mut access),
                session,
                now_ms: NOW_MS,
                expires_ms: EXPIRES_MS,
            },
            "seo.audit",
            "{}",
            &cross_snapshot,
            |_permit| panic!("cross-store call must be denied"),
        )
        .err()
        .expect("cross-store command must fail");
    assert_eq!(err, McpError::Denied(Denied::Scope));

    // Verify deterministic target() IDs: non-zero hashed editorial vs settings, exact rule_id for redirects.
    let editorial_cmd = prepare_tool(
        "seo.inspect",
        &snapshot,
        &json!({ "path": "/products/canvas-tote" }).to_string(),
    )
    .unwrap();
    let settings_cmd = prepare_tool("seo.get_site_settings", &snapshot, "{}").unwrap();
    let redirect_cmd = prepare_tool(
        "seo.delete_redirect",
        &confirm_snapshot,
        &json!({ "rule_id": 42, "expected_revision": "1" }).to_string(),
    )
    .unwrap();
    use baskrel_access::Operation;
    assert_ne!(editorial_cmd.target(), 0);
    assert_ne!(settings_cmd.target(), 0);
    assert_ne!(editorial_cmd.target(), settings_cmd.target());
    assert_eq!(redirect_cmd.target(), 42);
}

#[test]
fn editorial_patch_preserves_omitted_fields_clears_null_fields_and_rejects_unknown_keys_or_stale_revision()
 {
    let mut snapshot = base_snapshot();
    snapshot.editorial = Some(StoredEditorial {
        entry: EditorialOverride {
            canonical_path: "/products/canvas-tote".to_owned(),
            description_override: Some("Original editorial description.".to_owned()),
            meta_keywords_override: Some("tote, canvas".to_owned()),
            ..EditorialOverride::default()
        },
        revision: 1,
        updated_at_ms: NOW_MS,
    });

    // Step 1: Merge new fields onto revision 1 while preserving description_override and meta_keywords_override.
    let first_patch = json!({
        "focus_keyword": "canvas tote bag",
        "secondary_keywords": ["cotton tote", "everyday bag"],
        "og_title_override": "Shop Canvas Tote Bag",
        "robots": {
            "index": true,
            "follow": true,
            "noarchive": false,
            "nosnippet": false,
            "noimageindex": false,
            "max_snippet": 160,
            "max_image_preview": "large",
            "max_video_preview": -1
        }
    });
    let cmd = prepare_tool(
        "seo.upsert_editorial",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "1",
            "patch_json": first_patch.to_string()
        })
        .to_string(),
    )
    .unwrap();

    let merged = match cmd.action {
        SeoAction::UpsertEditorial {
            entry,
            expected_revision,
        } => {
            assert_eq!(expected_revision, 1);
            assert_eq!(
                entry.description_override.as_deref(),
                Some("Original editorial description.")
            );
            assert_eq!(
                entry.meta_keywords_override.as_deref(),
                Some("tote, canvas")
            );
            assert_eq!(entry.focus_keyword.as_deref(), Some("canvas tote bag"));
            assert_eq!(
                entry.secondary_keywords,
                vec!["cotton tote".to_owned(), "everyday bag".to_owned()]
            );
            assert_eq!(
                entry.og_title_override.as_deref(),
                Some("Shop Canvas Tote Bag")
            );
            assert_eq!(
                entry.robots,
                Some(RobotsDirective {
                    index: true,
                    follow: true,
                    noarchive: false,
                    nosnippet: false,
                    noimageindex: false,
                    max_snippet: Some(160),
                    max_image_preview: Some(MaxImagePreview::Large),
                    max_video_preview: Some(-1),
                })
            );
            *entry
        }
        _ => panic!("expected UpsertEditorial"),
    };

    // Step 2: Explicit JSON null clears selected fields while preserving focus_keyword.
    snapshot.editorial = Some(StoredEditorial {
        entry: merged,
        revision: 2,
        updated_at_ms: NOW_MS + 10,
    });
    let clear_patch = json!({
        "og_title_override": null,
        "meta_keywords_override": null,
        "secondary_keywords": null
    });
    let cleared_cmd = prepare_tool(
        "seo.upsert_editorial",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "2",
            "patch_json": clear_patch.to_string()
        })
        .to_string(),
    )
    .unwrap();
    match cleared_cmd.action {
        SeoAction::UpsertEditorial { entry, .. } => {
            assert_eq!(entry.og_title_override, None);
            assert_eq!(entry.meta_keywords_override, None);
            assert!(entry.secondary_keywords.is_empty());
            assert_eq!(entry.focus_keyword.as_deref(), Some("canvas tote bag"));
            assert_eq!(
                entry.description_override.as_deref(),
                Some("Original editorial description.")
            );
        }
        _ => panic!("expected UpsertEditorial"),
    }

    // Unknown field must be rejected.
    snapshot.editorial.as_mut().unwrap().revision = 1;
    let err = prepare_tool(
        "seo.upsert_editorial",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "1",
            "patch_json": r#"{"canonical":"https://evil.example/"}"#
        })
        .to_string(),
    )
    .expect_err("unknown key must fail");
    assert_eq!(err, McpError::InvalidArguments);

    // Stale/wrong expected_revision values must be rejected.
    for bad_rev in ["0", "2", "01", "-1", ""] {
        let err = prepare_tool(
            "seo.upsert_editorial",
            &snapshot,
            &json!({
                "path": "/products/canvas-tote",
                "expected_revision": bad_rev,
                "patch_json": "{}"
            })
            .to_string(),
        )
        .expect_err("wrong revision must fail");
        assert_eq!(err, McpError::InvalidArguments, "bad_rev={bad_rev}");
    }

    // Cross-origin canonical_url_override must be rejected.
    let err = prepare_tool(
        "seo.upsert_editorial",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "1",
            "patch_json": r#"{"canonical_url_override":"https://other.example/products/canvas-tote"}"#
        })
        .to_string(),
    )
    .expect_err("cross-origin canonical must fail");
    assert_eq!(err, McpError::InvalidArguments);

    // Unknown path not in non-empty live_paths must be rejected.
    snapshot.editorial = None;
    let err = prepare_tool(
        "seo.upsert_editorial",
        &snapshot,
        &json!({
            "path": "/products/does-not-exist",
            "expected_revision": "0",
            "patch_json": r#"{"title_override":"Ghost"}"#
        })
        .to_string(),
    )
    .expect_err("unknown live path must fail");
    assert_eq!(err, McpError::InvalidArguments);
}

#[test]
fn redirect_tool_blocks_live_route_shadowing_loops_and_chains() {
    let mut snapshot = base_snapshot();
    snapshot.redirects = vec![
        stored_redirect(
            redirect_rule(
                1,
                "/old-a",
                RedirectKind::Exact,
                RedirectStatus::MovedPermanently,
                Some("/old-b"),
                true,
            ),
            1,
        ),
        stored_redirect(
            redirect_rule(
                2,
                "/old-c",
                RedirectKind::Exact,
                RedirectStatus::MovedPermanently,
                Some("/products/canvas-tote"),
                true,
            ),
            1,
        ),
    ];

    let rejected_rules = [
        // Exact rule shadowing live route.
        r#"{"id":10,"pattern":"/products/canvas-tote","kind":"exact","status":301,"target":"/collections/bags","priority":0,"enabled":true}"#,
        // Prefix rule shadowing live route.
        r#"{"id":11,"pattern":"/products/","kind":"prefix","status":302,"target":"/collections/bags","priority":0,"enabled":true}"#,
        // Relative self-loop.
        r#"{"id":12,"pattern":"/loop","kind":"exact","status":301,"target":"/loop","priority":0,"enabled":true}"#,
        // Absolute same-origin self-loop.
        r#"{"id":13,"pattern":"/loop-abs","kind":"exact","status":301,"target":"https://shop.example/loop-abs","priority":0,"enabled":true}"#,
        // Upstream chain: /old-0 -> /old-c -> /products/canvas-tote.
        r#"{"id":14,"pattern":"/old-0","kind":"exact","status":301,"target":"/old-c","priority":0,"enabled":true}"#,
        // Downstream chain creating hop on existing rule 1: /old-a -> /old-b -> /products/canvas-tote.
        r#"{"id":15,"pattern":"/old-b","kind":"exact","status":301,"target":"/products/canvas-tote","priority":0,"enabled":true}"#,
        // Cycle with existing rule 1: /old-a -> /old-b -> /old-a.
        r#"{"id":16,"pattern":"/old-b","kind":"exact","status":301,"target":"/old-a","priority":0,"enabled":true}"#,
        // Invalid regex syntax (unclosed group), backreference, lookaround, and excessive nesting.
        r#"{"id":17,"pattern":"^/(unclosed","kind":"regex","status":301,"target":"/collections/bags","priority":0,"enabled":true}"#,
        r#"{"id":18,"pattern":"^/(a)\\1$","kind":"regex","status":301,"target":"/collections/bags","priority":0,"enabled":true}"#,
        r#"{"id":19,"pattern":"^/(?=a)a$","kind":"regex","status":301,"target":"/collections/bags","priority":0,"enabled":true}"#,
        r#"{"id":23,"pattern":"((((((((((((((((((a))))))))))))))))))","kind":"regex","status":301,"target":"/collections/bags","priority":0,"enabled":true}"#,
        // Unknown key in rule_json.
        r#"{"id":24,"pattern":"/legacy-x","kind":"exact","status":301,"target":"/collections/bags","extra":true}"#,
    ];
    for rule_json in rejected_rules {
        let err = prepare_tool(
            "seo.upsert_redirect",
            &snapshot,
            &json!({
                "rule_json": rule_json,
                "expected_revision": "0"
            })
            .to_string(),
        )
        .err()
        .unwrap_or_else(|| panic!("conflicting redirect rule must fail: {rule_json}"));
        assert_eq!(err, McpError::InvalidArguments, "rule_json={rule_json}");
    }

    // Valid 301, 302, and 410 rules for unused legacy paths succeed.
    let accepted_rules = [
        r#"{"id":20,"pattern":"/legacy-301","kind":"exact","status":301,"target":"/products/canvas-tote","priority":0,"enabled":true}"#,
        r#"{"id":21,"pattern":"/legacy-302","kind":"exact","status":302,"target":"/products/linen-apron","priority":0,"enabled":true}"#,
        r#"{"id":22,"pattern":"/legacy-gone","kind":"exact","status":410,"target":null,"priority":0,"enabled":true}"#,
    ];
    for rule_json in accepted_rules {
        let cmd = prepare_tool(
            "seo.upsert_redirect",
            &snapshot,
            &json!({
                "rule_json": rule_json,
                "expected_revision": "0"
            })
            .to_string(),
        )
        .expect("valid legacy redirect must succeed");
        assert!(matches!(cmd.action, SeoAction::UpsertRedirect { .. }));
    }
}

#[test]
fn site_settings_tool_enforces_same_origin_merchant_entity_url() {
    let snapshot = base_snapshot();
    let cross_origin = json!({
        "merchant_entity": {
            "kind": "Store",
            "name": "Example Shop",
            "url": "https://evil.example/",
            "logo": null,
            "telephone": null,
            "email": null,
            "address": null,
            "same_as": [],
            "opening_hours": [],
            "search_action_target": null
        }
    });
    let err = prepare_tool(
        "seo.upsert_site_settings",
        &snapshot,
        &json!({
            "settings_json": cross_origin.to_string(),
            "expected_revision": "0"
        })
        .to_string(),
    )
    .expect_err("cross-origin merchant entity must fail");
    assert_eq!(err, McpError::InvalidArguments);

    let same_origin = json!({
        "merchant_entity": {
            "kind": "Store",
            "name": "Example Shop",
            "url": "https://shop.example/",
            "logo": null,
            "telephone": null,
            "email": null,
            "address": null,
            "same_as": [],
            "opening_hours": [],
            "search_action_target": null
        }
    });
    let cmd = prepare_tool(
        "seo.upsert_site_settings",
        &snapshot,
        &json!({
            "settings_json": same_origin.to_string(),
            "expected_revision": "0"
        })
        .to_string(),
    )
    .expect("same-origin merchant entity must succeed");
    match cmd.action {
        SeoAction::UpsertSiteSettings { settings, .. } => {
            assert_eq!(
                settings.merchant_entity.as_ref().map(|m| m.url.as_str()),
                Some("https://shop.example/")
            );
        }
        _ => panic!("expected UpsertSiteSettings"),
    }
}

#[test]
fn preview_tool_returns_escaped_html_document_without_persisting() {
    let snapshot = base_snapshot();
    let cmd = prepare_tool(
        "seo.preview",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "0",
            "patch_json": json!({
                "title_override": "Tote <script>alert(1)</script>",
                "description_override": "Desc <img src=x onerror=alert(2)>",
                "focus_keyword": "tote <b>bold</b>",
                "notes": "Editorial note <script>bad()</script>"
            })
            .to_string()
        })
        .to_string(),
    )
    .unwrap();

    let doc = render_preview(&snapshot, &cmd).unwrap();
    match doc {
        Document::Html(html) => {
            assert!(html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
            assert!(!html.contains("<script>"));
            assert!(!html.contains("<img src=x"));
            assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
            assert!(html.contains("&lt;img src=x onerror=alert(2)&gt;"));
            assert!(html.contains("&lt;b&gt;bold&lt;/b&gt;"));
        }
        _ => panic!("expected Document::Html"),
    }
}

#[test]
fn render_preview_rejects_mismatched_base_page_canonical_path() {
    let mut snapshot = base_snapshot();
    snapshot.base_page = Some(base_page(
        "/products/linen-apron",
        "Linen Apron",
        "Breathable linen kitchen apron with adjustable neck strap.",
    ));
    let cmd = prepare_tool(
        "seo.preview",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "0",
            "patch_json": "{}"
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        render_preview(&snapshot, &cmd).err(),
        Some(McpError::InvalidArguments)
    );

    snapshot.base_page = Some(base_page(
        "/products/canvas-tote?variant=2",
        "Canvas Tote",
        "Durable everyday cotton canvas tote bag.",
    ));
    let query_cmd = prepare_tool(
        "seo.preview",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote?variant=1",
            "expected_revision": "0",
            "patch_json": "{}"
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        render_preview(&snapshot, &query_cmd).err(),
        Some(McpError::InvalidArguments)
    );
}

#[test]
fn mcp_tools_reject_nested_unknown_site_settings_keys_and_prefix_loops_or_cycles() {
    let mut snapshot = base_snapshot();
    for bad_settings in [
        r#"{"robots_txt":{"rules":[{"user_agent":"*","allow":[],"disallow":["/cart"],"crawl_delay_secs":null,"disalow":["/cart"]}],"sitemaps":[]}}"#,
        r#"{"merchant_entity":{"kind":"Store","name":"Shop","url":"https://shop.example/","logo":null,"telephone":null,"email":null,"address":null,"same_as":[],"opening_hours":[],"search_action_target":null,"search_action_url":"https://shop.example/search?q={q}"}}"#,
    ] {
        let err = prepare_tool(
            "seo.upsert_site_settings",
            &snapshot,
            &json!({
                "settings_json": bad_settings,
                "expected_revision": "0"
            })
            .to_string(),
        )
        .expect_err("nested unknown key must fail");
        assert_eq!(
            err,
            McpError::InvalidArguments,
            "bad_settings={bad_settings}"
        );
    }

    // Minimal nested objects still deserialize cleanly.
    let minimal = r#"{"robots_txt":{"rules":[{"user_agent":"*","disallow":["/cart"]}]},"merchant_entity":{"kind":"Store","name":"Shop","url":"https://shop.example/"}}"#;
    let cmd = prepare_tool(
        "seo.upsert_site_settings",
        &snapshot,
        &json!({
            "settings_json": minimal,
            "expected_revision": "0"
        })
        .to_string(),
    )
    .expect("minimal nested site settings must succeed");
    assert!(matches!(cmd.action, SeoAction::UpsertSiteSettings { .. }));

    // Prefix self-loop rejected.
    let err = prepare_tool(
        "seo.upsert_redirect",
        &snapshot,
        &json!({
            "rule_json": r#"{"id":50,"pattern":"/old/","kind":"prefix","status":301,"target":"/old/nested","priority":0,"enabled":true}"#,
            "expected_revision": "0"
        })
        .to_string(),
    )
    .expect_err("prefix self-loop must fail");
    assert_eq!(err, McpError::InvalidArguments);

    // Prefix-to-prefix cycle rejected.
    snapshot.redirects = vec![stored_redirect(
        redirect_rule(
            51,
            "/legacy-a/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/legacy-b/"),
            true,
        ),
        1,
    )];
    let err = prepare_tool(
        "seo.upsert_redirect",
        &snapshot,
        &json!({
            "rule_json": r#"{"id":52,"pattern":"/legacy-b/","kind":"prefix","status":301,"target":"/legacy-a/","priority":0,"enabled":true}"#,
            "expected_revision": "0"
        })
        .to_string(),
    )
    .expect_err("prefix cycle must fail");
    assert_eq!(err, McpError::InvalidArguments);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn disposable_pg_mcp_end_to_end_editorial_keywords_redirects_audits_and_site_settings() {
    let (_url, mut db) = connect_isolated("seo_mcp_e2e").await;
    let registry = Registry::new(seo_tools()).unwrap();
    let mut access = Access::bootstrap(STORE, 1, all_permissions(), 99, TestVerifier(true));
    let session = access
        .sign_in(actor(STORE, 1), NOW_MS, SESSION_EXPIRES_MS)
        .unwrap();

    let confirm = |access: &mut Access<SeoCommand, TestVerifier>,
                   name: &str,
                   args: Value,
                   snapshot: &SeoSnapshot,
                   now_ms: i64| {
        let reply = registry
            .call(
                Staff {
                    access: Some(access),
                    session,
                    now_ms,
                    expires_ms: now_ms + 60_000,
                },
                name,
                &args.to_string(),
                snapshot,
                |_| panic!("write must require confirmation"),
            )
            .unwrap();
        let challenge = reply.challenge().expect("expected pending challenge");
        let cmd = prepare_tool(name, snapshot, &args.to_string()).unwrap();
        match access
            .confirm(session, now_ms + 1, challenge, &(), Request::Perform(cmd))
            .unwrap()
        {
            Outcome::Permit(permit) => permit,
            _ => panic!("expected Outcome::Permit"),
        }
    };

    let mut snapshot = base_snapshot();
    snapshot.audited_routes = vec![
        AuditedRoute {
            path: "/products/canvas-tote".to_owned(),
            canonical: "https://shop.example/products/canvas-tote".to_owned(),
            title: "Canvas Tote Bag for Everyday Errands".to_owned(),
            description: "Durable cotton canvas tote bag designed for daily errands and light travel with reinforced straps.".to_owned(),
            indexable: true,
            in_sitemap: true,
            focus_keyword: Some("canvas tote".to_owned()),
            missing_alt_count: 0,
        },
        AuditedRoute {
            path: "/collections/bags".to_owned(),
            canonical: "https://shop.example/collections/bags".to_owned(),
            title: "Canvas Tote Collection and Utility Bags".to_owned(),
            description: "Browse our full collection of durable canvas tote styles and lightweight utility carry bags.".to_owned(),
            indexable: true,
            in_sitemap: true,
            focus_keyword: Some("  Canvas   Tote ".to_owned()),
            missing_alt_count: 0,
        },
    ];

    // 1. Upsert site settings (title_template, RobotsTxt, MerchantEntity) and verify via seo.get_site_settings.
    let settings = SiteSeoSettings {
        title_template: Some("{title} | Example Shop".to_owned()),
        default_og_image: Some("https://shop.example/images/default-og.png".to_owned()),
        default_og_image_alt: Some("Example Shop storefront".to_owned()),
        twitter_site: Some("@exampleshop".to_owned()),
        robots_txt: Some(RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".to_owned(),
                allow: vec!["/".to_owned()],
                disallow: vec!["/cart".to_owned()],
                crawl_delay_secs: None,
            }],
            sitemaps: vec!["https://shop.example/sitemap.xml".to_owned()],
        }),
        merchant_entity: Some(MerchantEntity {
            kind: MerchantKind::Store,
            name: "Example Shop".to_owned(),
            url: "https://shop.example/".to_owned(),
            logo: Some("https://shop.example/logo.png".to_owned()),
            telephone: None,
            email: Some("hello@shop.example".to_owned()),
            address: None,
            same_as: Vec::new(),
            opening_hours: Vec::new(),
            search_action_target: Some(
                "https://shop.example/search?q={search_term_string}".to_owned(),
            ),
        }),
    };
    let permit = confirm(
        &mut access,
        "seo.upsert_site_settings",
        json!({
            "settings_json": serde_json::to_string(&settings).unwrap(),
            "expected_revision": "0"
        }),
        &snapshot,
        NOW_MS,
    );
    let out = transaction(&mut db, async |tx| {
        execute(tx, permit, &snapshot, NOW_MS).await
    })
    .await
    .unwrap();
    let settings_json = extract_untrusted_json(out);
    assert_eq!(settings_json["revision"], "1");

    let get_settings_cmd = prepare_tool("seo.get_site_settings", &snapshot, "{}").unwrap();
    let get_permit = access
        .authorize(session, NOW_MS + 10, get_settings_cmd)
        .unwrap();
    let got_settings = transaction(&mut db, async |tx| {
        execute(tx, get_permit, &snapshot, NOW_MS + 10).await
    })
    .await
    .unwrap();
    let got_json = extract_untrusted_json(got_settings);
    assert_eq!(got_json["revision"], "1");
    assert_eq!(
        got_json["settings"]["title_template"],
        "{title} | Example Shop"
    );

    // 2. Preview (must not persist) and confirm seo.upsert_editorial, then inspect.
    let patch = json!({
        "title_override": "Canvas Tote Bag – Heavyweight Cotton",
        "description_override": "Heavyweight organic cotton canvas tote bag built for groceries, laptops, and weekend travel.",
        "focus_keyword": "canvas tote",
        "secondary_keywords": ["cotton tote", "reusable bag"],
        "og_title_override": "Canvas Tote Bag",
        "og_description_override": "Social summary for our heavyweight canvas tote.",
        "twitter_card_override": TwitterCard::SummaryLargeImage,
        "twitter_title_override": "Canvas Tote on X",
        "robots": {
            "index": true,
            "follow": true,
            "noarchive": false,
            "nosnippet": false,
            "noimageindex": false,
            "max_snippet": 180,
            "max_image_preview": "large",
            "max_video_preview": -1
        }
    });
    let preview_cmd = prepare_tool(
        "seo.preview",
        &snapshot,
        &json!({
            "path": "/products/canvas-tote",
            "expected_revision": "0",
            "patch_json": patch.to_string()
        })
        .to_string(),
    )
    .unwrap();
    let preview_permit = access.authorize(session, NOW_MS + 20, preview_cmd).unwrap();
    let preview_res = transaction(&mut db, async |tx| {
        execute(tx, preview_permit, &snapshot, NOW_MS + 20).await
    })
    .await
    .unwrap();
    assert!(matches!(preview_res, SeoResult::Preview(Document::Html(_))));
    let absent = transaction(&mut db, async |tx| {
        load_editorial(tx, STORE, "/products/canvas-tote").await
    })
    .await
    .unwrap();
    assert!(absent.is_none(), "seo.preview must not persist");

    let upsert_permit = confirm(
        &mut access,
        "seo.upsert_editorial",
        json!({
            "path": "/products/canvas-tote",
            "expected_revision": "0",
            "patch_json": patch.to_string()
        }),
        &snapshot,
        NOW_MS + 30,
    );
    let upserted = transaction(&mut db, async |tx| {
        execute(tx, upsert_permit, &snapshot, NOW_MS + 30).await
    })
    .await
    .unwrap();
    assert_eq!(extract_untrusted_json(upserted)["revision"], "1");

    let stored_editorial = transaction(&mut db, async |tx| {
        load_editorial(tx, STORE, "/products/canvas-tote").await
    })
    .await
    .unwrap()
    .unwrap();
    snapshot.editorial = Some(stored_editorial);

    let inspect_cmd = prepare_tool(
        "seo.inspect",
        &snapshot,
        &json!({ "path": "/products/canvas-tote" }).to_string(),
    )
    .unwrap();
    let inspect_permit = access.authorize(session, NOW_MS + 40, inspect_cmd).unwrap();
    let inspected = transaction(&mut db, async |tx| {
        execute(tx, inspect_permit, &snapshot, NOW_MS + 40).await
    })
    .await
    .unwrap();
    let inspected_json = extract_untrusted_json(inspected);
    assert_eq!(inspected_json["revision"], "1");
    assert_eq!(
        inspected_json["effective"]["title"],
        "Canvas Tote Bag – Heavyweight Cotton"
    );
    assert_eq!(inspected_json["effective"]["og_title"], "Canvas Tote Bag");
    assert_eq!(
        inspected_json["effective"]["twitter_title"],
        "Canvas Tote on X"
    );

    // 3. Run seo.audit and verify keyword_cannibalization is surfaced.
    let audit_cmd = prepare_tool("seo.audit", &snapshot, "{}").unwrap();
    let audit_permit = access.authorize(session, NOW_MS + 50, audit_cmd).unwrap();
    let audit_out = transaction(&mut db, async |tx| {
        execute(tx, audit_permit, &snapshot, NOW_MS + 50).await
    })
    .await
    .unwrap();
    let audit_json = extract_untrusted_json(audit_out);
    assert_eq!(
        audit_json["keyword_cannibalization"][0]["value"],
        "canvas tote"
    );
    assert_eq!(
        audit_json["keyword_cannibalization"][0]["paths"],
        json!(["/collections/bags", "/products/canvas-tote"])
    );

    // 4. Confirm 301 + 410 redirects, list & audit them, then delete and reset editorial (checking stale revision).
    let r1_permit = confirm(
        &mut access,
        "seo.upsert_redirect",
        json!({
            "rule_json": r#"{"id":101,"pattern":"/legacy-tote","kind":"exact","status":301,"target":"/products/canvas-tote","priority":0,"enabled":true}"#,
            "expected_revision": "0"
        }),
        &snapshot,
        NOW_MS + 60,
    );
    transaction(&mut db, async |tx| {
        execute(tx, r1_permit, &snapshot, NOW_MS + 60).await
    })
    .await
    .unwrap();

    let r2_permit = confirm(
        &mut access,
        "seo.upsert_redirect",
        json!({
            "rule_json": r#"{"id":102,"pattern":"/discontinued-tote","kind":"exact","status":410,"target":null,"priority":0,"enabled":true}"#,
            "expected_revision": "0"
        }),
        &snapshot,
        NOW_MS + 70,
    );
    transaction(&mut db, async |tx| {
        execute(tx, r2_permit, &snapshot, NOW_MS + 70).await
    })
    .await
    .unwrap();

    let list_cmd = prepare_tool(
        "seo.list_redirects",
        &snapshot,
        &json!({ "include_disabled": true }).to_string(),
    )
    .unwrap();
    let list_permit = access.authorize(session, NOW_MS + 80, list_cmd).unwrap();
    let listed_redirects = transaction(&mut db, async |tx| {
        execute(tx, list_permit, &snapshot, NOW_MS + 80).await
    })
    .await
    .unwrap();
    assert_eq!(
        extract_untrusted_json(listed_redirects)["redirects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let audit_r_cmd = prepare_tool("seo.audit_redirects", &snapshot, "{}").unwrap();
    let audit_r_permit = access.authorize(session, NOW_MS + 90, audit_r_cmd).unwrap();
    let audit_r_out = transaction(&mut db, async |tx| {
        execute(tx, audit_r_permit, &snapshot, NOW_MS + 90).await
    })
    .await
    .unwrap();
    let audit_r_json = extract_untrusted_json(audit_r_out);
    assert_eq!(audit_r_json["total_rules"], 2);
    assert_eq!(audit_r_json["conflicts"], json!([]));

    snapshot.redirects = vec![
        stored_redirect(
            redirect_rule(
                101,
                "/legacy-tote",
                RedirectKind::Exact,
                RedirectStatus::MovedPermanently,
                Some("/products/canvas-tote"),
                true,
            ),
            1,
        ),
        stored_redirect(
            redirect_rule(
                102,
                "/discontinued-tote",
                RedirectKind::Exact,
                RedirectStatus::Gone,
                None,
                true,
            ),
            1,
        ),
    ];

    // Stale revision on delete_redirect must fail in prepare.
    let stale_del = prepare_tool(
        "seo.delete_redirect",
        &snapshot,
        &json!({ "rule_id": 101, "expected_revision": "2" }).to_string(),
    );
    assert_eq!(stale_del.err(), Some(McpError::InvalidArguments));

    let del_permit = confirm(
        &mut access,
        "seo.delete_redirect",
        json!({ "rule_id": 101, "expected_revision": "1" }),
        &snapshot,
        NOW_MS + 100,
    );
    let del_out = transaction(&mut db, async |tx| {
        execute(tx, del_permit, &snapshot, NOW_MS + 100).await
    })
    .await
    .unwrap();
    assert_eq!(extract_untrusted_json(del_out)["deleted"], true);

    // Stale revision on reset_editorial must fail in prepare.
    let stale_reset = prepare_tool(
        "seo.reset_editorial",
        &snapshot,
        &json!({ "path": "/products/canvas-tote", "expected_revision": "2" }).to_string(),
    );
    assert_eq!(stale_reset.err(), Some(McpError::InvalidArguments));

    let reset_permit = confirm(
        &mut access,
        "seo.reset_editorial",
        json!({ "path": "/products/canvas-tote", "expected_revision": "1" }),
        &snapshot,
        NOW_MS + 110,
    );
    let reset_out = transaction(&mut db, async |tx| {
        execute(tx, reset_permit, &snapshot, NOW_MS + 110).await
    })
    .await
    .unwrap();
    assert_eq!(extract_untrusted_json(reset_out)["deleted"], true);

    let after_reset = transaction(&mut db, async |tx| {
        load_editorial(tx, STORE, "/products/canvas-tote").await
    })
    .await
    .unwrap();
    assert!(after_reset.is_none());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn disposable_pg_upsert_redirect_rejects_staggered_and_concurrent_cycle_or_chain() {
    let (url, mut db) = connect_isolated("seo_mcp_redirect_toctou").await;
    let registry = Registry::new(seo_tools()).unwrap();
    let mut access = Access::bootstrap(STORE, 1, all_permissions(), 101, TestVerifier(true));
    let session = access
        .sign_in(actor(STORE, 1), NOW_MS, SESSION_EXPIRES_MS)
        .unwrap();
    let snapshot = base_snapshot();

    let confirm_redirect =
        |access: &mut Access<SeoCommand, TestVerifier>, rule_json: &str, now_ms: i64| {
            let args = json!({
                "rule_json": rule_json,
                "expected_revision": "0"
            })
            .to_string();
            let reply = registry
                .call(
                    Staff {
                        access: Some(access),
                        session,
                        now_ms,
                        expires_ms: now_ms + 60_000,
                    },
                    "seo.upsert_redirect",
                    &args,
                    &snapshot,
                    |_| panic!("write must require confirmation"),
                )
                .unwrap();
            let challenge = reply.challenge().expect("expected pending challenge");
            let cmd = prepare_tool("seo.upsert_redirect", &snapshot, &args).unwrap();
            match access
                .confirm(session, now_ms + 1, challenge, &(), Request::Perform(cmd))
                .unwrap()
            {
                Outcome::Permit(permit) => permit,
                _ => panic!("expected Outcome::Permit"),
            }
        };

    // 1. Staggered cycle: both permits prepared against the same empty snapshot.
    let permit_a = confirm_redirect(
        &mut access,
        r#"{"id":201,"pattern":"/old-a","kind":"exact","status":301,"target":"/old-b","priority":0,"enabled":true}"#,
        NOW_MS,
    );
    let permit_b = confirm_redirect(
        &mut access,
        r#"{"id":202,"pattern":"/old-b","kind":"exact","status":301,"target":"/old-a","priority":0,"enabled":true}"#,
        NOW_MS + 10,
    );
    transaction(&mut db, async |tx| {
        execute(tx, permit_a, &snapshot, NOW_MS + 20).await
    })
    .await
    .unwrap();
    let cycle_err = transaction(&mut db, async |tx| {
        execute(tx, permit_b, &snapshot, NOW_MS + 30).await
    })
    .await
    .err()
    .expect("staggered cycle must fail in execute");
    assert!(
        matches!(cycle_err, Error::Conflict),
        "expected Error::Conflict, got {cycle_err:?}"
    );

    // 2. Staggered chain: both permits prepared against the same empty snapshot.
    let permit_c = confirm_redirect(
        &mut access,
        r#"{"id":203,"pattern":"/old-c","kind":"exact","status":301,"target":"/old-d","priority":0,"enabled":true}"#,
        NOW_MS + 40,
    );
    let permit_d = confirm_redirect(
        &mut access,
        r#"{"id":204,"pattern":"/old-d","kind":"exact","status":301,"target":"/products/canvas-tote","priority":0,"enabled":true}"#,
        NOW_MS + 50,
    );
    transaction(&mut db, async |tx| {
        execute(tx, permit_c, &snapshot, NOW_MS + 60).await
    })
    .await
    .unwrap();
    let chain_err = transaction(&mut db, async |tx| {
        execute(tx, permit_d, &snapshot, NOW_MS + 70).await
    })
    .await
    .err()
    .expect("staggered chain must fail in execute");
    assert!(
        matches!(chain_err, Error::Conflict),
        "expected Error::Conflict, got {chain_err:?}"
    );

    // 3. Concurrent cross-connection cycle: serialized by store-scoped advisory lock.
    let race_a = confirm_redirect(
        &mut access,
        r#"{"id":205,"pattern":"/race-a","kind":"exact","status":301,"target":"/race-b","priority":0,"enabled":true}"#,
        NOW_MS + 80,
    );
    let race_b = confirm_redirect(
        &mut access,
        r#"{"id":206,"pattern":"/race-b","kind":"exact","status":301,"target":"/race-a","priority":0,"enabled":true}"#,
        NOW_MS + 90,
    );

    let mut tx1 = db.begin().await.unwrap();
    execute(&mut tx1, race_a, &snapshot, NOW_MS + 100)
        .await
        .unwrap();

    let url_worker = url.clone();
    let snap_worker = snapshot.clone();
    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let mut conn2 = PgConnection::connect(&url_worker).await.unwrap();
            transaction(&mut conn2, async |tx2| {
                execute(tx2, race_b, &snap_worker, NOW_MS + 110).await
            })
            .await
        })
    });

    let mut observer = PgConnection::connect(&url).await.unwrap();
    let mut observed_wait = false;
    for _ in 0..500 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_locks
                 WHERE locktype = 'advisory'
                   AND NOT granted
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
             )",
        )
        .fetch_one(&mut observer)
        .await
        .unwrap();
        if waiting {
            observed_wait = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    tx1.commit().await.unwrap();
    let race_res = worker.join().expect("worker thread must not panic");
    assert!(
        observed_wait,
        "expected second transaction to wait on store-scoped advisory lock"
    );
    let race_err = race_res
        .err()
        .expect("concurrent cycle must fail after advisory lock release");
    assert!(
        matches!(race_err, Error::Conflict),
        "expected Error::Conflict, got {race_err:?}"
    );

    let persisted = transaction(&mut db, async |tx| load_redirects(tx, STORE, true).await)
        .await
        .unwrap();
    let ids: Vec<u64> = persisted.into_iter().map(|r| r.rule.id).collect();
    assert_eq!(ids, vec![201, 203, 205]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn disposable_pg_inspect_social_fields_canonical_match_and_execute_origin_checks() {
    let (_url, mut db) = connect_isolated("seo_mcp_final_fixes").await;
    let mut access = Access::bootstrap(STORE, 1, all_permissions(), 201, TestVerifier(true));
    let session = access
        .sign_in(actor(STORE, 1), NOW_MS, SESSION_EXPIRES_MS)
        .unwrap();

    // 1. seo.inspect surfaces social.og_image when base_page.image is None plus all social fields.
    let mut social_snapshot = base_snapshot();
    social_snapshot.base_page = Some(base_page(
        "/products/canvas-tote",
        "Canvas Tote",
        "Durable everyday cotton canvas tote bag.",
    ));
    social_snapshot.base_options.social = Some(SocialMeta {
        og_title: Some("OG Canvas Tote".to_owned()),
        og_description: Some("OG Tote Description".to_owned()),
        og_image: Some(ImageMeta {
            url: "https://cdn.example/og-tote.webp".to_owned(),
            alt: Some("OG Tote Alt".to_owned()),
            width: Some(1200),
            height: Some(630),
        }),
        twitter_card: Some(TwitterCard::SummaryLargeImage),
        twitter_site: Some("@exampleshop".to_owned()),
        twitter_creator: Some("@designer".to_owned()),
        twitter_title: Some("Twitter Canvas Tote".to_owned()),
        twitter_description: Some("Twitter Tote Description".to_owned()),
        twitter_image: Some(ImageMeta {
            url: "https://cdn.example/tw-tote.webp".to_owned(),
            alt: Some("TW Tote Alt".to_owned()),
            width: Some(1200),
            height: Some(600),
        }),
    });
    let inspect_cmd = prepare_tool(
        "seo.inspect",
        &social_snapshot,
        &json!({ "path": "/products/canvas-tote" }).to_string(),
    )
    .unwrap();
    let inspect_permit = access.authorize(session, NOW_MS, inspect_cmd).unwrap();
    let inspected = transaction(&mut db, async |tx| {
        execute(tx, inspect_permit, &social_snapshot, NOW_MS).await
    })
    .await
    .unwrap();
    let eff = extract_untrusted_json(inspected)["effective"].clone();
    assert_eq!(eff["og_image"], "https://cdn.example/og-tote.webp");
    assert_eq!(eff["og_image_alt"], "OG Tote Alt");
    assert_eq!(eff["twitter_image"], "https://cdn.example/tw-tote.webp");
    assert_eq!(eff["twitter_image_alt"], "TW Tote Alt");
    assert_eq!(eff["twitter_site"], "@exampleshop");
    assert_eq!(eff["twitter_creator"], "@designer");

    // Verify twitter_image fallback: social.twitter_image -> social.og_image -> page.image.
    social_snapshot
        .base_options
        .social
        .as_mut()
        .unwrap()
        .twitter_image = None;
    let inspect_fb_cmd = prepare_tool(
        "seo.inspect",
        &social_snapshot,
        &json!({ "path": "/products/canvas-tote" }).to_string(),
    )
    .unwrap();
    let inspect_fb_permit = access
        .authorize(session, NOW_MS + 1, inspect_fb_cmd)
        .unwrap();
    let inspected_fb = transaction(&mut db, async |tx| {
        execute(tx, inspect_fb_permit, &social_snapshot, NOW_MS + 1).await
    })
    .await
    .unwrap();
    let eff_fb = extract_untrusted_json(inspected_fb)["effective"].clone();
    assert_eq!(eff_fb["twitter_image"], "https://cdn.example/og-tote.webp");
    assert_eq!(eff_fb["twitter_image_alt"], "OG Tote Alt");

    social_snapshot.base_options.social = None;
    social_snapshot.base_page.as_mut().unwrap().image =
        Some("https://cdn.example/page-tote.webp".to_owned());
    let inspect_page_cmd = prepare_tool(
        "seo.inspect",
        &social_snapshot,
        &json!({ "path": "/products/canvas-tote" }).to_string(),
    )
    .unwrap();
    let inspect_page_permit = access
        .authorize(session, NOW_MS + 2, inspect_page_cmd)
        .unwrap();
    let inspected_page = transaction(&mut db, async |tx| {
        execute(tx, inspect_page_permit, &social_snapshot, NOW_MS + 2).await
    })
    .await
    .unwrap();
    let eff_page = extract_untrusted_json(inspected_page)["effective"].clone();
    assert_eq!(eff_page["og_image"], "https://cdn.example/page-tote.webp");
    assert_eq!(eff_page["og_image_alt"], Value::Null);
    assert_eq!(
        eff_page["twitter_image"],
        "https://cdn.example/page-tote.webp"
    );
    assert_eq!(eff_page["twitter_image_alt"], Value::Null);

    // 2. seo.inspect and execute(Preview) reject base_page canonical path mismatch.
    let mut mismatch_snapshot = base_snapshot();
    mismatch_snapshot.base_page = Some(base_page(
        "/products/b",
        "Product B",
        "Description for product B.",
    ));
    let mismatch_inspect = SeoCommand {
        store: STORE,
        action: SeoAction::Inspect {
            canonical_path: "/products/a".to_owned(),
        },
    };
    let mismatch_inspect_permit = access
        .authorize(session, NOW_MS + 3, mismatch_inspect)
        .unwrap();
    let err = transaction(&mut db, async |tx| {
        execute(tx, mismatch_inspect_permit, &mismatch_snapshot, NOW_MS + 3).await
    })
    .await
    .err()
    .expect("mismatched base_page canonical path must fail in seo.inspect");
    assert!(matches!(err, Error::Invalid), "got {err:?}");

    let mismatch_preview = SeoCommand {
        store: STORE,
        action: SeoAction::Preview {
            canonical_path: "/products/a".to_owned(),
            expected_revision: 0,
            candidate: Box::new(EditorialOverride::for_path("/products/a")),
        },
    };
    let mismatch_preview_permit = access
        .authorize(session, NOW_MS + 4, mismatch_preview)
        .unwrap();
    let err = transaction(&mut db, async |tx| {
        execute(tx, mismatch_preview_permit, &mismatch_snapshot, NOW_MS + 4).await
    })
    .await
    .err()
    .expect("mismatched base_page canonical path must fail in execute(Preview)");
    assert!(matches!(err, Error::Invalid), "got {err:?}");

    // 3. execute re-validates snapshot.site_origin and same-origin invariants for
    //    UpsertEditorial and UpsertSiteSettings even when commands bypass prepare.
    let confirm_direct =
        |access: &mut Access<SeoCommand, TestVerifier>, cmd: SeoCommand, now_ms: i64| {
            let ch = access
                .propose(
                    session,
                    now_ms,
                    now_ms + 60_000,
                    Request::Perform(cmd.clone()),
                )
                .unwrap();
            match access
                .confirm(session, now_ms + 1, ch, &(), Request::Perform(cmd))
                .unwrap()
            {
                Outcome::Permit(permit) => permit,
                _ => panic!("expected Permit"),
            }
        };

    let snapshot = base_snapshot();
    let mut evil_editorial_entry = EditorialOverride::for_path("/products/canvas-tote");
    evil_editorial_entry.canonical_url_override =
        Some("https://evil.example/products/canvas-tote".to_owned());
    let evil_editorial_permit = confirm_direct(
        &mut access,
        SeoCommand {
            store: STORE,
            action: SeoAction::UpsertEditorial {
                entry: Box::new(evil_editorial_entry),
                expected_revision: 0,
            },
        },
        NOW_MS + 5,
    );
    let err = transaction(&mut db, async |tx| {
        execute(tx, evil_editorial_permit, &snapshot, NOW_MS + 6).await
    })
    .await
    .err()
    .expect("cross-origin canonical_url_override must fail in execute");
    assert!(matches!(err, Error::Invalid), "got {err:?}");

    let evil_settings = SiteSeoSettings {
        merchant_entity: Some(MerchantEntity {
            kind: MerchantKind::Store,
            name: "Example Shop".to_owned(),
            url: "https://evil.example/".to_owned(),
            logo: None,
            telephone: None,
            email: None,
            address: None,
            same_as: Vec::new(),
            opening_hours: Vec::new(),
            search_action_target: None,
        }),
        ..SiteSeoSettings::default()
    };
    let evil_settings_permit = confirm_direct(
        &mut access,
        SeoCommand {
            store: STORE,
            action: SeoAction::UpsertSiteSettings {
                settings: Box::new(evil_settings),
                expected_revision: 0,
            },
        },
        NOW_MS + 7,
    );
    let err = transaction(&mut db, async |tx| {
        execute(tx, evil_settings_permit, &snapshot, NOW_MS + 8).await
    })
    .await
    .err()
    .expect("cross-origin merchant_entity.url must fail in execute");
    assert!(matches!(err, Error::Invalid), "got {err:?}");

    let mut http_snapshot = snapshot.clone();
    http_snapshot.site_origin = "http://shop.example/".to_owned();
    let ok_editorial_permit = confirm_direct(
        &mut access,
        SeoCommand {
            store: STORE,
            action: SeoAction::UpsertEditorial {
                entry: Box::new(EditorialOverride::for_path("/products/canvas-tote")),
                expected_revision: 0,
            },
        },
        NOW_MS + 9,
    );
    let err = transaction(&mut db, async |tx| {
        execute(tx, ok_editorial_permit, &http_snapshot, NOW_MS + 10).await
    })
    .await
    .err()
    .expect("non-HTTPS site_origin must fail in UpsertEditorial execute");
    assert!(matches!(err, Error::Invalid), "got {err:?}");

    let ok_settings_permit = confirm_direct(
        &mut access,
        SeoCommand {
            store: STORE,
            action: SeoAction::UpsertSiteSettings {
                settings: Box::new(SiteSeoSettings::default()),
                expected_revision: 0,
            },
        },
        NOW_MS + 11,
    );
    let err = transaction(&mut db, async |tx| {
        execute(tx, ok_settings_permit, &http_snapshot, NOW_MS + 12).await
    })
    .await
    .err()
    .expect("non-HTTPS site_origin must fail in UpsertSiteSettings execute");
    assert!(matches!(err, Error::Invalid), "got {err:?}");

    assert!(
        transaction(&mut db, async |tx| {
            load_editorial(tx, STORE, "/products/canvas-tote").await
        })
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        transaction(&mut db, async |tx| load_site_settings(tx, STORE).await)
            .await
            .unwrap()
            .is_none()
    );
}
