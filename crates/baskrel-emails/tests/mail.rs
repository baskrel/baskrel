use baskrel_emails::*;
fn event() -> Definition {
    Definition {
        key: "welcome",
        template: Template {
            enabled: true,
            subject: "Bienvenue {{name}}".into(),
            preheader: "Votre compte".into(),
            heading: "Bonjour".into(),
            paragraphs: vec!["Bonjour {{name}}".into()],
            action_label: Some("Ouvrir".into()),
            footer: "Boutique".into(),
            accent: [1, 2, 3],
        },
        sample: [("name".into(), "<Éva & {{private}}>".into())].into(),
        action_url: Some("https://example.invalid/open".into()),
        opt_in_label: Some("Unsubscribe"),
        unsubscribe_url: Some("https://example.invalid/stop".into()),
    }
}
#[test]
fn event_fields_are_literal_and_links_are_trusted() {
    let mut e = event();
    let m = preview(&e, &e.template).unwrap();
    assert_eq!(
        escape(&m.paragraphs[0]),
        "Bonjour &lt;Éva &amp; {{private}}&gt;"
    );
    assert!(m.text.contains(e.unsubscribe_url.as_ref().unwrap()));
    assert!(m.text.contains(e.action_url.as_ref().unwrap()));
    for bad in [
        "{{other}}",
        "{{name",
        "x}}",
        "{{{{name}}}}",
        "{{name | raw}}",
        "{{ name }}",
        "a\r\nBcc: x",
    ] {
        e.template.subject = bad.into();
        assert!(preview(&e, &e.template).is_err());
    }
    e.template.subject = "{{name}}".into();
    e.sample.insert("name".into(), "X\nCc: y".into());
    assert!(preview(&e, &e.template).is_err());
    e.sample.insert("name".into(), "X".into());
    e.action_url = Some("javascript:alert(1)".into());
    assert!(preview(&e, &e.template).is_err());
}
#[test]
fn preview_is_independent_of_delivery_and_requires_event_values() {
    let mut e = event();
    let mut t = e.template.clone();
    t.enabled = false;
    assert!(preview(&e, &t).is_ok());
    assert!(prepare(&e, &t, &e.sample, false).unwrap().is_none());
    t.enabled = true;
    assert!(prepare(&e, &t, &e.sample, false).unwrap().is_none());
    assert!(prepare(&e, &t, &e.sample, true).unwrap().is_some());
    e.unsubscribe_url = None;
    assert!(prepare(&e, &t, &e.sample, true).is_err());
    e.opt_in_label = None;
    assert!(prepare(&e, &t, &Default::default(), true).is_err());
    assert!(prepare(&e, &t, &e.sample, false).unwrap().is_some());
}
