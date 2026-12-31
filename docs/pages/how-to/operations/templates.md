# Publish a page block or schedule a banner

Use this integration when editors need to change storefront content without editing source files. For the starter store’s HTML and CSS, follow [Edit the theme](../theme.md). Dynamic publication requires the store to connect `baskrel-template-mcp`, template persistence and the storefront’s own rendering code.

## Ask your assistant

This needs [staff tools](staff-mcp.md). Your application must register the template tools from `baskrel-template-mcp` for banners and page blocks, and connect them to your stored content. The starter has neither.

```text
Show me the current spring-banner and which fields I can change.
```

```text
Preview spring-banner with the title "Spring pickup hours" and the body "Collect from 9 to 5 this week."
```

```text
Prepare the spring-banner title change to "Spring pickup hours" for my review. Do not publish until I confirm.
```

## Define the editable content

Run `baskrel_templates_postgres::migrate`. Choose a stable key per store and kind. For a home page block called `hero`, reserve the slot `home.hero` in your page layout. Set the heading, body text, optional action label and link, and enabled state in `PageBlockContent`. Use `record_page_block` to build the editor record. Keep the slot and allowed fields under host control.

For a temporary notice, use `record_notice` with `Kind::Banner` or `Kind::Popup` and `ScheduledNoticeContent`. Set a placement that the storefront recognizes, a title, body, dismissibility, priority and a `ScheduleWindow`. Give an action both a label and a validated URL, such as `/offers`. Check that the destination exists and is appropriate for the store.

## Preview a change

Register the editor for the intended kind. An editor with `Inspect(Banner)` can preview banners. Publishing also requires `Publish(Banner)`. A popup has separate permissions.

Read the current revision with `templates.get`. For a banner at revision 1, send this argument object to `templates.preview`. The revision and JSON patch travel as strings.

```json
{
  "key": "spring-banner",
  "revision": "1",
  "patch": "{\"title\":\"Spring pickup hours\"}"
}
```

Open the [private preview](previews.md). Check the heading, placement, target and escaped text. With both inspection and publication grants for the same kind, send the reviewed edit to `templates.publish`. Legacy publication requires independent confirmation. At adoption this carries over as Passkey. On a [policy gateway](staff-mcp.md#choose-the-approval-for-an-action) check the current tier first. Routine publication applies immediately. A changed revision requires loading the latest content and reviewing a new draft.

## Try a change in code

`Record::draft` applies a patch and renders the preview without saving. Add path dependencies on `baskrel-template-mcp` and add `serde_json`.

```rust
use baskrel_template_mcp::content::{ScheduleWindow, ScheduledNoticeContent, record_notice};
use baskrel_template_mcp::{Identity, Kind};
use serde_json::json;

fn main() {
    let identity = Identity {
        store: 1,
        id: 21,
        kind: Kind::Banner,
        key: "spring-banner".into(),
        revision: 1,
    };
    let current = ScheduledNoticeContent {
        title: "Pickup hours".into(),
        body_text: "Collect orders from 9 to 5.".into(),
        cta_label: None,
        cta_href: None,
        placement: "header".into(),
        dismissible: true,
        priority: 10,
        window: ScheduleWindow {
            start_at_ms: 1_000,
            end_at_ms: 2_000,
        },
        enabled: true,
    };
    let record = record_notice(identity, &current, json!({"title": "Short heading"}))
        .expect("valid notice");
    let (next, preview) = record
        .draft(r#"{"title":"Spring pickup hours"}"#)
        .expect("valid change");
    println!("{}", next["title"]);
    println!("{}", preview.content_type());
    println!("{}", record.draft(r#"{"colour":"red"}"#).is_err());
}
```

```text
"Spring pickup hours"
text/html; charset=utf-8
true
```

The unknown field `colour` is refused.

## Activate and retire the notice

Commit the approved notice with `append_scheduled` under the expected revision. Derive `ContentSchedule` from the same approved values. For an ordinary block use `append` and read it with `load_page_block`. The host decides where enabled blocks appear.

Use `load_active` separately for banners and popups with trusted server time. A window from 09:00 to 12:00 includes 09:00 and excludes 12:00. Results sort by ascending priority, then start time and key.

**Only the latest revision of each key participates.** Publishing tomorrow’s notice under today’s key can remove today’s notice immediately. Use different keys if both must remain scheduled. To withdraw a notice, publish a disabled revision. Check that an older version stays hidden.

```sh
cargo +stable test --locked -p baskrel-template-mcp --test content
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-templates-postgres --test schedules
```

[Scheduled publication rules](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-templates-postgres/src/schedule.rs)
