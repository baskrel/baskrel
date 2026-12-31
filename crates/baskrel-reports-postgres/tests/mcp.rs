#![cfg(feature = "mcp")]

use baskrel_access::{Access, Actor, Challenge, Operation, Profile, Verifier};
use baskrel_mcp::{Error, Staff};
use baskrel_reports::{Cell, Column, Definition, Fact, Kind, Schema, digest::DigestPeriod};
use baskrel_reports_postgres::{
    Scope, append, load,
    mcp::{
        Dataset, ReportCommand, ReportFact,
        ReportPermission::{self, *},
        ReportScope, ReportSnapshot, registry, run_scoped,
    },
    migrate,
};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};

const STORE: u64 = 205;
const START: i64 = 1_735_707_600_000; // 2025-01-01 00:00 in Toronto
const END: i64 = START + 86_400_000;

struct NoProof;
impl Verifier for NoProof {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

fn sales() -> Definition {
    serde_json::from_value(json!({
        "dataset":"sales", "columns":["region","net"], "group_by":["region"],
        "filters":{"channel":["pickup"]}, "sort":{"key":"region"},
        "calculations":[{"key":"net","op":"difference","left":"gross","right":"discount"}]
    }))
    .unwrap()
}

fn dataset() -> Dataset {
    Dataset {
        schema: Schema::new(
            "sales",
            vec![
                Column::new("region", "Region", Kind::Text),
                Column::new("channel", "Channel", Kind::Text),
                Column::new("gross", "Gross", Kind::Cents),
                Column::new("discount", "Discount", Kind::Cents),
                Column::new("internal_notes", "Notes", Kind::Text),
                Column::new("payment_history", "History", Kind::Text),
            ],
        )
        .unwrap(),
        fields: [
            "region",
            "channel",
            "gross",
            "discount",
            "internal_notes",
            "payment_history",
        ]
        .map(String::from)
        .into(),
        records: ["a", "b", "early", "late", "foreign", "usd"]
            .map(String::from)
            .into(),
    }
}

fn sales_rows() -> Vec<ReportFact> {
    [
        ("a", START, 2200, STORE, *b"CAD"),
        ("b", END - 1, 2500, STORE, *b"CAD"),
        ("early", START - 1, 500, STORE, *b"CAD"),
        ("late", END, 500, STORE, *b"CAD"),
        ("foreign", START, 500, STORE + 1, *b"CAD"),
        ("usd", START, 500, STORE, *b"USD"),
        ("unassigned", START, 500, STORE, *b"CAD"),
    ]
    .into_iter()
    .map(|(id, at_ms, gross, store, currency)| ReportFact {
        store,
        at_ms,
        currency,
        fact: Fact {
            id: id.into(),
            cells: vec![
                Cell::Text("East".into()),
                Cell::Text("pickup".into()),
                Cell::Number(gross),
                Cell::Number(100),
                Cell::Text("private".into()),
                Cell::Text("private".into()),
            ],
        },
    })
    .collect()
}

struct Reader {
    grants: BTreeSet<ReportPermission>,
    datasets: BTreeMap<String, Dataset>,
    loads: usize,
    adjustment: i64,
    last: Option<ReportSnapshot>,
}

impl Reader {
    fn new() -> Self {
        Self {
            grants: [ReadSource, ListReports, SaveReport, RunReport, ExportCsv].into(),
            datasets: BTreeMap::from([("sales".into(), dataset())]),
            loads: 0,
            adjustment: 0,
            last: None,
        }
    }

