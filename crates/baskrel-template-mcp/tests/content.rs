use baskrel_access::{Access, Actor, Challenge, Outcome, Profile, Request, Session, Verifier};
use baskrel_mcp::{Error, Staff};
use baskrel_previews::{LIFETIME, Vault};
use baskrel_template_mcp::content::{
    PageBlockContent, ScheduleWindow, ScheduledNoticeContent, record_notice, record_page_block,
    render_notice_preview, render_page_block_preview,
};
use baskrel_template_mcp::{Command, Grant, Identity, Kind, Record};
use serde_json::json;

struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        c == *p
    }
}

fn setup(grants: Vec<Grant>, epoch: u128) -> (Access<Command, Device>, Session) {
    let mut a = Access::bootstrap(1, 1, grants, epoch, Device);
    let s = a
        .sign_in(
            Actor {
                store: 1,
                person: 1,
                client: 3,
                profile: Profile::Admin,
            },
            1,
            10_000,
        )
        .unwrap();
    (a, s)
}

fn staff(a: &mut Access<Command, Device>, s: Session, now_ms: i64) -> Staff<'_, Command, Device> {
    Staff {
        access: Some(a),
        session: s,
        now_ms,
        expires_ms: now_ms + 100,
    }
}

fn page_block_record(store: u64, key: &str, rev: u64) -> Record {
    record_page_block(
        Identity {
            store,
            id: 11,
            kind: Kind::PageBlock,
            key: key.into(),
            revision: rev,
        },
        &PageBlockContent {
            slot: "home.hero".into(),
            heading: Some("Welcome".into()),
            body_text: "Fresh goods".into(),
            cta_label: Some("Shop".into()),
            cta_href: Some("/shop".into()),
            enabled: true,
        },
        json!([
            "slot",
            "heading",
            "body_text",
            "cta_label",
            "cta_href",
            "enabled"
        ]),
    )
    .unwrap()
}

fn notice_record(store: u64, kind: Kind, key: &str, rev: u64) -> Record {
    record_notice(
        Identity {
            store,
            id: 12,
            kind,
            key: key.into(),
            revision: rev,
        },
        &ScheduledNoticeContent {
            title: "Spring Promo".into(),
            body_text: "Free shipping".into(),
            cta_label: Some("See offers".into()),
            cta_href: Some("https://shop.example.com/promo?a=1&b=2".into()),
            placement: "top".into(),
            dismissible: true,
            priority: 10,
            window: ScheduleWindow {
                start_at_ms: 1_000,
                end_at_ms: 2_000,
            },
            enabled: true,
        },
        json!([
            "title",
            "body_text",
            "cta_label",
            "cta_href",
            "placement",
            "dismissible",
            "priority",
            "window",
            "enabled"
        ]),
    )
    .unwrap()
}

fn args(key: &str, revision: u64, patch: &str) -> String {
    json!({"key": key, "revision": revision.to_string(), "patch": patch}).to_string()
}

