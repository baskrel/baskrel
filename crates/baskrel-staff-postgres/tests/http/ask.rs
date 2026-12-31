use super::*;
use baskrel_access::{Authorized, Effect, Kind, Policy, Tier};
use baskrel_access_postgres::Error;
use baskrel_mcp::{Arguments, Error as ToolError, Input};
use baskrel_staff_postgres::{Binding, StaffHost};
use sqlx::{Postgres, Transaction};
type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Grant {
    Balance,
    Edit,
    Notes,
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
impl StoredPermission for Grant {
    fn code(self) -> u32 {
        self as u32 + 1
    }
    fn from_code(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Balance),
            2 => Some(Self::Edit),
            3 => Some(Self::Notes),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Terms {
    id: u64,
    revision: u64,
    action: u32,
    version: u64,
    erased: bool,
    amount: u64,
}
impl Operation for Terms {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::from_code(self.action).unwrap()
    }
    fn target(&self) -> u64 {
        982105879
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((self.revision, std::slice::from_ref(&self.action)))
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        actor.person == 7 && grants.contains(&Grant::Balance)
    }
}
impl StoredOperation for Terms {
    fn command_id(&self) -> u64 {
        self.id
    }
    fn catalogue() -> Option<&'static [Effect]> {
        Some(&[
            Effect {
                code: 1,
                kind: Kind::Configurable,
            },
            Effect {
                code: 2,
                kind: Kind::Configurable,
            },
            Effect {
                code: 3,
                kind: Kind::Configurable,
            },
        ])
    }
    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(&(
            self.id,
            self.revision,
            self.action,
            self.version,
            self.erased,
            self.amount,
        ))
        .unwrap()
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        let (id, revision, action, version, erased, amount) = serde_json::from_slice(bytes).ok()?;
        Grant::from_code(action)?;
        Some(Self {
            id,
            revision,
            action,
            version,
            erased,
            amount,
        })
    }
}

