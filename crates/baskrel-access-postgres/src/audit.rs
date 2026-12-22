use super::*;
use baskrel_access::{Action, Audit, Profile, Stage};

// Denial evidence must also preserve identifiers outside the store's key range.
fn profile_id(profile: Profile) -> String {
    match profile {
        Profile::Admin => "-1".to_owned(),
        Profile::Staff(id) => id.to_string(),
    }
}

pub(super) async fn append<P: StoredPermission>(
    tx: &mut Tx<'_>,
    store: u64,
    events: Vec<Audit<P>>,
    success: bool,
) -> Result<(), Error> {
    for e in events {
        let (operation, target, profile) = match e.action {
            Action::Discovery => ("discovery".to_owned(), None, None),
            Action::Profiles => ("profiles".to_owned(), None, None),
            Action::Invocation => ("invocation".to_owned(), None, None),
            Action::Throttled { attempts } => ("throttled".to_owned(), Some(attempts), None),
            Action::Review => ("review".to_owned(), None, None),
            Action::SignIn => ("sign_in".to_owned(), None, None),
            Action::SignOut => ("sign_out".to_owned(), None, None),
            Action::Switch(p) => ("switch".to_owned(), None, Some(p)),
            Action::Operation(grant, id) => (format!("operation:{}", grant.code()), Some(id), None),
            Action::Create(id) => ("create".to_owned(), Some(id), None),
            Action::Replace(id) => ("replace".to_owned(), Some(id), None),
            Action::Assign(user, p) => ("assign".to_owned(), Some(user), Some(p)),
            Action::Revoke(user, p) => ("revoke".to_owned(), Some(user), Some(p)),
            Action::Reject => ("reject".to_owned(), None, None),
        };
        let stage = match e.stage {
            Stage::Direct => "direct",
            Stage::Propose => "propose",
            Stage::Confirm => "confirm",
            Stage::Reject => "reject",
        };
        let outcome = match e.result {
            Ok(()) if success => "allowed".to_string(),
            Ok(()) => "rolled_back".to_string(),
            Err(why) => format!("denied:{why:?}"),
        };
        let insert = "INSERT INTO baskrel_access.audit (store,person,profile,client,at_ms,stage,operation,target,target_profile,challenge,outcome)
             VALUES ($1,$2::text::numeric,$3::text::numeric,$4::text::numeric,$5,$6,$7, $8::text::numeric,$9::text::numeric,$10::text::numeric,$11)";
        sqlx::query(insert)
            .bind(num(store)?)
            .bind(e.actor.person.to_string())
            .bind(profile_id(e.actor.profile))
            .bind(e.actor.client.to_string())
            .bind(e.at_ms)
            .bind(stage)
            .bind(operation)
            .bind(target.map(|id| id.to_string()))
            .bind(profile.map(profile_id))
            .bind(e.challenge.map(|v| v.1.to_string()))
            .bind(outcome)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
