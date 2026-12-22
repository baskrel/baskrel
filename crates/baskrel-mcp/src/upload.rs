//! Single-use staff attachment handoff. The trusted client supplies a selected
//! stream independently of MCP. No tool argument is ever interpreted as a path.
use crate::{
    Dispatch, Error, Field, Input, Operation, Output, Registry, Rejected, Reply, Staff, Tool,
};
use baskrel_access::{Actor, Permission, Protection, Session, Verifier};
use std::io::Read;

const SAFE: u64 = (1 << 53) - 1;

/// A host-owned, non-cloneable slot. Keep it in the originating authenticated
/// interaction only. Discard on logout, cancellation, deadline or process exit.
pub struct Attachment {
    id: String,
    session: Session,
    purpose: &'static str,
    target: u64,
    issued_ms: i64,
    expires_ms: i64,
    bytes: Vec<u8>,
}

impl Attachment {
    /// The only attachment field that belongs in a tool call.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// One unambiguous staging operation per name. A separate protected operation
/// must approve any publication, customer association or other external effect.
pub struct Upload<C: Operation> {
    pub name: &'static str,
    pub description: &'static str,
    pub permission: C::Permission,
    pub max_bytes: usize,
    pub command: fn(u64) -> C,
}

impl<C: Operation> Upload<C> {
    /// Read at most the configured cap plus one byte. The caller supplies
    /// trusted time and an already-selected stream, never a model-chosen URL.
    pub fn attach(
        &self,
        session: Session,
        target: u64,
        issued_ms: i64,
        expires_ms: i64,
        input: impl Read,
    ) -> Result<Attachment, Error> {
        if !(1..=SAFE).contains(&target) || issued_ms >= expires_ms || self.max_bytes == 0 {
            return Err(Error::InvalidArguments);
        }
        let limit = self
            .max_bytes
            .checked_add(1)
            .ok_or(Error::InvalidDefinition)?;
        let mut bytes = Vec::new();
        input
            .take(limit as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        if bytes.is_empty() || bytes.len() > self.max_bytes {
            return Err(Error::InvalidArguments);
        }
        let mut nonce = [0_u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let id = nonce.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Attachment {
            id,
            session,
            purpose: self.name,
            target,
            issued_ms,
            expires_ms,
            bytes,
        })
    }

    /// Combine with other tools for grant-filtered discovery. Dispatch through
    /// stage so that a generic registry without a trusted slot fails closed.
    pub fn discovery<S>(&self) -> Tool<C, S> {
        Tool {
            name: self.name,
            description: self.description,
            permission: self.permission,
            inputs: &[Input::Positive("target"), Input::Text("attachment", 64)],
            prepare: |_, _| Err(Error::Unavailable),
        }
    }

    /// Use the raw arguments at the authenticated boundary. Hold the current
    /// authority lock through the unpublished stage and commit its audit with
    /// the asset. Storage failures consume the slot and reveal no diagnostics.
    pub async fn stage<V: Verifier>(
        &self,
        staff: Staff<'_, C, V>,
        arguments: &str,
        slot: &mut Option<Attachment>,
        store: impl AsyncFnOnce(Actor, u64, Vec<u8>) -> Result<i64, Error>,
    ) -> Result<Reply, Error> {
        if self.permission.protection() != Protection::Routine {
            return Err(Error::InvalidDefinition);
        }
        let session = staff.session;
        let now = staff.now_ms;
        let registry = Registry::new([self.discovery::<()>()])?;
        let call = registry.begin(staff, self.name, arguments)?;
        let decision = call.attempt.finish(now, call.expires_ms, |_| {
            let unavailable = || Rejected::Invalid(Error::Unavailable);
            let file = slot.as_ref().ok_or_else(unavailable)?;
            if file.session != session
                || file.purpose != self.name
                || !(file.issued_ms..file.expires_ms).contains(&now)
                || file.bytes.len() > self.max_bytes
                || call.arguments.text("attachment").ok() != Some(file.id())
                || call.arguments.positive("target").ok() != Some(file.target)
            {
                return Err(unavailable());
            }
            let command = (self.command)(file.target);
            if command.permission() != self.permission || command.target() != file.target {
                return Err(Rejected::Invalid(Error::InvalidDefinition));
            }
            Ok(command)
        })?;
        let Dispatch::Routine(permit, grants) = decision else {
            return Err(Error::Unavailable);
        };
        let (actor, command) = permit.into_parts();
        let bytes = slot.take().ok_or(Error::Unavailable)?.bytes;
        let id = store(actor, command.target(), bytes)
            .await
            .map_err(|_| Error::Unavailable)?;
        if !(1..=SAFE as i64).contains(&id) {
            return Err(Error::Unavailable);
        }
        Ok(Reply::ready(
            Output::from([("asset", Field::Integer(id))]),
            grants,
        ))
    }
}
