use super::*;

fn table(kind: Kind, label: &str, values: Vec<Cell>, total: Cell) -> Table {
    Table {
        columns: vec![Column {
            key: "fact".into(),
            label: label.into(),
            kind,
        }],
        rows: values.into_iter().map(|v| vec![v]).collect(),
        totals: vec![total],
    }
}

#[test]
fn preview_escapes_all_slots_including_language_and_column_names() {
    let attack = "</title><script>1</script>&";
    let rows = table(
        Kind::Text,
        attack,
        vec![Cell::Text(attack.into())],
        Cell::Empty,
    );
    let numbers = table(Kind::Integer, "n", vec![Cell::Number(1)], Cell::Number(1));
    let page = html(
        "x\" onload=\"1",
        attack,
        attack,
        attack,
        &[(attack, &rows), ("n", &numbers)],
    );
    assert!(!page.contains("<script>"));
    assert!(!page.contains("\" onload=\""));
    assert!(page.contains("&lt;/title&gt;&lt;script&gt;1&lt;/script&gt;&amp;"));
}

#[test]
fn exact_negative_minor_units_and_numeric_first_total_survive_preview() {
    let mut value = table(
        Kind::Cents,
        "Amount",
        vec![Cell::Number(i64::MIN)],
        Cell::Number(-1),
    );
    value.columns.push(Column {
        key: "rate".into(),
        label: "Rate".into(),
        kind: Kind::BasisPoints,
    });
    value.rows[0].push(Cell::Number(125));
    value.totals.push(Cell::Empty);
    let page = html("en", "Report", "", "Total", &[("Lines", &value)]);
    for amount in ["-92233720368547758.08", "1.25%", "-0.01"] {
        assert!(page.contains(amount));
    }
    // Raw exports must not introduce a synthetic total as a second fact.
    assert_eq!(
        csv(&value),
        "\"Amount\",\"Rate\"\r\n-92233720368547758.08,1.25%\r\n"
    );
}

#[test]
fn csv_protects_headers_and_text_without_altering_negative_numeric_values() {
    let mut t = table(
        Kind::Text,
        "=1",
        vec![
            Cell::Text("a,\r\n\"q\"".into()),
            Cell::Text("\u{feff} @SUM()".into()),
        ],
        Cell::Empty,
    );
    t.columns.push(Column {
        key: "change".into(),
        label: "Δ".into(),
        kind: Kind::Integer,
    });
    t.rows[0].push(Cell::Number(-2));
    t.rows[1].push(Cell::Empty);
    t.totals.push(Cell::Number(-2));
    assert_eq!(
        csv(&t),
        "\"'=1\",\"Δ\"\r\n\"a,\r\n\"\"q\"\"\",-2\r\n\"'\u{feff} @SUM()\",\r\n"
    );
    for attack in [
        "+1", "-2", " \t=3", "\r4", "\n5", "＝6", "＋7", "－8", "＠9",
    ] {
        let t = table(
            Kind::Text,
            "a",
            vec![Cell::Text(attack.into())],
            Cell::Empty,
        );
        assert_eq!(csv(&t), format!("\"a\"\r\n\"'{attack}\"\r\n"));
    }
}
