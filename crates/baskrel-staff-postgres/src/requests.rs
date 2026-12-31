//! One authenticated admission per call, including retries and form responses.
use super::{transport::Resource, *};
use baskrel_access::{Authorized, Challenge, Denied, Dispatch, Invocation, Rejected, Tier};
use baskrel_access_postgres::requests::{self as saved, Claim, Lookup, Prompt, Review, Step};
use baskrel_mcp::{Arguments, Error as ToolError, Output, Registry, Reply as ToolReply, Selection};
use baskrel_mcp_http::{Method, Rpc};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub struct Binding {
    pub session: Session,
    pub policy_revision: u64,
    pub command_id: Option<u64>,
    pub now_ms: i64,
}

/// Trusted application callbacks inside the store transaction. Never perform
/// external I/O. Store private payloads only behind immutable, expiring references.
#[allow(async_fn_in_trait)]
pub trait StaffHost<C: StoredOperation, S> {
    /// Return only the policy variant embedded in this exact host command.
    /// Policy changes run inside the gateway's independent execution callback.
    fn policy_command(_command: &C) -> Option<&policy::PolicyCommand> {
        None
    }

    async fn load(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<C::Permission>,
        name: &str,
        args: &Arguments,
    ) -> Result<S, Error>;

    /// Return the complete permitted projection. Refuse incomplete material terms.
    fn preview(&self, snapshot: &S, command: &C) -> Result<Output<C::Permission>, ToolError>;

    /// Pure projection for one-use delivery of an approved standalone read.
    /// Share this with apply when the final read differs from its preview.
    /// Bind the entire projection and any erasure markers in command equality.
    fn read_result(&self, snapshot: &S, command: &C) -> Result<Output<C::Permission>, ToolError> {
        self.preview(snapshot, command)
    }

    /// Consume the exact permit for a final read or local mutation. The gateway
    /// filters read projections by grant and returns only a receipt for writes.
    async fn apply(
        &mut self,
        tx: &mut Tx<'_>,
        snapshot: &S,
        permit: Authorized<C>,
    ) -> Result<Output<C::Permission>, ToolError>;

    async fn reload(&mut self, tx: &mut Tx<'_>, binding: Binding, command: &C) -> Result<S, Error>;
    fn rebuild(&self, snapshot: &S, original: &C) -> Result<C, Error>;

    /// Bind every field to an independent read action and ID, including the
    /// exact mutation terms and versions. Rebuild this from the same snapshot.
    fn disclosure(&self, _snapshot: &S, _mutation: &C) -> Result<C, Error> {
        Err(Error::Invalid)
    }

    /// Recover the precise underlying action of a standalone protected preview
    /// from its disclosure and current records, without retaining raw arguments.
    fn previewed(&self, _snapshot: &S, _disclosure: &C) -> Result<C, Error> {
        Err(Error::Invalid)
    }

    /// Check today's record scope without requiring the original version to
    /// still be current. Return the original command with the live policy revision.
    async fn receipt(
        &mut self,
        _tx: &mut Tx<'_>,
        _binding: Binding,
        _grants: &BTreeSet<C::Permission>,
        _original: &C,
    ) -> Result<C, Error> {
        Err(Error::Invalid)
    }

    /// Report only a pending provider outcome supported by current local evidence.
    /// False omits provider status and makes no claim about settlement.
    async fn provider_pending(
        &mut self,
        _tx: &mut Tx<'_>,
        _binding: Binding,
        _command: &C,
    ) -> Result<bool, Error> {
        Ok(false)
    }

    /// Supply the store-wide allocator here when IDs share a business ledger.
    async fn allocate(&mut self, _tx: &mut Tx<'_>) -> Result<u64, Error> {
        random_id()
    }

    /// Save the independent website's private handoff under the original session.
    async fn review(
        &mut self,
        _tx: &mut Tx<'_>,
        _binding: Binding,
        _reference: &str,
    ) -> Result<(), Error> {
        Err(Error::Invalid)
    }

    /// Supply only identifying context already visible before read approval.
    /// Never assume the command's internal target is a public identifier.
    fn read_summary(&self, _snapshot: &S, _command: &C) -> Result<String, ToolError> {
        Err(ToolError::Unavailable)
    }

    /// Only server-written terms belong in an instruction. Hosts with text
    /// fields must supply a safe, exact summary from the authorized projection.
    fn summary(&self, projection: &Value) -> Result<String, ToolError> {
        let fields = projection.as_object().ok_or(ToolError::Unavailable)?;
        if fields.is_empty() || fields.values().any(|v| !v.is_number() && !v.is_boolean()) {
            return Err(ToolError::Unavailable);
        }
        Ok(projection.to_string())
    }
}

enum Answer {
    Form(String, String),
    Complete(Value),
}
impl Answer {
    fn committed(command_id: u64) -> Self {
        Self::Complete(ToolReply::status(
            json!({"status":"committed","command_id":command_id.to_string()}),
        ))
    }
}

enum Failure {
    Tool(ToolError),
    Unsupported,
    Expired,
}
impl From<ToolError> for Failure {
    fn from(e: ToolError) -> Self {
        Self::Tool(e)
    }
}
impl From<Denied> for Failure {
    fn from(e: Denied) -> Self {
        Self::Tool(ToolError::Denied(e))
    }
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        match e {
            Error::Denied(reason) => reason.into(),
            Error::Conflict | Error::Missing | Error::Invalid => Denied::Mismatch.into(),
            _ => ToolError::Unavailable.into(),
        }
    }
}

