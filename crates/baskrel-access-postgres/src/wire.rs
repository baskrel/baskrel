use super::*;
use baskrel_access::{Change, Profile};
use std::collections::BTreeSet;

pub(super) fn num(value: u64) -> Result<i64, Error> {
    Ok(value.try_into()?)
}
pub(super) fn code(p: Profile) -> Result<i64, Error> {
    match p {
        Profile::Admin => Ok(-1),
        Profile::Staff(id) => num(id),
    }
}
pub(super) fn profile(id: i64) -> Result<Profile, Error> {
    Ok(if id == -1 {
        Profile::Admin
    } else {
        Profile::Staff(id.try_into()?)
    })
}

pub(super) fn encode<C: StoredOperation>(c: &C) -> Result<Vec<u8>, Error> {
    let bytes = c.encode();
    let decoded = C::decode(&bytes).ok_or(Error::Invalid)?;
    if decoded != *c
        || decoded.command_id() != c.command_id()
        || decoded.policy_terms() != c.policy_terms()
    {
        return Err(Error::Invalid);
    }
    Ok(bytes)
}
pub(super) fn decode<C: StoredOperation>(bytes: &[u8]) -> Result<C, Error> {
    let command = C::decode(bytes).ok_or(Error::Invalid)?;
    if command.encode() != bytes {
        return Err(Error::Invalid);
    }
    Ok(command)
}
pub(super) fn grants<P: StoredPermission>(set: &BTreeSet<P>) -> Result<Vec<i64>, Error> {
    set.iter()
        .map(|&p| {
            let n = p.code();
            if P::from_code(n) != Some(p) {
                return Err(Error::Invalid);
            }
            Ok(i64::from(n))
        })
        .collect()
}
pub(super) fn permissions<P: StoredPermission>(ids: Vec<i64>) -> Result<BTreeSet<P>, Error> {
    let mut set = BTreeSet::new();
    for id in ids {
        let value = P::from_code(id.try_into()?).ok_or(Error::Invalid)?;
        if i64::from(value.code()) != id || !set.insert(value) {
            return Err(Error::Invalid);
        }
    }
    Ok(set)
}

#[derive(sqlx::FromRow)]
pub(super) struct Proposal {
    pub serial: i64,
    pub session: i64,
    pub expires_ms: i64,
    kind: String,
    profile: Option<i64>,
    person: Option<i64>,
    grants: Option<Vec<i64>>,
    terms: Option<Vec<u8>>,
}
impl Proposal {
    pub fn decode<C: StoredOperation>(self) -> Result<Request<C>, Error>
    where
        C::Permission: StoredPermission,
    {
        let request = match (
            self.kind.as_str(),
            self.profile,
            self.person,
            self.grants,
            self.terms,
        ) {
            ("perform", None, None, None, Some(bytes)) => Request::Perform(decode(&bytes)?),
            ("switch", Some(p), None, None, None) => Request::Switch(profile(p)?),
            ("assign", Some(p), Some(u), None, None) => {
                Request::Manage(Change::Assign(u.try_into()?, profile(p)?))
            }
            ("revoke", Some(p), Some(u), None, None) => {
                Request::Manage(Change::Revoke(u.try_into()?, profile(p)?))
            }
            ("create", Some(p), None, Some(ids), None) => {
                Request::Manage(Change::Create(p.try_into()?, permissions(ids)?))
            }
            ("replace", Some(p), None, Some(ids), None) => {
                Request::Manage(Change::Replace(p.try_into()?, permissions(ids)?))
            }
            _ => return Err(Error::Invalid),
        };
        Ok(request)
    }
}
pub(super) async fn insert_request<C: StoredOperation>(
    tx: &mut Tx<'_>,
    store: i64,
    id: u64,
    (sid, end, request): &(u64, i64, Request<C>),
) -> Result<(), Error>
where
    C::Permission: StoredPermission,
{
    let (kind, p, u, g, terms) = match request {
        Request::Perform(c) => ("perform", None, None, None, Some(encode(c)?)),
        Request::Switch(p) => ("switch", Some(code(*p)?), None, None, None),
        Request::Manage(change) => match change {
            Change::Assign(u, p) => ("assign", Some(code(*p)?), Some(num(*u)?), None, None),
            Change::Revoke(u, p) => ("revoke", Some(code(*p)?), Some(num(*u)?), None, None),
            Change::Create(id, g) => ("create", Some(num(*id)?), None, Some(grants(g)?), None),
            Change::Replace(id, g) => ("replace", Some(num(*id)?), None, Some(grants(g)?), None),
        },
    };
    let insert = "INSERT INTO baskrel_access.pending(store,serial,session,expires_ms,kind,profile,person,grants,terms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)";
    sqlx::query(insert)
        .bind(store)
        .bind(num(id)?)
        .bind(num(*sid)?)
        .bind(end)
        .bind(kind)
        .bind(p)
        .bind(u)
        .bind(g)
        .bind(terms)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
