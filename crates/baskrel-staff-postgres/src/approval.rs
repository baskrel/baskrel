//! The authenticated website owns the browser flow. MCP sees only status or
//! a one-use projection through a separate, session-bound reference.
use super::{transport::Resource, *};
use baskrel_access::{Denied, Invocation, Rejected, Request as Action, Tier, Verifier};
use baskrel_access_postgres::requests::{self as saved, Lookup, Review, Step};
use baskrel_mcp::{Registry, Reply as ToolReply};
use baskrel_passkeys::{Passkeys, RequestChallengeResponse};
use baskrel_passkeys_postgres::{Kind, Reference, Staff};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const RESULT: &str = "requests.result";

pub(super) fn result_tool() -> Value {
    json!({"name":RESULT,"description":"Check a pending approval or collect its one-use result",
           "inputSchema":{"type":"object","properties":{"reference":{"type":"string","maxLength":64}},
                          "required":["reference"],"additionalProperties":false}})
}

pub(super) fn reference(arguments: &str) -> Option<String> {
    // Incoming::parse has already rejected duplicate keys.
    let mut args = serde_json::from_str::<BTreeMap<String, String>>(arguments).ok()?;
    args.remove("reference")
        .filter(|s| args.is_empty() && s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Trusted site state. Resolve independently from the authenticated browser
/// session and StaffHost::review handoff. Never accept it as MCP input.
#[derive(Clone, Copy)]
pub struct Reviewer<'a> {
    pub current: Current,
    pub binding: [u8; 32],
    pub reference: &'a str,
}

/// Display the message as text. Keep the ceremony reference server-side.
pub struct ApprovalPrompt {
    pub message: String,
    pub options: RequestChallengeResponse,
    pub reference: Reference,
}

struct Checked<C: StoredOperation, S> {
    binding: Binding,
    review: Review<C>,
    grants: BTreeSet<C::Permission>,
    snapshot: Option<S>,
    preview: Option<C>,
}

impl<C: StoredOperation, S> Checked<C, S> {
    async fn load(
        tx: &mut Tx<'_>,
        mut binding: Binding,
        by: Lookup<'_>,
        grants: BTreeSet<C::Permission>,
        owner: bool,
        tools: &Registry<C, S>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<Self, Error> {
        let public = matches!(by, Lookup::Reference(_));
        let Binding {
            session,
            now_ms: now,
            ..
        } = binding;
        let review = saved::lookup::<C>(tx, session, by, now).await?;
        let disclosure = review.step == Step::Read && review.mutation.is_some();
        let status_only = public && (!review.approved || disclosure);
        if public && !status_only {
            saved::retire(tx, session, &review).await?;
        }
        let original = review.mutation.as_ref().unwrap_or(&review.command);
        let permission = tools
            .permitted_for(&grants, &review.name, owner)
            .ok_or(Error::Denied(Denied::Permission))?;
        let mutation = tools.is_mutation(&review.name);
        let preview = mutation && review.mutation.is_none();
        if (!preview && permission != original.permission())
            || (!mutation && review.mutation.is_some())
            || (review.step == Step::Write && review.mutation.as_ref() != Some(&review.command))
        {
            return Err(Error::Denied(Denied::Permission));
        }
        binding.command_id = (!preview).then_some(original.command_id());
        let snapshot = if status_only {
            None
        } else if public && review.step == Step::Write {
            if saved::receipt::<C>(tx, session, original.command_id()).await? != *original
                || host.receipt(tx, binding, &grants, original).await? != *original
            {
                return Err(Error::Conflict);
            }
            None
        } else {
            let snapshot = host.reload(tx, binding, original).await?;
            if host.rebuild(&snapshot, original)? != *original {
                return Err(Error::Conflict);
            }
            Some(snapshot)
        };
        let preview = if preview && let Some(snapshot) = &snapshot {
            let action = host.previewed(snapshot, original)?;
            if action.permission() != permission
                || action.command_id() == original.command_id()
                || host.disclosure(snapshot, &action)? != *original
            {
                return Err(Error::Conflict);
            }
            Some(action)
        } else {
            None
        };
        if disclosure
            && let Some(snapshot) = &snapshot
            && host.disclosure(snapshot, original)? != review.command
        {
            return Err(Error::Conflict);
        }
        Ok(Self {
            binding,
            review,
            grants,
            snapshot,
            preview,
        })
    }
}

impl<C: StoredOperation + Clone> Gateway<C>
where
    C::Permission: StoredPermission,
{
    fn reviewer(&self, reviewer: Reviewer<'_>) -> Result<Staff, Error> {
        let actor = reviewer.current.actor;
        if actor.store != self.store || !self.oauth.has_client(actor.client) {
            return Err(Error::Invalid);
        }
        let (epoch, session) = reviewer.current.key;
        let binding = Sha256::new()
            .chain_update(b"baskrel.approval.v1")
            .chain_update(reviewer.binding)
            .chain_update(epoch.to_be_bytes())
            .chain_update(session.to_be_bytes())
            .chain_update(reviewer.reference)
            .finalize()
            .into();
        Ok(Staff { actor, binding })
    }

    async fn checked<'a, S, V: Verifier>(
        &self,
        tx: &mut Tx<'_>,
        access: &'a mut Access<C, V>,
        session: Session,
        by: Lookup<'_>,
        tools: &Registry<C, S>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<(Checked<C, S>, Invocation<'a, C, V>), Error> {
        let now = (self.clock)();
        let binding = Binding {
            session,
            now_ms: now,
            command_id: None,
            policy_revision: access.policy().ok_or(Error::Invalid)?.revision(),
        };
        let owner = access.is_owner(session, now);
        let (attempt, grants) = access.admit(session, now, |grants| {
            Ok::<_, Rejected<Error>>(grants.clone())
        })?;
        let loaded = Checked::load(tx, binding, by, grants, owner, tools, host).await;
        let now = (self.clock)();
        let mut checked = match loaded {
            Ok(checked) => checked,
            Err(error) => {
                let _ =
                    attempt.finish::<Error>(now, now, |_| Err(Rejected::Hidden(Error::Missing)));
                return Err(error);
            }
        };
        checked.binding.now_ms = now;
        let review = &checked.review;
        if now >= review.expires_ms {
            attempt.expired(now);
            return Err(Error::Denied(Denied::Expired));
        }
        let (tier, mut attempt) = attempt.preflight(now, &review.command)?;
        if tier != Tier::Passkey {
            return Err(Error::Conflict);
        }
        if review.step == Step::Read {
            if let Some(action) = checked.preview.as_ref().or(review.mutation.as_ref()) {
                (_, attempt) = attempt.preflight(now, action)?;
            }
        } else if let Some(snapshot) = &checked.snapshot {
            let read = host.disclosure(snapshot, &review.command)?;
            if read.command_id() == review.command.command_id() {
                return Err(Error::Conflict);
            }
            (_, attempt) = attempt.preflight(now, &read)?;
        }
        Ok((checked, attempt))
    }

    /// Start one independent ceremony after checking current scope and terms.
    pub async fn start_approval<S>(
        &self,
        db: &mut PgConnection,
        reviewer: Reviewer<'_>,
        tools: &Registry<C, S>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<ApprovalPrompt, Error> {
        let staff = self.reviewer(reviewer)?;
        self.site
            .run(
                db,
                staff,
                async |tx, access: &mut Access<C, Passkeys>, account| {
                    let session = access.resume(staff.actor, reviewer.current.key)?;
                    let Checked {
                        binding,
                        review,
                        snapshot,
                        grants,
                        ..
                    } = self
                        .checked(
                            tx,
                            access,
                            session,
                            Lookup::Reviewer(reviewer.reference),
                            tools,
                            host,
                        )
                        .await?
                        .0;
                    let challenge = access.challenge(session, review.challenge)?;
                    let reviewed = access.review_for_approval(
                        session,
                        binding.now_ms,
                        challenge,
                        &Action::Perform(review.command.clone()),
                    )?;
                    let snapshot = snapshot.ok_or(Error::Invalid)?;
                    let message = requests::prompt_message(
                        host,
                        &snapshot,
                        &review.command,
                        review.step,
                        &review.name,
                        &grants,
                    )
                    .map_err(|_| Error::Invalid)?;
                    let (options, reference) = account
                        .start_approval(tx, reviewed, review.expires_ms)
                        .await?;
                    Ok(ApprovalPrompt {
                        message,
                        options,
                        reference,
                    })
                },
            )
            .await
    }

    /// Submit the original assertion only after explicit consent. Claim commits
    /// on an idle connection before parsing or locking any business records.
    pub async fn approve<S>(
        &self,
        db: &mut PgConnection,
        reviewer: Reviewer<'_>,
        reference: Reference,
        assertion: &[u8],
        tools: &Registry<C, S>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<(), Error> {
        let staff = self.reviewer(reviewer)?;
        let (attempt, response) = self
            .claim_assertion(db, staff, Kind::Approval, &reference, assertion)
            .await?;
        self.site
            .run(
                db,
                staff,
                async move |tx, access: &mut Access<C, Passkeys>, account| {
                    let session = access.resume(staff.actor, reviewer.current.key)?;
                    let Checked {
                        binding,
                        review,
                        snapshot,
                        ..
                    } = self
                        .checked(
                            tx,
                            access,
                            session,
                            Lookup::Reviewer(reviewer.reference),
                            tools,
                            host,
                        )
                        .await?
                        .0;
                    let challenge = access.challenge(session, review.challenge)?;
                    let proof = account.proof(challenge, attempt, response)?;
                    let confirmation = pg::Confirmation {
                        session,
                        challenge: review.challenge,
                        proof: &proof,
                        now_ms: binding.now_ms,
                        current: review.command.clone(),
                    };
                    let snapshot = snapshot.ok_or(Error::Invalid)?;
                    pg::execute(tx, access, confirmation, async |tx, permit| {
                        if review.step == Step::Write {
                            let (_, codes) = review.command.policy_terms().ok_or(Error::Invalid)?;
                            let policy_change =
                                C::catalogue().ok_or(Error::Invalid)?.iter().any(|e| {
                                    e.kind == baskrel_access::Kind::PolicyChange
                                        && codes == [e.code]
                                });
                            if policy_change {
                                policy::change(tx, host, permit, binding.now_ms).await?;
                            } else {
                                host.apply(tx, &snapshot, permit)
                                    .await
                                    .map_err(|_| Error::Invalid)?;
                            }
                        }
                        Ok(())
                    })
                    .await?;
                    let now = (self.clock)();
                    if access.synchronize_time(now) > now || now >= review.expires_ms {
                        return Err(Error::Denied(Denied::Expired));
                    }
                    if review.step == Step::Write {
                        saved::complete(tx, session, &review.command, Some(challenge), now).await?;
                    }
                    saved::approve(tx, session, &review).await
                },
            )
            .await
    }

    /// Reject from the authenticated site even if a business record changed.
    /// No claim can authorize this challenge after its removal.
    pub async fn decline(
        &self,
        db: &mut PgConnection,
        reviewer: Reviewer<'_>,
    ) -> Result<(), Error> {
        let staff = self.reviewer(reviewer)?;
        pg::run(
            db,
            self.store,
            Resource,
            async |tx, access: &mut Access<C, Resource>| {
                let session = access.resume(staff.actor, reviewer.current.key)?;
                let review = saved::lookup::<C>(
                    tx,
                    session,
                    Lookup::Reviewer(reviewer.reference),
                    access.synchronize_time((self.clock)()),
                )
                .await?;
                let challenge = access.challenge(session, review.challenge)?;
                access.reject(session, (self.clock)(), challenge)?;
                saved::retire(tx, session, &review).await?;
                if let Some(mutation) = review.mutation {
                    saved::close(tx, session, mutation.command_id()).await?;
                }
                Ok(())
            },
        )
        .await
    }

    pub(super) async fn result<'a, S>(
        &self,
        tx: &mut Tx<'_>,
        access: &'a mut Access<C, Resource>,
        session: Session,
        reference: &str,
        tools: &Registry<C, S>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<(Value, std::ops::Range<i64>, Invocation<'a, C, Resource>), Error> {
        let (
            Checked {
                binding,
                review,
                snapshot,
                grants,
                preview,
            },
            attempt,
        ) = self
            .checked(
                tx,
                access,
                session,
                Lookup::Reference(reference),
                tools,
                host,
            )
            .await?;
        let result = if !review.approved {
            ToolReply::status(json!({"status":"approval_required"}))
        } else if review.step == Step::Write {
            let mut data =
                json!({"status":"committed","command_id":review.command.command_id().to_string()});
            if host.provider_pending(tx, binding, &review.command).await? {
                data["provider"] = json!("pending");
            }
            ToolReply::status(data)
        } else if let Some(snapshot) = snapshot {
            let output = match preview {
                Some(action) => host.preview(&snapshot, &action),
                None => host.read_result(&snapshot, &review.command),
            }
            .map_err(|_| Error::Invalid)?;
            ToolReply::ready(output, &grants).result().clone()
        } else {
            ToolReply::status(json!({"status":"read_approved"}))
        };
        Ok((result, binding.now_ms..review.expires_ms, attempt))
    }
}