#[test]
fn page_block_and_scheduled_notice_enforce_grants_validation_and_escaped_previews() {
    // 1. Separate grants per kind; no cross-access between PageBlock, Banner, Popup, Email, Invoice, Receipt.
    let block = page_block_record(1, "hero", 1);
    let banner = notice_record(1, Kind::Banner, "spring-banner", 1);
    let popup = notice_record(1, Kind::Popup, "spring-popup", 1);
    let mut vault = Vault::default();

    let (mut other_access, other_session) = setup(
        vec![
            Grant::Inspect(Kind::Email),
            Grant::Publish(Kind::Email),
            Grant::Inspect(Kind::Invoice),
            Grant::Publish(Kind::Invoice),
            Grant::Inspect(Kind::Receipt),
            Grant::Publish(Kind::Receipt),
        ],
        1,
    );
    for (rec, key) in [
        (&block, "hero"),
        (&banner, "spring-banner"),
        (&popup, "spring-popup"),
    ] {
        assert!(
            rec.call(
                staff(&mut other_access, other_session, 100),
                "templates.preview",
                &args(key, 1, "{}"),
                &mut vault,
            )
            .is_err()
        );
    }

    // Banner grant cannot read/publish PageBlock or Popup (and vice versa).
    let (mut banner_only, banner_session) = setup(
        vec![Grant::Inspect(Kind::Banner), Grant::Publish(Kind::Banner)],
        2,
    );
    assert!(
        banner
            .call(
                staff(&mut banner_only, banner_session, 100),
                "templates.preview",
                &args("spring-banner", 1, "{}"),
                &mut vault,
            )
            .is_ok()
    );
    assert!(
        popup
            .call(
                staff(&mut banner_only, banner_session, 100),
                "templates.preview",
                &args("spring-popup", 1, "{}"),
                &mut vault,
            )
            .is_err()
    );
    assert!(
        block
            .call(
                staff(&mut banner_only, banner_session, 100),
                "templates.preview",
                &args("hero", 1, "{}"),
                &mut vault,
            )
            .is_err()
    );

    // Inspect-only grant cannot publish.
    let (mut block_read, block_read_session) = setup(vec![Grant::Inspect(Kind::PageBlock)], 3);
    assert!(matches!(
        block.call(
            staff(&mut block_read, block_read_session, 100),
            "templates.publish",
            &args("hero", 1, r#"{"enabled":false}"#),
            &mut vault,
        ),
        Err(Error::UnknownTool)
    ));

    // Wrong store rejected even with matching grants.
    let (mut popup_access, popup_session) = setup(
        vec![Grant::Inspect(Kind::Popup), Grant::Publish(Kind::Popup)],
        4,
    );
    assert!(
        notice_record(2, Kind::Popup, "spring-popup", 1)
            .call(
                staff(&mut popup_access, popup_session, 100),
                "templates.preview",
                &args("spring-popup", 1, "{}"),
                &mut vault,
            )
            .is_err()
    );

    // Kind mismatch on constructors / renderers.
    assert!(
        record_page_block(
            Identity {
                store: 1,
                id: 1,
                kind: Kind::Banner,
                key: "x".into(),
                revision: 1,
            },
            &PageBlockContent {
                slot: "home".into(),
                heading: None,
                body_text: "Body".into(),
                cta_label: None,
                cta_href: None,
                enabled: true,
            },
            json!([]),
        )
        .is_err()
    );
    let sample_notice = ScheduledNoticeContent {
        title: "Sale".into(),
        body_text: "Now".into(),
        cta_label: None,
        cta_href: None,
        placement: "top".into(),
        dismissible: true,
        priority: 1,
        window: ScheduleWindow {
            start_at_ms: 10,
            end_at_ms: 20,
        },
        enabled: true,
    };
    assert!(render_notice_preview(Kind::PageBlock, &sample_notice).is_err());
    assert!(render_notice_preview(Kind::Email, &sample_notice).is_err());
    assert!(
        record_notice(
            Identity {
                store: 1,
                id: 1,
                kind: Kind::PageBlock,
                key: "x".into(),
                revision: 1,
            },
            &sample_notice,
            json!([]),
        )
        .is_err()
    );

    // 2. Patch rejects duplicate keys and unknown fields (top-level and nested window).
    for bad_patch in [
        r#"{"enabled":true,"enabled":false}"#,
        r#"{"unknown_field":1}"#,
        r#"{"window":{"start_at_ms":10,"start_at_ms":20,"end_at_ms":30}}"#,
        r#"{"window":{"start_at_ms":10,"end_at_ms":30,"extra":true}}"#,
    ] {
        assert!(
            popup.draft(bad_patch).is_err(),
            "expected error for {bad_patch}"
        );
    }
    assert!(block.draft(r#"{"slot":"a","slot":"b"}"#).is_err());
    assert!(block.draft(r#"{"surprise":"nope"}"#).is_err());

    // 3. Invalid cta_href values rejected on both page blocks and notices; safe ones accepted.
    for bad_href in [
        "",
        "javascript:alert(1)",
        "//evil.example",
        "/\\evil.example",
        "http://insecure.example",
        "http://insecure.example/sale",
        "https://example.com/\r\nSet-Cookie: a=1",
        "/promo\nLocation: https://evil.example",
        "https://user:pass@example.com/sale",
        "https://example.com/sale#frag",
        "https://example.com/a b",
        "/a b",
        "relative/path",
        "data:text/html,<script>alert(1)</script>",
    ] {
        let patch = json!({"cta_href": bad_href}).to_string();
        assert!(
            block.draft(&patch).is_err(),
            "page block should reject cta_href={bad_href:?}"
        );
        assert!(
            popup.draft(&patch).is_err(),
            "notice should reject cta_href={bad_href:?}"
        );
    }
    for good_href in [
        "/sale",
        "/collections/new?sort=price",
        "https://shop.example.com/promo?a=1&b=2",
    ] {
        let patch = json!({"cta_href": good_href}).to_string();
        assert!(
            block.draft(&patch).is_ok(),
            "page block should accept cta_href={good_href:?}"
        );
        assert!(
            popup.draft(&patch).is_ok(),
            "notice should accept cta_href={good_href:?}"
        );
    }

    // 4. ScheduleWindow validation and half-open [start_at_ms, end_at_ms) boundaries.
    for bad_window in [
        ScheduleWindow {
            start_at_ms: 100,
            end_at_ms: 100,
        },
        ScheduleWindow {
            start_at_ms: 200,
            end_at_ms: 100,
        },
        ScheduleWindow {
            start_at_ms: -1,
            end_at_ms: 100,
        },
        ScheduleWindow {
            start_at_ms: -10,
            end_at_ms: -1,
        },
    ] {
        assert!(bad_window.validate().is_err());
        assert!(!bad_window.is_active(0));
        assert!(
            popup
                .draft(&json!({"window": bad_window}).to_string())
                .is_err()
        );
    }
    let window = ScheduleWindow {
        start_at_ms: 100,
        end_at_ms: 200,
    };
    window.validate().unwrap();
    assert!(!window.is_active(99));
    assert!(window.is_active(100));
    assert!(window.is_active(199));
    assert!(!window.is_active(200));

    // 5. Empty required or optional text fields rejected.
    for bad_block in [
        r#"{"slot":""}"#,
        r#"{"slot":"   "}"#,
        r#"{"body_text":""}"#,
        r#"{"body_text":" \t "}"#,
        r#"{"heading":""}"#,
        r#"{"cta_label":"   "}"#,
    ] {
        assert!(
            block.draft(bad_block).is_err(),
            "block should reject {bad_block}"
        );
    }
    for bad_notice in [
        r#"{"title":""}"#,
        r#"{"title":"  "}"#,
        r#"{"body_text":""}"#,
        r#"{"placement":""}"#,
        r#"{"placement":" \n "}"#,
        r#"{"cta_label":""}"#,
    ] {
        assert!(
            popup.draft(bad_notice).is_err(),
            "notice should reject {bad_notice}"
        );
    }

    // 6. XSS escaping in previews and zero raw body leakage in MCP tool output.
    let xss = r#"<script>alert("x"&'y')</script>"#;
    let xss_block = PageBlockContent {
        slot: "home.hero".into(),
        heading: Some(format!("Head {xss}")),
        body_text: format!("Body {xss}"),
        cta_label: Some(format!("Click {xss}")),
        cta_href: Some("/promo?a=1&b=2".into()),
        enabled: true,
    };
    let doc = render_page_block_preview(&xss_block).unwrap();
    assert_eq!(doc.content_type(), "text/html; charset=utf-8");
    let html = std::str::from_utf8(doc.bytes()).unwrap();
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;&amp;&#x27;y&#x27;)&lt;/script&gt;"));
    assert!(html.contains("href=\"/promo?a=1&amp;b=2\""));

    let (mut block_access, block_session) = setup(
        vec![
            Grant::Inspect(Kind::PageBlock),
            Grant::Publish(Kind::PageBlock),
        ],
        5,
    );
    let block_patch = json!({
        "heading": format!("H {xss}"),
        "body_text": format!("B {xss}"),
        "cta_label": format!("L {xss}"),
    })
    .to_string();
    let reply = block
        .call(
            staff(&mut block_access, block_session, 500),
            "templates.preview",
            &args("hero", 1, &block_patch),
            &mut vault,
        )
        .unwrap();
    let block_preview_path = reply.result()["structuredContent"]["preview_path"]["text"]
        .as_str()
        .unwrap();
    assert!(!reply.result().to_string().contains("<script>"));
    assert!(!reply.result().to_string().contains("alert("));
    let stored = vault.read(block_session, 500, block_preview_path).unwrap();
    let stored_html = std::str::from_utf8(stored.bytes()).unwrap();
    assert!(!stored_html.contains("<script>"));
    assert!(stored_html.contains("&lt;script&gt;"));

    // Preview requires matching session and live timestamp.
    assert_ne!(popup_session, block_session);
    assert!(vault.read(popup_session, 500, block_preview_path).is_none());
    assert!(vault.read(block_session, 499, block_preview_path).is_none());
    assert!(
        vault
            .read(
                block_session,
                500 + LIFETIME.as_millis() as i64,
                block_preview_path,
            )
            .is_none()
    );

    // Same escaping and non-leakage check for ScheduledNoticeContent via MCP preview.
    let notice_patch = json!({
        "title": format!("T {xss}"),
        "body_text": format!("N {xss}"),
        "cta_label": format!("C {xss}"),
    })
    .to_string();
    let reply = popup
        .call(
            staff(&mut popup_access, popup_session, 700),
            "templates.preview",
            &args("spring-popup", 1, &notice_patch),
            &mut vault,
        )
        .unwrap();
    let notice_path = reply.result()["structuredContent"]["preview_path"]["text"]
        .as_str()
        .unwrap();
    assert!(!reply.result().to_string().contains("<script>"));
    assert!(!reply.result().to_string().contains("alert("));
    let notice_html =
        std::str::from_utf8(vault.read(popup_session, 700, notice_path).unwrap().bytes()).unwrap();
    assert!(!notice_html.contains("<script>"));
    assert!(
        notice_html.contains("&lt;script&gt;alert(&quot;x&quot;&amp;&#x27;y&#x27;)&lt;/script&gt;")
    );

    // Publish confirmation flow binds identity and layout.
    let pub_patch = r#"{"enabled":false,"title":"Paused"}"#;
    let challenge = popup
        .call(
            staff(&mut popup_access, popup_session, 710),
            "templates.publish",
            &args("spring-popup", 1, pub_patch),
            &mut vault,
        )
        .unwrap()
        .challenge()
        .unwrap();
    let cmd = popup.publication(pub_patch).unwrap();
    let Outcome::Permit(permit) = popup_access
        .confirm(
            popup_session,
            711,
            challenge,
            &challenge,
            Request::Perform(cmd),
        )
        .unwrap()
    else {
        panic!("expected permit")
    };
    let (actor, identity, layout) = popup.approved(permit).unwrap().into_parts();
    assert_eq!(actor.person, 1);
    assert_eq!(&identity, popup.identity());
    assert_eq!(layout["title"], "Paused");
    assert_eq!(layout["enabled"], false);
}