    async fn call(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        name: &str,
        args: Value,
    ) -> Result<Value, Error> {
        let actor = Actor {
            store: STORE,
            person: 7,
            client: 8,
            profile: Profile::Admin,
        };
        let mut access =
            Access::<ReportCommand, _>::bootstrap(STORE, 7, self.grants.clone(), 9, NoProof);
        let session = access.sign_in(actor, 0, 1000).unwrap();
        let registry = registry()?;
        let call = registry.begin(
            Staff {
                access: Some(&mut access),
                session,
                now_ms: 1,
                expires_ms: 100,
            },
            name,
            &args.to_string(),
        )?;
        let scope = ReportScope {
            actor,
            grants: &self.grants,
            datasets: &self.datasets,
            keys: &["daily", "foreign", "other"].map(String::from).into(),
            periods: &BTreeMap::from([(
                "yesterday".into(),
                DigestPeriod::daily(2025, 1, 1, "America/Toronto", START, END).unwrap(),
            )]),
            currency: *b"CAD",
            binding_key: &[8; 32],
        };
        let snapshot =
            ReportSnapshot::load(tx, &scope, name, call.arguments(), async |_, query| {
                self.loads += 1;
                assert_eq!(query.dataset, "sales");
                assert!(
                    !query.fields.contains("internal_notes")
                        && !query.fields.contains("payment_history")
                );
                assert!(query.records.contains("a") && !query.records.contains("unassigned"));
                let mut sales = sales_rows();
                sales[0].fact.cells[2] = Cell::Number(2200 + self.adjustment);
                Ok(sales)
            })
            .await?;
        let reply = call
            .complete_async(1, &snapshot, async |permit| {
                let (_, command) = permit.into_parts();
                assert!(!command.in_scope(
                    Actor {
                        store: STORE + 1,
                        ..actor
                    },
                    &self.grants
                ));
                assert_eq!(command.binding(), snapshot.command().binding());
                snapshot.apply(tx, command).await
            })
            .await?;
        self.last = Some(snapshot);
        let data = &reply.result()["structuredContent"];
        assert_eq!(reply.result()["content"][0]["text"], data.to_string());
        Ok(data.clone())
    }
}

fn run(key: &str) -> Value {
    json!({"key":key, "revision":"1","period":"yesterday","offset":"0","limit":50})
}

fn save(preview: bool) -> Value {
    json!({"key":"daily","expected_revision":"1", "definition_json":serde_json::to_string(&sales()).unwrap(),
        "preview":preview, "request_key":if preview {""} else {"publish-2"}})
}

async fn connection() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn hidden_calculation_blocks_report_and_csv() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    for (store, key) in [
        (STORE, "daily"),
        (STORE + 1, "foreign"),
        (STORE, "unassigned"),
    ] {
        append(&mut tx, Scope { store, key }, 0, 7, &sales(), |_| true)
            .await
            .unwrap();
    }
    let mut reader = Reader::new();
    reader.grants.remove(&ReadSource);
    assert_eq!(
        reader.call(&mut tx, "reports.run", run("daily")).await,
        Err(Error::UnknownTool)
    );
    reader.grants.insert(ReadSource);
    reader.grants.remove(&ExportCsv);
    assert_eq!(
        reader
            .call(&mut tx, "reports.export_csv", run("daily"))
            .await,
        Err(Error::UnknownTool)
    );
    reader.grants.insert(ExportCsv);
    for key in ["foreign", "unassigned"] {
        assert_eq!(
            reader.call(&mut tx, "reports.run", run(key)).await,
            Err(Error::Unavailable)
        );
    }
    let rows = reader
        .call(&mut tx, "reports.run", run("daily"))
        .await
        .unwrap();
    let table: Value = serde_json::from_str(rows["table_json"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(table["rows"], json!([["East", "4500"]]));
    assert_eq!(table["totals"][1], "4500");
    assert_eq!(rows["currency"]["text"], "CAD");
    let csv = reader
        .call(&mut tx, "reports.export_csv", run("daily"))
        .await
        .unwrap();
    assert_eq!(
        csv["csv"]["text"],
        "\"Region\",\"net\"\r\n\"East\",45.00\r\n"
    );
    assert_eq!(reader.loads, 2);

    let before = reader.last.take().unwrap();
    reader.adjustment = 1;
    reader
        .call(&mut tx, "reports.export_csv", run("daily"))
        .await
        .unwrap();
    let reviewed = reader.last.take().unwrap();
    assert!(matches!(
        reviewed.preview(before.command()),
        Err(Error::Unavailable)
    ));
    reader
        .datasets
        .get_mut("sales")
        .unwrap()
        .records
        .remove("b");
    reader
        .call(&mut tx, "reports.export_csv", run("daily"))
        .await
        .unwrap();
    let current = reader.last.take().unwrap();
    assert!(matches!(
        current.preview(reviewed.command()),
        Err(Error::Unavailable)
    ));

    reader.loads = 0;
    for hidden in ["discount", "region", "channel"] {
        reader
            .datasets
            .get_mut("sales")
            .unwrap()
            .fields
            .remove(hidden);
        for (name, args) in [
            ("reports.save", save(true)),
            ("reports.run", run("daily")),
            ("reports.export_csv", run("daily")),
        ] {
            assert_eq!(
                reader.call(&mut tx, name, args).await,
                Err(Error::Unavailable)
            );
        }
        reader
            .datasets
            .get_mut("sales")
            .unwrap()
            .fields
            .insert(hidden.to_owned());
    }
    reader.datasets.get_mut("sales").unwrap().records.clear();
    let empty = reader
        .call(&mut tx, "reports.run", run("daily"))
        .await
        .unwrap();
    let table: Value = serde_json::from_str(empty["table_json"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(table["rows"], json!([]));
    assert_eq!(reader.loads, 0);
}

#[test]
fn indirect_or_private_sources_never_load_facts() {
    let dataset = dataset();
    let mut definition = sales();
    for name in ["internal_notes", "payment_history"] {
        definition
            .filters
            .insert(name.into(), vec!["secret".into()]);
        assert!(
            run_scoped(&dataset.schema, &definition, &dataset.fields, || panic!(
                "private filter"
            ))
            .is_err()
        );
        definition.filters.remove(name);
    }
    definition.sort.as_mut().unwrap().key = "gross".into();
    assert!(
        run_scoped(&dataset.schema, &definition, &dataset.fields, || panic!(
            "hidden sort"
        ))
        .is_err()
    );
    let table = run_scoped(&dataset.schema, &sales(), &dataset.fields, || {
        vec![sales_rows().remove(0).fact]
    })
    .unwrap();
    assert_eq!(table.totals[1], Cell::Number(2100));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_reviewed_revisions_publish_and_list_under_current_scope() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    let mut reader = Reader::new();
    let scope = Scope {
        store: STORE,
        key: "daily",
    };
    let mut create = save(true);
    create["expected_revision"] = json!("");
    let preview = reader
        .call(&mut tx, "reports.save", create.clone())
        .await
        .unwrap();
    assert_eq!(preview["revision"]["text"], "1");
    assert!(
        load::<Definition>(&mut tx, scope, None)
            .await
            .unwrap()
            .is_none()
    );
    create["preview"] = json!(false);
    assert_eq!(
        reader.call(&mut tx, "reports.save", create.clone()).await,
        Err(Error::InvalidArguments)
    );
    create["request_key"] = json!("publish-1");
    for raw in [
        r#"{"dataset":"sales","columns":["gross"],"filters":{"region":["test"],"region":["East"]}}"#,
        r#"{"dataset":"sales","columns":["gross"],"labels":{"gross":"a","gross":"b"}}"#,
        r#"{"dataset":"sales","columns":["gross"],"unknown":true}"#,
        r#"{"dataset":"sales","columns":["gross"],"sort":["gross",true]}"#,
    ] {
        let mut invalid = create.clone();
        invalid["definition_json"] = json!(raw);
        assert_eq!(
            reader.call(&mut tx, "reports.save", invalid).await,
            Err(Error::InvalidArguments)
        );
    }
    reader
        .call(&mut tx, "reports.save", create.clone())
        .await
        .unwrap();
    assert_eq!(
        reader.call(&mut tx, "reports.save", create).await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        load::<Definition>(&mut tx, scope, None)
            .await
            .unwrap()
            .unwrap()
            .definition,
        sales()
    );
    let mut edit = save(false);
    let unsorted: Definition =
        serde_json::from_value(json!({"dataset":"sales","columns":["gross"]})).unwrap();
    edit["definition_json"] = json!(serde_json::to_string(&unsorted).unwrap());
    let saved = reader.call(&mut tx, "reports.save", edit).await.unwrap();
    assert_eq!(saved["revision"]["text"], "2");
    assert_eq!(
        reader.call(&mut tx, "reports.run", run("daily")).await,
        Err(Error::Unavailable)
    );
    for key in ["foreign", "other"] {
        append(&mut tx, Scope { key, ..scope }, 0, 7, &sales(), |_| true)
            .await
            .unwrap();
    }
    let first = reader
        .call(&mut tx, "reports.list", json!({"after":"","limit":1}))
        .await
        .unwrap();
    assert_eq!(first["next"]["text"], "daily");
    reader
        .datasets
        .get_mut("sales")
        .unwrap()
        .fields
        .remove("discount");
    let list = reader
        .call(&mut tx, "reports.list", json!({"after":"","limit":10}))
        .await
        .unwrap();
    let reports: Value =
        serde_json::from_str(list["reports_json"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        reports,
        json!([{"key":"daily","revision":"2","dataset":"sales"}])
    );
    assert_eq!(reader.loads, 0);
    let mut page = run("daily");
    page["revision"] = json!("2");
    page["limit"] = json!(1);
    let first = reader
        .call(&mut tx, "reports.run", page.clone())
        .await
        .unwrap();
    assert_eq!(first["next"]["text"], "1");
    page["offset"] = json!("1");
    let last = reader
        .call(&mut tx, "reports.export_csv", page.clone())
        .await
        .unwrap();
    assert_eq!(last["csv"]["text"], "\"Gross\"\r\n25.00\r\n");
    assert_eq!(last["next"]["text"], "");
    page["limit"] = json!(51);
    assert_eq!(
        reader.call(&mut tx, "reports.run", page).await,
        Err(Error::InvalidArguments)
    );
    assert_eq!(reader.loads, 2);
}
