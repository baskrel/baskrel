#![cfg(feature = "mcp")]

use TaxPermission::*;
use baskrel_access::{
    Access, Actor, Challenge, Effect, Kind, Policy, Profile, Session, Tier, Verifier,
};
use baskrel_mcp::{Error, Field, Registry, Staff};
use baskrel_tax::{Line, Mode, RoundAt, calculate};
use baskrel_tax_postgres::{
    Jurisdiction, list_schedules,
    mcp::{Storage, TaxCommand, TaxPermission, TaxSnapshot},
    migrate, resolve, retire_schedule,
};
use baskrel_values::Money;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};

const STORE: Storage = Storage::Isolated { store: 5 };
const NOW: i64 = 100;
const HEADER: &str = "country,region,postal_prefix,tax_class,kind,effective_from_ms,effective_to_ms,code,ppm,compound,priority\n";

struct Device;
impl Verifier for Device {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

struct StaffTools {
    registry: Registry<TaxCommand, TaxSnapshot>,
    access: Access<TaxCommand, Device>,
    session: Session,
}

impl StaffTools {
    fn new(grants: &[TaxPermission]) -> Self {
        let mut access = Access::bootstrap(5, 1, grants.iter().copied(), 7, Device);
        let session = access
            .sign_in(
                Actor {
                    store: 5,
                    person: 1,
                    profile: Profile::Admin,
                    client: 9,
                },
                0,
                1000,
            )
            .unwrap();
        Self {
            registry: STORE.registry().unwrap(),
            access,
            session,
        }
    }

    async fn prepare(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        name: &str,
        args: Value,
    ) -> Result<TaxCommand, Error> {
        let staff = Staff {
            access: Some(&mut self.access),
            session: self.session,
            now_ms: NOW,
            expires_ms: 900,
        };
        let call = self.registry.begin(staff, name, &args.to_string())?;
        let snapshot = STORE
            .load(tx, self.session.actor(), NOW, name, call.arguments())
            .await?;
        let tool = STORE
            .tools()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap();
        (tool.prepare)(&snapshot, call.arguments())
    }