impl<C: StoredOperation + Clone> Gateway<C>
where
    C::Permission: StoredPermission,
{
    /// Serve an adopted policy. The gateway reserves `requests.result`.
    /// Omit that name from the host registry. A committed receipt acknowledges
    /// only the local transaction. Provider outcomes require a separate lookup.
    pub async fn mcp_with_policy<S, H: StaffHost<C, S>>(
        &self,
        db: &mut PgConnection,
        request: Request<Vec<u8>>,
        tools: &Registry<C, S>,
        host: &mut H,
    ) -> Reply {
        let mut rejection = None;
        let result = self
            .handle(
                db,
                request,
                tools,
                true,
                async |tx, access, session, now_ms, deadline, rpc| {
                    let Method::Call { name, arguments } = rpc.method() else {
                        return Err(Error::Invalid);
                    };
                    if name == approval::RESULT {
                        let Some(reference) =
                            approval::reference(arguments).filter(|_| rpc.answer().is_none())
                        else {
                            let _ = access.dispatch(session, now_ms, now_ms, |_| {
                                Err(Rejected::Invalid(ToolError::InvalidArguments))
                            });
                            return Ok(rpc.error(ToolError::InvalidArguments));
                        };
                        let result = self
                            .result(tx, access, session, &reference, tools, host)
                            .await;
                        let now = (self.clock)();
                        let result = result.and_then(|(data, valid, attempt)| {
                            if now >= deadline || !valid.contains(&now) {
                                attempt.expired(now);
                                return Err(Error::Denied(Denied::Expired));
                            }
                            Ok(data)
                        });
                        let floor = access.synchronize_time(now);
                        if now >= deadline || now < floor {
                            rejection = Some(self.endpoint.unauthorized());
                            return Err(Error::Conflict);
                        }
                        return match result {
                            Ok(data) => Ok(rpc.success(data)),
                            Err(e @ Error::Database(_)) => Err(e),
                            // Commit a stale delivery's retirement without releasing data.
                            Err(_) => Ok(rpc.error(ToolError::Denied(Denied::Mismatch))),
                        };
                    }
                    let binding = Binding {
                        session,
                        now_ms,
                        command_id: None,
                        policy_revision: access.policy().ok_or(Error::Invalid)?.revision(),
                    };
                    let owner = access.is_owner(session, now_ms);
                    let select = |grants: &BTreeSet<C::Permission>| {
                        let selected = tools.select_for(grants, name, arguments, owner)?;
                        let input = selected
                            .arguments()
                            .canonical(selected.name())
                            .map_err(Rejected::Invalid)?;
                        Ok::<_, Rejected<ToolError>>((selected, input))
                    };
                    let rpc_id = rpc.id().to_string();
                    let mut expires_ms = session.expires_ms().min(now_ms.saturating_add(120_000));
                    let reply = if let Some((reference, false)) = rpc.answer() {
                        self.decline_ask(tx, access, binding, reference, |review, grants, now| {
                            expires_ms = review.expires_ms;
                            if now >= deadline || now >= expires_ms {
                                return Err(Denied::Expired);
                            }
                            let (selection, input) = select(grants).map_err(|e| match e {
                                Rejected::Hidden(_) => Denied::Permission,
                                Rejected::Invalid(_) => Denied::InvalidRequest,
                            })?;
                            let mode = selection
                                .arguments()
                                .mutation()
                                .map_err(|_| Denied::InvalidRequest)?;
                            if review.mutation.is_some() != matches!(mode, Some((false, _))) {
                                return Err(Denied::Mismatch);
                            }
                            review
                                .check_answer(name, &input, rpc_id.as_bytes())
                                .map_err(|_| Denied::Mismatch)
                        })
                        .await
                    } else {
                        let (attempt, mut call) = match access.admit(session, now_ms, |grants| {
                            let (selection, input) = select(grants)?;
                            Ok::<_, Rejected<ToolError>>(Work {
                                gateway: self,
                                binding,
                                deadline,
                                selection,
                                grants: grants.clone(),
                                rpc: &rpc,
                                input,
                                rpc_id,
                                expires_ms,
                            })
                        }) {
                            Ok(selected) => selected,
                            Err(e) => return Ok(rpc.error(e)),
                        };
                        let reply = call.run(tx, attempt, host).await;
                        expires_ms = call.expires_ms;
                        reply
                    };
                    let now = (self.clock)();
                    let floor = access.synchronize_time(now);
                    let reply = if now >= deadline || now < floor {
                        Err(Failure::Expired)
                    } else if now >= expires_ms {
                        Err(Failure::Tool(ToolError::Denied(Denied::Expired)))
                    } else {
                        reply
                    };
                    match reply {
                        Ok(Answer::Form(reference, message)) => Ok(rpc.ask(&reference, &message)),
                        Ok(Answer::Complete(data)) => Ok(rpc.success(data)),
                        Err(failure) => {
                            rejection = Some(match failure {
                                Failure::Unsupported => rpc.ask("", ""),
                                Failure::Expired => self.endpoint.unauthorized(),
                                Failure::Tool(e) => rpc.error(e),
                            });
                            // run rolls back the work and authority snapshot while
                            // retaining admission, elapsed time and denial evidence.
                            Err(Error::Conflict)
                        }
                    }
                },
            )
            .await;
        match result {
            Ok(reply) => reply,
            Err(Error::Conflict) => rejection.unwrap_or_else(|| self.endpoint.unavailable()),
            Err(_) => self.endpoint.unavailable(),
        }
    }

    async fn decline_ask(
        &self,
        tx: &mut Tx<'_>,
        access: &mut Access<C, Resource>,
        binding: Binding,
        reference: &str,
        validate: impl FnOnce(&Review<C>, &BTreeSet<C::Permission>, i64) -> Result<(), Denied>,
    ) -> Result<Answer, Failure> {
        let Binding {
            session, now_ms, ..
        } = binding;
        let review = saved::lookup::<C>(tx, session, Lookup::Reference(reference), now_ms).await;
        let now = (self.clock)();
        let (challenge, review) =
            match review.and_then(|r| Ok((access.challenge(session, r.challenge)?, r))) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = access.dispatch(session, now, now, |_| {
                        Err(Rejected::Invalid(ToolError::InvalidArguments))
                    });
                    return Err(e.into());
                }
            };
        access.decline_if(session, now, challenge, &review.command, |grants| {
            validate(&review, grants, now)
        })?;
        saved::retire(tx, session, &review).await?;
        if let Some(mutation) = review.mutation {
            saved::close(tx, session, mutation.command_id()).await?;
        }
        Ok(Answer::Complete(ToolReply::status(
            json!({"status":"declined"}),
        )))
    }
}