pub(super) fn registry() -> Registry<Terms, Terms> {
    let mut tools = Registry::new([
        Tool {
            name: "orders.edit",
            description: "Edit order",
            inputs: &[
                Input::Positive("amount"),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            permission: Grant::Edit,
            prepare: |terms: &Terms, _| Ok(terms.clone()),
        },
        Tool {
            name: "orders.balance",
            description: "Show balance",
            inputs: &[],
            permission: Grant::Balance,
            prepare: |terms, _| Ok(terms.clone()),
        },
    ])
    .unwrap();
    tools.require("orders.edit", [Grant::Balance]).unwrap();
    tools
}

#[derive(Default)]
pub(super) struct Host {
    loads: usize,
    pub(super) reloads: usize,
    pub(super) fail: bool,
    pub(super) reviewer: Option<String>,
    pub(super) after_projection: Option<std::sync::Arc<std::sync::atomic::AtomicI64>>,
    after_apply: Option<std::sync::Arc<std::sync::atomic::AtomicI64>>,
}
impl StaffHost<Terms, Terms> for Host {
    async fn load(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<Grant>,
        name: &str,
        args: &Arguments,
    ) -> Result<Terms, Error> {
        self.loads += 1;
        assert!(grants.contains(&Grant::Balance));
        let edit = name == "orders.edit";
        let terms = Terms {
            id: if edit {
                binding.command_id.unwrap_or(11)
            } else {
                self.allocate(tx).await?
            },
            revision: binding.policy_revision,
            action: if edit { 2 } else { 1 },
            version: 0,
            erased: false,
            amount: if edit {
                args.positive("amount").unwrap()
            } else {
                4500
            },
        };
        self.reload(tx, binding, &terms).await
    }
    fn read_summary(&self, _: &Terms, terms: &Terms) -> Result<String, ToolError> {
        assert_eq!(terms.permission(), Grant::Balance);
        Ok("order 820".into())
    }
    fn preview(&self, _: &Terms, terms: &Terms) -> Result<Output<Grant>, ToolError> {
        let mut output = Output::from([
            ("balance", Field::Integer(terms.amount as i64)),
            (
                "notes",
                Field::Restricted {
                    permission: Grant::Notes,
                    value: Box::new(Field::Untrusted {
                        source: "note",
                        text: "unsafe".into(),
                    }),
                },
            ),
        ]);
        if terms.erased {
            output.remove("balance");
        }
        if terms.permission() == Grant::Edit {
            output.insert("order", Field::Integer(820));
        }
        Ok(output)
    }
    fn disclosure(&self, _: &Terms, terms: &Terms) -> Result<Terms, Error> {
        Ok(Terms {
            id: terms.id ^ (1 << 62),
            action: 1,
            ..terms.clone()
        })
    }
    fn previewed(&self, _: &Terms, disclosure: &Terms) -> Result<Terms, Error> {
        Ok(Terms {
            id: disclosure.id ^ (1 << 62),
            action: 2,
            ..disclosure.clone()
        })
    }
    fn read_result(&self, snapshot: &Terms, command: &Terms) -> Result<Output<Grant>, ToolError> {
        if let Some(time) = &self.after_projection {
            time.store(NOW + 120_000, std::sync::atomic::Ordering::SeqCst);
        }
        let mut output = self.preview(snapshot, command)?;
        output.insert("version", Field::Integer(command.version as i64));
        Ok(output)
    }
    async fn apply(
        &mut self,
        tx: &mut Tx<'_>,
        snapshot: &Terms,
        permit: Authorized<Terms>,
    ) -> Result<Output<Grant>, ToolError> {
        let (actor, command) = permit.into_parts();
        assert_eq!(&command, snapshot);
        if command.permission() == Grant::Balance {
            return self.read_result(snapshot, &command);
        }
        assert_eq!(command.permission(), Grant::Edit);
        sqlx::query("UPDATE ask_orders SET version=version+1 WHERE store=$1")
            .bind(actor.store as i64)
            .execute(&mut **tx)
            .await
            .unwrap();
        if let Some(time) = &self.after_apply {
            time.store(NOW + 300_000, std::sync::atomic::Ordering::SeqCst);
        }
        if self.fail {
            return Err(ToolError::InvalidArguments);
        }
        self.preview(snapshot, &command)
    }
    async fn reload(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        terms: &Terms,
    ) -> Result<Terms, Error> {
        self.reloads += 1;
        let (version, erased): (i32, bool) =
            sqlx::query_as("SELECT version, erased FROM ask_orders WHERE store=$1 FOR UPDATE")
                .bind(binding.session.actor().store as i64)
                .fetch_one(&mut **tx)
                .await?;
        Ok(Terms {
            version: version as u64,
            erased,
            ..terms.clone()
        })
    }
    fn rebuild(&self, snapshot: &Terms, _: &Terms) -> Result<Terms, Error> {
        Ok(snapshot.clone())
    }
    async fn receipt(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        _: &BTreeSet<Grant>,
        terms: &Terms,
    ) -> Result<Terms, Error> {
        self.reload(tx, binding, terms).await?;
        Ok(terms.clone())
    }
    async fn provider_pending(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        _: &Terms,
    ) -> Result<bool, Error> {
        Ok(
            sqlx::query_scalar("SELECT provider_pending FROM ask_orders WHERE store=$1")
                .bind(binding.session.actor().store as i64)
                .fetch_one(&mut **tx)
                .await?,
        )
    }
    async fn review(&mut self, _: &mut Tx<'_>, _: Binding, reference: &str) -> Result<(), Error> {
        self.reviewer = Some(reference.to_owned());
        Ok(())
    }
}

async fn staff(store: u64, overrides: &[(u32, Tier)]) -> (Db, String) {
    let (db, token, _, _) = staff_site(store, overrides).await;
    (db, token)
}

pub(super) async fn staff_site(
    store: u64,
    overrides: &[(u32, Tier)],
) -> (Db, String, SoftPasskey, baskrel_staff_postgres::Current) {
    let (mut db, mut device) = setup(store).await;
    sqlx::query(
        "UPDATE baskrel_access.profiles SET grants=ARRAY[1,2] WHERE store=$1 AND profile=8",
    )
    .bind(store as i64)
    .execute(&mut db)
    .await
    .unwrap();
    let g = gateway(store);
    let signed = sign_in(&mut db, &mut device, &g).await;
    let token = pair(&mut db, &g, &signed).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let policy = Policy::new(1, 1, Terms::catalogue().unwrap(), overrides).unwrap();
    let mut tx = db.begin().await.unwrap();
    pg::policy::adopt(&mut tx, store, &policy).await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(731)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ask_orders(store bigint PRIMARY KEY,version int NOT NULL,erased bool NOT NULL DEFAULT false,provider_pending bool NOT NULL DEFAULT false)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO ask_orders VALUES ($1,0)")
        .bind(store as i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (db, token, device, signed.session.into())
}

pub(super) fn question(
    token: &str,
    name: &str,
    args: Value,
    id: u64,
    answer: Option<(&str, bool)>,
) -> Request<Vec<u8>> {
    let mut req = rpc(token, Some(name));
    let mut v: Value = serde_json::from_slice(req.body()).unwrap();
    v["id"] = json!(id);
    let p = &mut v["params"];
    p["arguments"] = args;
    p["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({"elicitation":{"form":{}}});
    if let Some((state, yes)) = answer {
        p["requestState"] = json!(state);
        p["inputResponses"] = json!({"confirm":{"action":"accept","content":{"proceed":yes}}});
    }
    *req.body_mut() = serde_json::to_vec(&v).unwrap();
    req
}
pub(super) fn edit(
    token: &str,
    key: &str,
    id: u64,
    answer: Option<(&str, bool)>,
) -> Request<Vec<u8>> {
    question(
        token,
        "orders.edit",
        json!({"amount":4500,"preview":false,"request_key":key}),
        id,
        answer,
    )
}
pub(super) async fn call(
    db: &mut Db,
    g: &Gateway<Terms>,
    host: &mut Host,
    req: Request<Vec<u8>>,
) -> Value {
    let r = g.mcp_with_policy(db, req, &registry(), host).await;
    serde_json::from_slice(r.body()).unwrap_or_else(|_| json!({"http":r.status().as_u16()}))
}
fn message(response: &Value) -> &str {
    response["result"]["inputRequests"]["confirm"]["params"]["message"]
        .as_str()
        .unwrap()
}
fn committed(response: &Value) {
    let data = &response["result"]["structuredContent"];
    let command_id = data["command_id"].as_str().unwrap();
    assert_eq!(data, &json!({"status":"committed","command_id":command_id}));
    assert_eq!(
        serde_json::from_str::<Value>(response["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        *data
    );
}
pub(super) fn state(response: &Value) -> &str {
    assert_eq!(
        response["result"]["resultType"], "input_required",
        "{response}"
    );
    response["result"]["requestState"].as_str().unwrap()
}
pub(super) fn rejected(response: &Value) {
    assert!(
        response["error"].is_object()
            || response["result"]["isError"] == true
            || response["http"].is_number(),
        "{response}"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn ask_protects_the_preview_before_the_write() {
    let (mut db, token) = staff(731, &[(1, Tier::Ask), (2, Tier::Ask)]).await;
    let g = configured(731, || NOW);
    let mut host = Host::default();
    let ask = |id, answer| edit(&token, "edit-820", id, answer);
    let attempts = "SELECT attempts FROM baskrel_access.attempts WHERE store=731 AND person=7";
    let before: i64 = sqlx::query_scalar(attempts)
        .fetch_one(&mut db)
        .await
        .unwrap();
    let first = call(&mut db, &g, &mut host, ask(1, None)).await;
    let read = state(&first);
    assert!(!message(&first).contains("4500"));
    let retry = call(&mut db, &g, &mut host, ask(2, None)).await;
    assert_eq!(state(&retry), read);
    rejected(&call(&mut db, &g, &mut host, ask(1, Some((read, true)))).await);
    rejected(&call(&mut db, &g, &mut host, ask(2, Some((read, true)))).await);
    let next = call(&mut db, &g, &mut host, ask(3, Some((read, true)))).await;
    let write = state(&next);
    assert_ne!(write, read);
    assert!(message(&next).contains("4500"));
    assert!(!message(&next).contains("unsafe"));
    let after: i64 = sqlx::query_scalar(attempts)
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(after - before, 5);
    let version = "SELECT version FROM ask_orders WHERE store=731";
    assert_eq!(
        sqlx::query_scalar::<_, i32>(version)
            .fetch_one(&mut db)
            .await
            .unwrap(),
        0
    );
    let repeated = call(&mut db, &g, &mut host, ask(8, None)).await;
    assert_eq!(state(&repeated), write);
    for (id, s) in [(1, write), (2, write), (3, write), (4, read), (8, write)] {
        rejected(&call(&mut db, &g, &mut host, ask(id, Some((s, true)))).await);
    }
    let mut other = Db::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let worker = configured(731, || NOW);
    let mut second = Host::default();
    let (a, b) = tokio::join!(
        call(&mut db, &g, &mut host, ask(5, Some((write, true)))),
        call(
            &mut other,
            &worker,
            &mut second,
            ask(6, Some((write, true)))
        )
    );
    let mut replies = [a, b];
    replies.sort_by_key(|r| r["result"]["structuredContent"]["status"] != "committed");
    assert_eq!(
        replies[0]["result"]["structuredContent"]["status"], "committed",
        "{replies:?}"
    );
    rejected(&replies[1]);
    assert_eq!(
        sqlx::query_scalar::<_, i32>(version)
            .fetch_one(&mut db)
            .await
            .unwrap(),
        1
    );
    let receipt = call(&mut db, &g, &mut host, ask(7, None)).await;
    assert_eq!(receipt["result"], replies[0]["result"]);
    committed(&receipt);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn preview_and_single_read_ask_once_without_creating_a_business_request() {
    let (mut db, token) = staff(732, &[(1, Tier::Ask), (2, Tier::Passkey)]).await;
    let g = configured(732, || NOW);
    let mut host = Host::default();
    for (name, args) in [
        (
            "orders.edit",
            json!({"preview":true,"request_key":"","amount":4500}),
        ),
        ("orders.balance", json!({})),
    ] {
        let ask = |id, answer| question(&token, name, args.clone(), id, answer);
        let first = call(&mut db, &g, &mut host, ask(1, None)).await;
        let read = state(&first);
        let revealed = call(&mut db, &g, &mut host, ask(2, Some((read, true)))).await;
        let result = &revealed["result"];
        let expected = if name == "orders.balance" {
            json!({"balance":4500,"version":0})
        } else {
            json!({"balance":4500,"order":820})
        };
        assert_eq!(result["structuredContent"], expected);
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            result["structuredContent"]
        );
        rejected(&call(&mut db, &g, &mut host, ask(3, Some((read, true)))).await);
    }
    assert!(host.reviewer.is_none());
    let rows:(i32,i64,i64)=sqlx::query_as("SELECT version,(SELECT count(*) FROM baskrel_access.requests WHERE store=732),(SELECT count(*) FROM baskrel_access.pending WHERE store=732) FROM ask_orders WHERE store=732").fetch_one(&mut db).await.unwrap();
    assert_eq!(rows, (0, 0, 0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unsupported_declined_stale_expired_and_revoked_attempts_do_not_write() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    let (mut db, token) = staff(733, &[(2, Tier::Ask)]).await;
    let time = Arc::new(AtomicI64::new(NOW));
    let clock = time.clone();
    let g = configured(733, move || clock.load(Ordering::SeqCst));
    let mut host = Host::default();
    let ask = |key, id, answer| edit(&token, key, id, answer);
    let mut req = ask("unsupported", 1, None);
    let mut v: Value = serde_json::from_slice(req.body()).unwrap();
    v["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    *req.body_mut() = serde_json::to_vec(&v).unwrap();
    let unsupported = call(&mut db, &g, &mut host, req).await;
    assert_eq!(unsupported["error"]["code"], -32021);
    let declined = call(&mut db, &g, &mut host, ask("decline", 2, None)).await;
    let no = call(
        &mut db,
        &g,
        &mut host,
        ask("decline", 3, Some((state(&declined), false))),
    )
    .await;
    assert_eq!(no["result"]["structuredContent"]["status"], "declined");
    rejected(&call(&mut db, &g, &mut host, ask("decline", 4, None)).await);
    let stale = call(&mut db, &g, &mut host, ask("stale", 5, None)).await;
    let changed = question(
        &token,
        "orders.edit",
        json!({"amount":1,"preview":false,"request_key":"stale"}),
        6,
        Some((state(&stale), true)),
    );
    rejected(&call(&mut db, &g, &mut host, changed).await);
    sqlx::query("UPDATE ask_orders SET version=3 WHERE store=733")
        .execute(&mut db)
        .await
        .unwrap();
    rejected(
        &call(
            &mut db,
            &g,
            &mut host,
            ask("stale", 7, Some((state(&stale), true))),
        )
        .await,
    );
    let closed = call(
        &mut db,
        &g,
        &mut host,
        ask("stale", 14, Some((state(&stale), false))),
    )
    .await;
    assert_eq!(closed["result"]["structuredContent"]["status"], "declined");
    let old = call(&mut db, &g, &mut host, ask("expires", 8, None)).await;
    time.store(NOW + 120_000, Ordering::SeqCst);
    rejected(
        &call(
            &mut db,
            &g,
            &mut host,
            ask("expires", 9, Some((state(&old), true))),
        )
        .await,
    );
    rejected(&call(&mut db, &g, &mut host, ask("expires", 10, None)).await);
    let granted = call(&mut db, &g, &mut host, ask("revoke", 11, None)).await;
    sqlx::query("UPDATE baskrel_access.profiles SET grants=ARRAY[2] WHERE store=733 AND profile=8")
        .execute(&mut db)
        .await
        .unwrap();
    let before = (host.loads, host.reloads);
    let revoked = call(
        &mut db,
        &g,
        &mut host,
        ask("revoke", 12, Some((state(&granted), true))),
    )
    .await;
    let unknown = call(
        &mut db,
        &g,
        &mut host,
        question(&token, "unknown", json!({}), 13, None),
    )
    .await;
    assert_eq!(revoked["error"]["code"], -32602);
    assert_eq!(revoked["error"], unknown["error"]);
    assert_eq!((host.loads, host.reloads), before);
    let rows: (i32, i64) = sqlx::query_as(
        "SELECT version,(SELECT count(*) FROM baskrel_access.requests WHERE store=733) FROM ask_orders WHERE store=733",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(rows, (3, 4));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_a_bound_decline_can_close_an_ask_at_the_attempt_limit() {
    let (mut db, token, mut device, _) = staff_site(729, &[(2, Tier::Ask)]).await;
    let g = configured(729, || NOW);
    let other = approval::second_session(&mut db, &g, &mut device).await;
    let mut host = Host::default();
    sqlx::query(
        "UPDATE baskrel_access.authorities a SET attempts_per_minute = p.attempts + 1
         FROM baskrel_access.attempts p WHERE a.store=p.store AND a.store=729 AND p.person=7",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let ask = |id, answer| edit(&token, "last", id, answer);
    let response = call(&mut db, &g, &mut host, ask(1, None)).await;
    let reference = state(&response);
    let no = Some((reference, false));
    let yes = Some((reference, true));
    let mut malformed = ask(5, no);
    let mut v: Value = serde_json::from_slice(malformed.body()).unwrap();
    v["params"]["inputResponses"]["confirm"]["content"]["proceed"] = json!("false");
    *malformed.body_mut() = serde_json::to_vec(&v).unwrap();
    for invalid in [
        ask(2, yes),
        ask(1, no),
        edit(&other, "last", 3, no),
        edit(&token, "changed", 4, no),
        malformed,
        ask(6, Some(("stale", false))),
    ] {
        rejected(&call(&mut db, &g, &mut host, invalid).await);
    }
    let mut tightened = registry();
    tightened.require("orders.edit", [Grant::Notes]).unwrap();
    rejected(&body(
        &g.mcp_with_policy(&mut db, ask(7, no), &tightened, &mut host)
            .await,
    ));
    let declined = call(&mut db, &g, &mut host, ask(8, no)).await;
    assert_eq!(
        declined["result"]["structuredContent"]["status"], "declined",
        "{declined}"
    );
    let next = configured(729, || NOW + 60_000);
    rejected(&call(&mut db, &next, &mut host, ask(9, yes)).await);
    rejected(&call(&mut db, &next, &mut host, ask(10, None)).await);
    let row: (i32, String, i64) = sqlx::query_as(
        "SELECT version,state,(SELECT count(*) FROM baskrel_access.reviews WHERE store=729)
         FROM ask_orders JOIN baskrel_access.requests USING(store) WHERE store=729",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(row, (0, "closed".into(), 0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn routine_receipts_are_bound_before_loading_and_failed_work_rolls_back() {
    let (mut db, token) = staff(734, &[(1, Tier::Ask)]).await;
    let g = configured(734, || NOW);
    let mut host = Host::default();
    rejected(
        &call(
            &mut db,
            &g,
            &mut host,
            edit(&token, "spoof", 1, Some(("unsolicited", true))),
        )
        .await,
    );
    assert_eq!(host.loads, 0);
    let first = call(&mut db, &g, &mut host, edit(&token, "once", 2, None)).await;
    committed(&first);
    let again = call(&mut db, &g, &mut host, edit(&token, "once", 3, None)).await;
    assert_eq!(first["result"], again["result"]);
    let changed = question(
        &token,
        "orders.edit",
        json!({"amount":2,"preview":false,"request_key":"once"}),
        4,
        None,
    );
    rejected(&call(&mut db, &g, &mut host, changed).await);
    assert_eq!(host.loads, 1);
    host.fail = true;
    rejected(&call(&mut db, &g, &mut host, edit(&token, "rollback", 5, None)).await);
    let rows:(i32,i64,i64)=sqlx::query_as("SELECT version,(SELECT count(*) FROM baskrel_access.receipts WHERE store=734),(SELECT count(*) FROM baskrel_access.audit WHERE store=734 AND outcome='rolled_back') FROM ask_orders WHERE store=734").fetch_one(&mut db).await.unwrap();
    assert_eq!(rows.0, 1);
    assert_eq!(rows.1, 1);
    assert!(rows.2 > 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn passkey_reviewer_is_private_and_cannot_be_answered_by_the_client() {
    let (mut db, token) = staff(735, &[(2, Tier::Passkey)]).await;
    let g = configured(735, || NOW);
    let mut host = Host::default();
    let first = call(&mut db, &g, &mut host, edit(&token, "private", 1, None)).await;
    let data = &first["result"]["structuredContent"];
    assert_eq!(data["status"], "approval_required");
    let reference = data["reference"].as_str().unwrap();
    let reviewer = host.reviewer.clone().unwrap();
    assert!(!first.to_string().contains(&reviewer));
    assert_eq!(
        data,
        &json!({"status":"approval_required","reference":reference})
    );
    for state in [reference, reviewer.as_str()] {
        rejected(
            &call(
                &mut db,
                &g,
                &mut host,
                edit(&token, "private", 2, Some((state, true))),
            )
            .await,
        );
    }
    let again = call(&mut db, &g, &mut host, edit(&token, "private", 3, None)).await;
    assert_eq!(first["result"], again["result"]);
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT version FROM ask_orders WHERE store=735")
            .fetch_one(&mut db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn legacy_call_rejects_an_unsolicited_decision_before_loading() {
    let (mut db, mut device) = setup(736).await;
    let g = gateway(736);
    let signed = sign_in(&mut db, &mut device, &g).await;
    let credentials = pair(&mut db, &g, &signed).await;
    let req = question(
        credentials["access_token"].as_str().unwrap(),
        "stock",
        json!({}),
        1,
        Some(("fake", true)),
    );
    let tools = Registry::new([Tool {
        name: "stock",
        description: "Stock",
        permission: Command::Stock,
        inputs: &[],
        prepare: |_: &(), _| Ok(Command::Stock),
    }])
    .unwrap();
    let response = g
        .mcp(
            &mut db,
            req,
            &tools,
            async |_, _, _, _| panic!("loaded for an unsolicited response"),
            |_, _| panic!(),
            async |_, _| panic!(),
        )
        .await;
    rejected(&body(&response));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expired_bearer_rolls_back_effect_and_advances_the_clock_floor() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    let (mut db, token) = staff(737, &[]).await;
    let time = Arc::new(AtomicI64::new(NOW));
    let clock = time.clone();
    let g = configured(737, move || clock.load(Ordering::SeqCst));
    let mut host = Host {
        after_apply: Some(time),
        ..Host::default()
    };
    let response = call(&mut db, &g, &mut host, edit(&token, "late", 1, None)).await;
    assert_eq!(response["http"], 401);
    let row:(i32,i64)=sqlx::query_as("SELECT version,last_ms FROM ask_orders JOIN baskrel_access.authorities USING(store) WHERE store=737").fetch_one(&mut db).await.unwrap();
    assert_eq!(row, (0, NOW + 300_000));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn missing_form_capability_does_not_open_a_passkey_for_an_ask_write() {
    let (mut db, token) = staff(738, &[(1, Tier::Passkey), (2, Tier::Ask)]).await;
    let g = configured(738, || NOW);
    let mut host = Host::default();
    let mut req = edit(&token, "missing", 1, None);
    let mut v: Value = serde_json::from_slice(req.body()).unwrap();
    v["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    *req.body_mut() = serde_json::to_vec(&v).unwrap();
    let response = call(&mut db, &g, &mut host, req).await;
    assert_eq!(response["error"]["code"], -32021);
    assert!(host.reviewer.is_none());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn routine_read_uses_the_final_permitted_projection() {
    let (mut db, token) = staff(739, &[]).await;
    let g = configured(739, || NOW);
    let mut host = Host::default();
    let response = call(
        &mut db,
        &g,
        &mut host,
        question(&token, "orders.balance", json!({}), 1, None),
    )
    .await;
    assert_eq!(
        response["result"]["structuredContent"],
        json!({"balance":4500,"version":0})
    );
    assert!(!response.to_string().contains("unsafe"));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn form_context_uses_the_permitted_reference_and_hides_internal_targets() {
    let (mut db, token) = staff(730, &[(1, Tier::Ask), (2, Tier::Ask)]).await;
    let g = configured(730, || NOW);
    let mut host = Host::default();
    let first = call(&mut db, &g, &mut host, edit(&token, "identify", 1, None)).await;
    let next = call(
        &mut db,
        &g,
        &mut host,
        edit(&token, "identify", 2, Some((state(&first), true))),
    )
    .await;
    for response in [first, next] {
        let question = message(&response);
        assert!(!question.contains("982105879"));
        assert!(question.contains("820"));
    }
}