    async fn call(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        name: &str,
        args: Value,
    ) -> Result<Value, Error> {
        let staff = Staff {
            access: Some(&mut self.access),
            session: self.session,
            now_ms: NOW,
            expires_ms: 900,
        };
        let call = self.registry.begin(staff, name, &args.to_string())?;
        let snapshot = STORE
            .load(tx, self.session.actor(), NOW, name, call.arguments())
            .await?;
        let reply = call
            .complete_async(NOW, &snapshot, async |permit| {
                let (actor, command) = permit.into_parts();
                STORE.apply(tx, actor, NOW, command).await
            })
            .await?;
        Ok(reply.result()["structuredContent"].clone())
    }
}

async fn connection() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn definition(class: &str, from: i64, ppm: &str) -> Value {
    json!({"country":" ca ", "region":"qc", "postal_prefix":"h1-a", "tax_class":class,
        "kind":"taxable", "effective_from_ms":from.to_string(), "effective_to_ms":"",
        "rates_json":json!([{"code":" gst ", "ppm":ppm, "priority":2, "compound":false}]).to_string(),
        "request_key":"define", "preview":false})
}

fn rows(value: &Value) -> Value {
    serde_json::from_str(value["schedules"]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn tax_preview_preserves_accepted_terms() {
    assert!(Storage::Shared.tools().is_empty());
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    let mut staff = StaffTools::new(&[Read, Define, Retire, DeleteFuture, ImportCsv]);
    let dest = Jurisdiction {
        country: "CA".into(),
        region: Some("QC".into()),
        postal_prefix: Some("H1A".into()),
    };
    staff
        .call(
            &mut tx,
            "tax.define",
            definition("standard-mcp", 0, "50000"),
        )
        .await
        .unwrap();
    let read = staff.call(&mut tx, "tax.resolve", json!({"country":"ca","region":"QC","postal_prefix":"h1a", "tax_class":"standard-mcp","as_of_ms":"100"})).await.unwrap();
    assert_eq!(rows(&read)[0]["rates"][0]["ppm"], "50000");
    let accepted = resolve(&mut tx, &dest, "standard-mcp", NOW).await.unwrap();
    let assess = |tax: &baskrel_tax_postgres::ResolvedTax| {
        calculate(
            &[Line {
                amount: Money::from_minor(10000, "CAD"),
                discount: Money::from_minor(0, "CAD"),
                mode: Mode::Exclusive,
                treatment: tax.as_treatment(),
            }],
            RoundAt::Line,
        )
        .unwrap()
    };
    let accepted_tax_before = assess(&accepted);
    let id = accepted.schedule_id.to_string();
    let mut change = definition(" STANDARD-MCP ", 200, "80000");
    change["schedule_id"] = json!(id);
    change["preview"] = json!(true);
    change["request_key"] = json!("");
    let preview = staff
        .prepare(&mut tx, "tax.replace", change.clone())
        .await
        .unwrap();
    let review = preview.preview().unwrap();
    let Field::Untrusted { text, .. } = &review["proposed"] else {
        panic!()
    };
    let proposed: Value = serde_json::from_str(text).unwrap();
    assert!(
        matches!(review.get("effective_to_ms"), Some(Field::Untrusted { text,.. }) if text == "200")
    );
    assert_eq!(proposed[0]["postal_prefix"], "H1A");
    assert_eq!(proposed[0]["rates"][0]["ppm"], "80000");
    assert!(
        STORE
            .apply(&mut tx, staff.session.actor(), NOW, preview)
            .await
            .is_err()
    );
    assert_eq!(
        list_schedules(&mut tx, "standard-mcp").await.unwrap().len(),
        1
    );
    change["preview"] = json!(false);
    change["request_key"] = json!("replace");
    let reviewed = staff.prepare(&mut tx, "tax.replace", change).await.unwrap();
    let bound = serde_json::to_vec(&reviewed).unwrap();
    let reviewed: TaxCommand = serde_json::from_slice(&bound).unwrap();
    let effect = |code| Effect {
        code,
        kind: Kind::Configurable,
    };
    let policy = Policy::new(2, 1, &[effect(1), effect(2), effect(3)], &[(2, Tier::Ask)]).unwrap();
    let codes: Vec<_> = reviewed
        .permissions()
        .iter()
        .map(|g| match g {
            Read => 1,
            Define => 2,
            Retire => 3,
            _ => 0,
        })
        .collect();
    assert_eq!(policy.tier(&codes), Ok(Tier::Ask));
    tx.commit().await.unwrap();

    let mut other = connection().await;
    let mut race = other.begin().await.unwrap();
    retire_schedule(&mut race, accepted.schedule_id, 300)
        .await
        .unwrap();
    race.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let stale = STORE
        .reload(&mut tx, staff.session.actor(), NOW, &reviewed)
        .await;
    assert!(stale.is_err());
    let current_delete = staff
        .call(
            &mut tx,
            "tax.delete_future",
            json!({"schedule_id":id,"request_key":"delete","preview":false}),
        )
        .await;
    assert!(current_delete.is_err());
    let file =
        format!("{HEADER}CA,,,bulk-mcp,exempt,0,100,,,,\nca,,,BULK-MCP,zero_rated,99,,,,,\n");
    let preview = json!({"csv":file, "preview":true, "request_key":""});
    assert_eq!(
        staff.prepare(&mut tx, "tax.import_csv", preview).await,
        Err(Error::InvalidArguments)
    );
    let import = json!({"csv":file, "preview":false, "request_key":"bulk"});
    assert_eq!(
        staff.call(&mut tx, "tax.import_csv", import).await,
        Err(Error::InvalidArguments)
    );
    assert!(
        list_schedules(&mut tx, "bulk-mcp")
            .await
            .unwrap()
            .is_empty()
    );
    let historical = resolve(&mut tx, &dest, "standard-mcp", NOW).await.unwrap();
    assert_eq!(accepted_tax_before, assess(&historical));
    assert_eq!(accepted.rates, historical.rates);
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn compound_grants_and_scope_are_checked_before_disclosure() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    for (name, grants) in [
        ("tax.replace", &[Read, Retire][..]),
        ("tax.replace", &[Read, Define]),
        ("tax.export_csv", &[ExportCsv]),
        ("tax.import_csv", &[ImportCsv]),
        ("tax.resolve", &[Define]),
    ] {
        let mut tools = StaffTools::new(grants);
        assert!(matches!(
            tools.prepare(&mut tx, name, json!({})).await,
            Err(Error::UnknownTool)
        ));
    }
    let mut staff = StaffTools::new(&[Read, Define, Retire, DeleteFuture, ImportCsv, ExportCsv]);
    let file =
        format!("{HEADER}CA,,,page-mcp,exempt,0,200,,,,\nca,,,PAGE-MCP,zero_rated,200,,,,,\n");
    let import = json!({"csv":file, "request_key":"batch","preview":false});
    staff
        .call(&mut tx, "tax.import_csv", import.clone())
        .await
        .unwrap();
    assert!(
        staff
            .prepare(&mut tx, "tax.import_csv", import)
            .await
            .is_err()
    );
    let page = json!({"tax_class":"page-mcp","after_schedule_id":"","limit":1});
    let read = staff.call(&mut tx, "tax.list", page.clone()).await.unwrap();
    let first = rows(&read);
    assert_eq!(first.as_array().unwrap().len(), 1);
    let mut next = page.clone();
    next["after_schedule_id"] = first[0]["schedule_id"].clone();
    let export = staff
        .call(&mut tx, "tax.export_csv", next.clone())
        .await
        .unwrap();
    assert_eq!(
        export["csv"]["text"],
        format!("{HEADER}CA,,,page-mcp,zero_rated,200,,,,,\n")
    );
    let second = rows(&staff.call(&mut tx, "tax.list", next).await.unwrap());
    let delete = json!({"schedule_id":second[0]["schedule_id"],"preview":false,"request_key":"delete-future"});
    let reviewed = staff
        .prepare(&mut tx, "tax.delete_future", delete.clone())
        .await
        .unwrap();
    let actor = staff.session.actor();
    assert!(
        STORE
            .reload(&mut tx, Actor { store: 6, ..actor }, NOW, &reviewed)
            .await
            .is_err()
    );
    assert!(
        Storage::Shared
            .reload(&mut tx, actor, NOW, &reviewed)
            .await
            .is_err()
    );
    assert!(STORE.apply(&mut tx, actor, 200, reviewed).await.is_err());
    staff
        .call(&mut tx, "tax.delete_future", delete)
        .await
        .unwrap();
    assert_eq!(list_schedules(&mut tx, "page-mcp").await.unwrap().len(), 1);
    let mut invalid = page;
    invalid["limit"] = json!(51);
    assert!(staff.prepare(&mut tx, "tax.list", invalid).await.is_err());
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn replacement_locks_the_exact_terms_and_preserves_old_rates() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    let mut staff = StaffTools::new(&[Read, Define, Retire]);
    let original = definition("replace-mcp", 0, "50000");
    for invalid in [
        r#"[{"code":"R","ppm":"1","priority":1,"compound":false,"ppm":"2"}]"#,
        r#"[{"code":"R","ppm":"1","priority":1,"compound":false,"extra":1}]"#,
        r#"[{"code":"R","ppm":"50000.5","priority":1,"compound":false}]"#,
    ] {
        let mut definition = original.clone();
        definition["rates_json"] = json!(invalid);
        assert!(
            staff
                .prepare(&mut tx, "tax.define", definition)
                .await
                .is_err()
        );
    }
    staff.call(&mut tx, "tax.define", original).await.unwrap();
    let old = list_schedules(&mut tx, "replace-mcp")
        .await
        .unwrap()
        .remove(0);
    let mut next = definition("replace-mcp", 250, "60000");
    next["schedule_id"] = json!(old.schedule_id.to_string());
    next["request_key"] = json!("");
    assert!(
        staff
            .prepare(&mut tx, "tax.replace", next.clone())
            .await
            .is_err()
    );
    next["request_key"] = json!("next");
    next["region"] = json!("ON");
    assert!(
        staff
            .prepare(&mut tx, "tax.replace", next.clone())
            .await
            .is_err()
    );
    next["region"] = json!("QC");
    let reviewed = staff
        .prepare(&mut tx, "tax.replace", next.clone())
        .await
        .unwrap();
    sqlx::query("UPDATE baskrel_tax.schedule_rates SET code = 'CHANGED' WHERE schedule_id=$1")
        .bind(old.schedule_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        STORE
            .apply(&mut tx, staff.session.actor(), NOW, reviewed)
            .await
            .is_err()
    );
    staff.call(&mut tx, "tax.replace", next).await.unwrap();
    let before = resolve(&mut tx, &old.input.jurisdiction, "replace-mcp", 249)
        .await
        .unwrap();
    let after = resolve(&mut tx, &old.input.jurisdiction, "replace-mcp", 250)
        .await
        .unwrap();
    assert_eq!(before.rates[0].code.as_deref(), Some("CHANGED"));
    assert_eq!(before.rates[0].ppm, 50000);
    assert_eq!(after.rates[0].ppm, 60000);
    assert_ne!(before.rates[0].revision_id, after.rates[0].revision_id);
    staff.call(&mut tx, "tax.retire", json!({"schedule_id":after.schedule_id.to_string(),"effective_to_ms":"300","preview":false,"request_key":"retire"})).await.unwrap();
    assert!(
        resolve(&mut tx, &old.input.jurisdiction, "replace-mcp", 300)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resolved_rates_follow_calculation_order_and_pages_keep_components_together() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    let mut staff = StaffTools::new(&[Read, Define, ImportCsv]);
    let file = format!(
        "{HEADER}\
        CA,,,components-mcp,taxable,0,,SECOND,33000,true,-5\n\
        CA,,,components-mcp,taxable,0,,FIRST,50000,false,1\n"
    );
    let args = json!({"csv":file, "preview":false,"request_key":"components"});
    staff.call(&mut tx, "tax.import_csv", args).await.unwrap();
    let page = json!({"tax_class":"components-mcp","after_schedule_id":"","limit":1});
    let listed = rows(&staff.call(&mut tx, "tax.list", page).await.unwrap());
    assert_eq!(listed[0]["rates"].as_array().unwrap().len(), 2);
    let destination = json!({"country":"CA","region":"qc","postal_prefix":"H1A","tax_class":"components-mcp","as_of_ms":"10"});
    let resolved = rows(
        &staff
            .call(&mut tx, "tax.resolve", destination)
            .await
            .unwrap(),
    );
    assert_eq!(resolved[0]["rates"][0]["code"], "FIRST");
    assert_eq!(resolved[0]["rates"][1]["code"], "SECOND");
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn csv_pages_round_trip_whole_schedules_within_the_row_limit() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    let mut staff = StaffTools::new(&[Read, ExportCsv, Define, ImportCsv]);
    let mut file = HEADER.to_owned();
    for (region, count) in [("A", 30), ("B", 30), ("C", 19), ("D", 0), ("E", 51)] {
        if count == 0 {
            file.push_str(&format!("CA,{region},,roundtrip,exempt,0,,,,,\n"));
        }
        for i in 0..count {
            file.push_str(&format!(
                "CA,{region},,roundtrip,taxable,0,,R{i},500,false,0\n"
            ));
        }
    }
    baskrel_tax_postgres::import_schedules_csv(&mut tx, file.as_bytes())
        .await
        .unwrap();
    let source = list_schedules(&mut tx, "roundtrip").await.unwrap();
    let mut args = json!({"tax_class":"roundtrip","after_schedule_id":"","limit":29});
    assert!(matches!(
        staff.prepare(&mut tx, "tax.export_csv", args.clone()).await,
        Err(Error::InvalidArguments)
    ));
    args["limit"] = json!(50);
    let mut pages = vec![];
    for last in [0, 3] {
        let reply = staff
            .call(&mut tx, "tax.export_csv", args.clone())
            .await
            .unwrap();
        let cursor = &reply["after_schedule_id"]["text"];
        assert_eq!(cursor, &source[last].schedule_id.to_string());
        args["after_schedule_id"] = cursor.clone();
        pages.push(reply["csv"]["text"].clone());
    }
    // An oversized legacy schedule cannot be skipped or partially exported.
    assert!(matches!(
        staff.prepare(&mut tx, "tax.export_csv", args).await,
        Err(Error::InvalidArguments)
    ));
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    for (page, expected) in pages.into_iter().zip([&source[..1], &source[1..4]]) {
        let before = list_schedules(&mut tx, "roundtrip").await.unwrap();
        let preview = json!({"csv":page, "preview":true, "request_key":""});
        let command = staff
            .prepare(&mut tx, "tax.import_csv", preview)
            .await
            .unwrap();
        let review = command.preview().unwrap();
        let Field::Untrusted { text, .. } = &review["proposed"] else {
            panic!()
        };
        assert_eq!(
            serde_json::from_str::<Vec<Value>>(text).unwrap().len(),
            expected.len()
        );
        assert_eq!(list_schedules(&mut tx, "roundtrip").await.unwrap(), before);
        let import =
            json!({"csv":page, "preview":false, "request_key":format!("import-{}",before.len())});
        staff.call(&mut tx, "tax.import_csv", import).await.unwrap();
        let stored = list_schedules(&mut tx, "roundtrip").await.unwrap();
        assert!(
            stored[before.len()..]
                .iter()
                .map(|s| &s.input)
                .eq(expected.iter().map(|s| &s.input))
        );
    }
    tx.rollback().await.unwrap();
}
