//! Application-owned, short-lived input storage. Install after Core migrations.
//! Restrict to the trusted application with INSERT, SELECT and DELETE only.
//! Run the expiry sweep regularly even when the store is idle.
use super::*;
use sqlx::PgConnection;

pub async fn install_private_inputs(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query(
        "CREATE TABLE staff_private_inputs (
        store bigint NOT NULL, command bigint NOT NULL, session bigint NOT NULL,
        expires_ms bigint NOT NULL, input bytea NOT NULL, PRIMARY KEY(store,command))",
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn expire_private_inputs(tx: &mut Tx<'_>, store: u64, now_ms: i64) -> Result<(), Error> {
    sqlx::query("DELETE FROM staff_private_inputs WHERE store=$1 AND expires_ms<=$2")
        .bind(i64::try_from(store)?)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn stage(
    tx: &mut Tx<'_>,
    binding: Binding,
    snapshot: &Snapshot,
) -> Result<(), Error> {
    let c = &snapshot.command;
    expire_private_inputs(tx, c.actor.0, binding.now_ms).await?;
    // A plain preview only needs private state when disclosure is protected.
    let preview = c.mutation() && binding.command_id.is_none();
    let effects: Vec<_> = c
        .effects
        .iter()
        .filter(|&&code| !preview || code != c.action)
        .copied()
        .map(i64::from)
        .collect();
    let fixed = !preview && matches!(c.grant(), Grant::Orders(CancelCommitted | Refund));
    sqlx::query(
        "INSERT INTO staff_private_inputs(store,command,session,expires_ms,input)
        SELECT store,$2,$3,$4,$5 FROM baskrel_access.policies
        WHERE store=$1 AND ($6 OR ask && $7 OR passkey && $7)",
    )
    .bind(i64::try_from(c.actor.0)?)
    .bind(i64::try_from(c.id)?)
    .bind(i64::try_from(binding.session.key().1)?)
    .bind(
        binding
            .session
            .expires_ms()
            .min(binding.now_ms.saturating_add(120_000)),
    )
    .bind(&snapshot.input)
    .bind(fixed)
    .bind(effects)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn remove(tx: &mut Tx<'_>, c: &Command) -> Result<(), Error> {
    sqlx::query("DELETE FROM staff_private_inputs WHERE store=$1 AND command=$2")
        .bind(i64::try_from(c.actor.0)?)
        .bind(i64::try_from(c.id)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn reload(
    tx: &mut Tx<'_>,
    binding: Binding,
    c: &Command,
    store: &Store<'_>,
) -> Result<Snapshot, Error> {
    let actor = binding.session.actor();
    // StaffHost::reload runs under the same authority lock, before preflight.
    let codes: Vec<i64> = sqlx::query_scalar(
        "SELECT grants FROM baskrel_access.profiles WHERE store=$1 AND profile=$2",
    )
    .bind(i64::try_from(actor.store)?)
    .bind(actor_id(actor).3)
    .fetch_one(&mut **tx)
    .await?;
    let grants = codes
        .into_iter()
        .map(|code| Grant::from_code(code.try_into()?).ok_or(Error::Invalid))
        .collect::<Result<_, _>>()?;
    if c.policy != binding.policy_revision || !c.in_scope(actor, &grants) {
        return Err(Error::Missing);
    }
    // The authority lock serializes approval. Inputs are immutable, checked
    // for expiry and authenticated below. A row lock would require UPDATE.
    let input: Vec<u8> = sqlx::query_scalar(
        "SELECT input FROM staff_private_inputs
         WHERE store=$1 AND command=$2 AND session=$3 AND expires_ms>$4",
    )
    .bind(i64::try_from(actor.store)?)
    .bind((c.id & !READ) as i64)
    .bind(i64::try_from(binding.session.key().1)?)
    .bind(binding.now_ms)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    if mac(store.key, (&input, c.id & !READ))? != c.input {
        return Err(Error::Conflict);
    }
    let (name, args): (String, Value) =
        serde_json::from_slice(&input).map_err(|_| Error::Invalid)?;
    let tools = registry().map_err(|_| Error::Invalid)?;
    let call = tools
        .select(&grants, &name, &args.to_string())
        .map_err(|_| Error::Missing)?;
    store
        .prepare(
            tx,
            binding,
            &grants,
            (&name, call.arguments()),
            c.id & !READ,
            Some(c),
        )
        .await
}