struct Work<'a, C: StoredOperation, S> {
    gateway: &'a Gateway<C>,
    binding: Binding,
    deadline: i64,
    expires_ms: i64,
    selection: Selection<'a, C, S>,
    grants: BTreeSet<C::Permission>,
    rpc: &'a Rpc,
    input: Vec<u8>,
    rpc_id: String,
}

enum Loaded<C, S> {
    Receipt(C),
    Live(S, C, Option<Review<C>>),
}

pub(super) fn random_id() -> Result<u64, Error> {
    let id = getrandom::u64().map_err(|_| Error::Invalid)? & i64::MAX as u64;
    if id == 0 {
        return Err(Error::Invalid);
    }
    Ok(id)
}

fn reference() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Invalid)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl<C: StoredOperation + Clone, S> Work<'_, C, S> {
    async fn load(
        &mut self,
        tx: &mut Tx<'_>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<Loaded<C, S>, Failure> {
        let Binding {
            session, now_ms, ..
        } = self.binding;
        let args = self.selection.arguments();
        let mode = args.mutation()?;
        let name = self.selection.name();
        let review = if let Some((reference, _)) = self.rpc.answer() {
            let review =
                saved::lookup::<C>(tx, session, Lookup::Reference(reference), now_ms).await?;
            review.check_answer(name, &self.input, self.rpc_id.as_bytes())?;
            Some(review)
        } else if let Some((false, key)) = mode {
            match saved::begin(tx, session, key, &self.input, now_ms, async |tx| {
                host.allocate(tx).await
            })
            .await?
            {
                Claim::New(id) => {
                    self.binding.command_id = Some(id);
                    None
                }
                Claim::Pending(id) => {
                    Some(saved::lookup::<C>(tx, session, Lookup::Mutation(id), now_ms).await?)
                }
                Claim::Closed(_) => return Err(Error::Conflict.into()),
                Claim::Completed(id) => {
                    self.binding.command_id = Some(id);
                    let original = saved::receipt::<C>(tx, session, id).await?;
                    let current = host
                        .receipt(tx, self.binding, &self.grants, &original)
                        .await?;
                    if current.command_id() != id
                        || current.target() != original.target()
                        || current.permission() != self.selection.permission()
                        || current.permission() != original.permission()
                        || current.policy_terms().map(|v| v.1)
                            != original.policy_terms().map(|v| v.1)
                    {
                        return Err(Error::Conflict.into());
                    }
                    return Ok(Loaded::Receipt(current));
                }
            }
        } else {
            None
        };

        if let Some(r) = review {
            if r.name != name || r.mutation.is_some() != matches!(mode, Some((false, _))) {
                return Err(Error::Conflict.into());
            }
            self.expires_ms = r.expires_ms;
            let preview = matches!(mode, Some((true, _)));
            let original = r.mutation.as_ref().unwrap_or(&r.command);
            self.binding.command_id = (!preview).then_some(original.command_id());
            let snapshot = host.reload(tx, self.binding, original).await?;
            let mut command = host.rebuild(&snapshot, original)?;
            if command != *original {
                return Err(Error::Conflict.into());
            }
            if preview {
                command = host.previewed(&snapshot, original)?;
            }
            if command.permission() != self.selection.permission() {
                return Err(Error::Conflict.into());
            }
            return Ok(Loaded::Live(snapshot, command, Some(r)));
        }
        let snapshot = host
            .load(tx, self.binding, &self.grants, name, args)
            .await?;
        let command = self.selection.prepare(&snapshot)?;
        if self
            .binding
            .command_id
            .is_some_and(|id| command.command_id() != id)
        {
            return Err(Error::Conflict.into());
        }
        Ok(Loaded::Live(snapshot, command, None))
    }

    async fn run(
        &mut self,
        tx: &mut Tx<'_>,
        attempt: Invocation<'_, C, Resource>,
        host: &mut impl StaffHost<C, S>,
    ) -> Result<Answer, Failure> {
        let loaded = self.load(tx, host).await;
        let now = (self.gateway.clock)();
        self.binding.now_ms = now;
        if now >= self.deadline || now >= self.expires_ms {
            attempt.expired(now);
            return Err(Failure::Expired);
        }
        let (snapshot, command, review) = match loaded {
            Ok(Loaded::Receipt(command)) => {
                let _ = attempt.preflight(now, &command)?;
                return Ok(Answer::committed(command.command_id()));
            }
            Ok(Loaded::Live(s, c, r)) => (s, c, r),
            Err(e) => {
                let _ = attempt.finish(now, self.expires_ms, |_| {
                    Err(Rejected::Invalid(ToolError::InvalidArguments))
                });
                return Err(e);
            }
        };
        self.decide(tx, attempt, host, snapshot, command, review)
            .await
    }

    async fn decide(
        &self,
        tx: &mut Tx<'_>,
        attempt: Invocation<'_, C, Resource>,
        host: &mut impl StaffHost<C, S>,
        snapshot: S,
        command: C,
        review: Option<Review<C>>,
    ) -> Result<Answer, Failure> {
        let now = self.binding.now_ms;
        let (tier, attempt) = attempt.preflight(now, &command)?;
        let mode = self.selection.arguments().mutation()?;
        let write = matches!(mode, Some((false, _)));
        let session = self.binding.session;
        if write && tier == Tier::Ask && !self.rpc.supports_form() {
            return Err(Failure::Unsupported);
        }
        let (read, read_tier, mut attempt) = if mode.is_some() && (!write || tier != Tier::Routine)
        {
            let read = host.disclosure(&snapshot, &command)?;
            if read.command_id() == command.command_id() {
                return Err(Error::Invalid.into());
            }
            let (tier, attempt) = attempt.preflight(now, &read)?;
            (read, tier, attempt)
        } else {
            (command.clone(), tier, attempt)
        };

        let mut step = if write && read_tier == Tier::Routine {
            Step::Write
        } else {
            Step::Read
        };
        if let Some(r) = &review {
            let current = match r.step {
                Step::Read => &read,
                Step::Write if write => &command,
                _ => return Err(Error::Conflict.into()),
            };
            if r.command != *current {
                return Err(Error::Conflict.into());
            }
            if let Some((_, true)) = self.rpc.answer() {
                let (permit, challenge, next) =
                    attempt.answer(now, r.challenge, current.clone(), true)?;
                let permit = permit.ok_or(Error::Invalid)?;
                saved::retire(tx, session, r).await?;
                if r.step == Step::Write || mode.is_none() {
                    return self
                        .apply(
                            tx,
                            host,
                            &snapshot,
                            write.then_some(&command),
                            permit,
                            Some(challenge),
                        )
                        .await;
                }
                attempt = next;
                if !write {
                    return Ok(self.project(host.preview(&snapshot, &command)?));
                }
            } else if r.approved {
                if r.step != Step::Read || !write || read_tier != Tier::Passkey {
                    return Err(Error::Conflict.into());
                }
                saved::retire(tx, session, r).await?;
            } else {
                let tier = if r.step == Step::Write {
                    tier
                } else {
                    read_tier
                };
                let answer =
                    self.prompt(host, &snapshot, current, r.step, tier, r.reference.clone())?;
                if tier == Tier::Ask {
                    saved::reissue(tx, session, r, self.rpc_id.as_bytes()).await?;
                }
                return Ok(answer);
            }
            if tier == Tier::Routine {
                return Err(Error::Conflict.into());
            }
            step = Step::Write;
        }
        let (current, tier) = match step {
            Step::Read => (&read, read_tier),
            Step::Write => (&command, tier),
        };
        if tier == Tier::Ask && !self.rpc.supports_form() {
            return Err(Failure::Unsupported);
        }
        if matches!(mode, Some((true, _))) && tier == Tier::Routine {
            return Ok(self.project(host.preview(&snapshot, &command)?));
        }
        match attempt.finish::<ToolError>(now, self.expires_ms, |_| Ok(current.clone()))? {
            Dispatch::Routine(permit, _) => {
                self.apply(tx, host, &snapshot, write.then_some(&command), permit, None)
                    .await
            }
            Dispatch::Pending(challenge) => {
                let public = reference()?;
                let reviewer = (tier == Tier::Passkey).then(reference).transpose()?;
                saved::stage(
                    tx,
                    session,
                    now,
                    Prompt {
                        challenge,
                        command: current,
                        name: self.selection.name(),
                        input: &self.input,
                        rpc_id: self.rpc_id.as_bytes(),
                        step,
                        mutation: write.then_some(&command),
                        reference: &public,
                        reviewer: reviewer.as_deref(),
                        expires_ms: self.expires_ms,
                    },
                )
                .await?;
                if let Some(private) = reviewer {
                    host.review(tx, self.binding, &private).await?
                }
                self.prompt(host, &snapshot, current, step, tier, public)
            }
        }
    }

    fn project(&self, output: Output<C::Permission>) -> Answer {
        let reply = ToolReply::ready(output, &self.grants);
        Answer::Complete(reply.result().clone())
    }

    fn prompt(
        &self,
        host: &impl StaffHost<C, S>,
        snapshot: &S,
        command: &C,
        step: Step,
        tier: Tier,
        reference: String,
    ) -> Result<Answer, Failure> {
        if tier == Tier::Passkey {
            return Ok(Answer::Complete(ToolReply::status(
                json!({"status":"approval_required","reference":reference}),
            )));
        }
        if tier != Tier::Ask {
            return Err(Error::Conflict.into());
        }
        if !self.rpc.supports_form() {
            return Err(Failure::Unsupported);
        }
        let message = prompt_message(
            host,
            snapshot,
            command,
            step,
            self.selection.name(),
            &self.grants,
        )?;
        Ok(Answer::Form(reference, message))
    }

    async fn apply(
        &self,
        tx: &mut Tx<'_>,
        host: &mut impl StaffHost<C, S>,
        snapshot: &S,
        mutation: Option<&C>,
        permit: Authorized<C>,
        challenge: Option<Challenge>,
    ) -> Result<Answer, Failure> {
        let output = host.apply(tx, snapshot, permit).await?;
        let Some(command) = mutation else {
            return Ok(self.project(output));
        };
        saved::complete(
            tx,
            self.binding.session,
            command,
            challenge,
            self.binding.now_ms,
        )
        .await?;
        Ok(Answer::committed(command.command_id()))
    }
}

pub(super) fn prompt_message<C: StoredOperation, S, H: StaffHost<C, S>>(
    host: &H,
    snapshot: &S,
    command: &C,
    step: Step,
    name: &str,
    grants: &BTreeSet<C::Permission>,
) -> Result<String, ToolError> {
    if let Some(policy) = H::policy_command(command) {
        let action = if step == Step::Write { "Apply" } else { "Show" };
        return Ok(format!("{action} {name}? {}", policy.summary()));
    }
    let (action, summary) = match step {
        Step::Read => ("Show", host.read_summary(snapshot, command)?),
        Step::Write => {
            let output = ToolReply::ready(host.preview(snapshot, command)?, grants);
            (
                "Apply",
                host.summary(&output.result()["structuredContent"])?,
            )
        }
    };
    if summary.trim().is_empty() {
        return Err(ToolError::Unavailable);
    }
    Ok(format!("{action} {name}? {summary}"))
}
