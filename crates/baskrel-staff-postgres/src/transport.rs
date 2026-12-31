use super::*;
use baskrel_access::{Actor, Authorized, Challenge, Rejected, Verifier};
use baskrel_mcp::{Error as ToolError, Output, Registry, Staff};
use baskrel_mcp_http::{Method, Rpc};
use sqlx::Acquire;

// No proof value can be constructed at this boundary.
pub(super) struct Resource;
impl Verifier for Resource {
    type Proof = std::convert::Infallible;
    fn verify(&self, _: Challenge, proof: &Self::Proof) -> bool {
        match *proof {}
    }
}

impl<C: StoredOperation> Gateway<C>
where
    C::Permission: StoredPermission,
{
    /// Load a read-only snapshot under the staff lock. Project only authorized
    /// routine results. Persist the independent confirmation handoff under the
    /// same transaction. No network calls or customer-facing output before commit.
    pub async fn mcp<S>(
        &self,
        db: &mut PgConnection,
        request: Request<Vec<u8>>,
        tools: &Registry<C, S>,
        load: impl AsyncFnOnce(
            &mut Tx<'_>,
            Actor,
            &'static str,
            &baskrel_mcp::Arguments,
        ) -> Result<S, Error>,
        read: impl FnOnce(&S, Authorized<C>) -> Result<Output<C::Permission>, ToolError>,
        pending: impl AsyncFnOnce(&mut Tx<'_>, Challenge) -> Result<(), Error>,
    ) -> Reply {
        self.mcp_transactional(
            db,
            request,
            tools,
            load,
            async move |_, _, snapshot, permit| read(snapshot, permit),
            async move |tx, _, _, challenge| pending(tx, challenge).await,
        )
        .await
    }

    /// Execute local projection writes (e.g., issuing a scoped preview) or
    /// persist a proposal alongside its authority record. Roll back any failed
    /// projection even when the failure is an ordinary tool rejection.
    pub async fn mcp_transactional<S>(
        &self,
        db: &mut PgConnection,
        request: Request<Vec<u8>>,
        tools: &Registry<C, S>,
        load: impl AsyncFnOnce(
            &mut Tx<'_>,
            Actor,
            &'static str,
            &baskrel_mcp::Arguments,
        ) -> Result<S, Error>,
        read: impl AsyncFnOnce(
            &mut Tx<'_>,
            Session,
            &S,
            Authorized<C>,
        ) -> Result<Output<C::Permission>, ToolError>,
        pending: impl AsyncFnOnce(&mut Tx<'_>, Session, &S, Challenge) -> Result<(), Error>,
    ) -> Reply {
        self.handle(
            db,
            request,
            tools,
            false,
            async move |tx, a, session, now_ms, deadline, rpc| {
                let Method::Call { name, arguments } = rpc.method() else {
                    return Err(Error::Invalid);
                };
                let call = match tools.begin(staff(a, session, now_ms), name, arguments) {
                    Ok(call) => call,
                    Err(e) => return Ok(rpc.error(e)),
                };
                let snapshot = load(tx, session.actor(), call.name(), call.arguments()).await?;
                let now = (self.clock)();
                if now >= deadline {
                    call.expired(now);
                    return Ok(self.endpoint.unauthorized());
                }
                let reply = call
                    .complete_async(now, &snapshot, async |permit| {
                        // A routine tool rejection still commits admission and audit.
                        // Keep its partial artifacts out of that commit.
                        let mut savepoint = tx.begin().await.map_err(|_| ToolError::Unavailable)?;
                        let result = read(&mut savepoint, session, &snapshot, permit).await;
                        if result.is_ok() {
                            savepoint.commit().await
                        } else {
                            savepoint.rollback().await
                        }
                        .map_err(|_| ToolError::Unavailable)?;
                        result
                    })
                    .await;
                if (self.clock)() >= deadline {
                    return Err(Error::Invalid);
                }
                let outcome = match reply {
                    Ok(reply) => {
                        if let Some(c) = reply.challenge() {
                            pending(tx, session, &snapshot, c).await?;
                        }
                        Ok(reply.result().clone())
                    }
                    Err(ToolError::Unavailable) => return Err(Error::Invalid),
                    Err(error) => Err(error),
                };
                Ok(match outcome {
                    Ok(value) => rpc.success(value),
                    Err(e) => rpc.error(e),
                })
            },
        )
        .await
        .unwrap_or_else(|_| self.endpoint.unavailable())
    }

    pub(super) async fn handle<S>(
        &self,
        db: &mut PgConnection,
        request: Request<Vec<u8>>,
        tools: &Registry<C, S>,
        policy: bool,
        invoke: impl AsyncFnOnce(
            &mut Tx<'_>,
            &mut Access<C, Resource>,
            Session,
            i64,
            i64,
            Rpc,
        ) -> Result<Reply, Error>,
    ) -> Result<Reply, Error> {
        let incoming = match self.endpoint.receive(request) {
            Ok(r) => r,
            Err(r) => return Ok(r),
        };
        pg::run(
            db,
            self.store,
            Resource,
            async move |tx, a: &mut Access<C, Resource>| {
                let scope = self.scope();
                let Some((session, deadline)) =
                    grants::authenticate_until(tx, a, scope, incoming.token()).await?
                else {
                    return Ok(self.endpoint.unauthorized());
                };
                if !self.oauth.has_client(session.actor().client) {
                    return Ok(self.endpoint.unauthorized());
                }
                let parsed = if policy {
                    incoming.parse_with_forms()
                } else {
                    incoming.parse()
                };
                let rpc = match parsed {
                    Ok(r) => r,
                    Err(r) => {
                        // Charge and audit an authenticated, malformed invocation without
                        // storing any of the submitted envelope.
                        let _ = a.dispatch(session, scope.now_ms, scope.now_ms, |_| {
                            Err(Rejected::Invalid(ToolError::InvalidArguments))
                        });
                        return Ok(r);
                    }
                };
                if a.policy().is_some() != policy {
                    let _ = a.dispatch(session, scope.now_ms, scope.now_ms, |_| {
                        Err(Rejected::Invalid(ToolError::InvalidArguments))
                    });
                    return Ok(rpc.error(ToolError::InvalidArguments));
                }
                match rpc.method() {
                    Method::Discover => Ok(match a.discover(session, scope.now_ms) {
                        Ok(_) => rpc.discover(),
                        Err(reason) => rpc.error(ToolError::Denied(reason)),
                    }),
                    Method::List => Ok(match tools.list(staff(a, session, scope.now_ms)) {
                        Ok(mut value) => {
                            if policy {
                                let list = value["tools"].as_array_mut().ok_or(Error::Invalid)?;
                                if !list.is_empty() {
                                    list.push(approval::result_tool());
                                }
                            }
                            rpc.success(value)
                        }
                        Err(error) => rpc.error(error),
                    }),
                    Method::Call { .. } => {
                        invoke(tx, a, session, scope.now_ms, deadline, rpc).await
                    }
                }
            },
        )
        .await
    }
}

fn staff<C: StoredOperation>(
    a: &mut Access<C, Resource>,
    session: Session,
    now_ms: i64,
) -> Staff<'_, C, Resource> {
    Staff {
        access: Some(a),
        session,
        now_ms,
        expires_ms: session.expires_ms().min(now_ms.saturating_add(120_000)),
    }
}
