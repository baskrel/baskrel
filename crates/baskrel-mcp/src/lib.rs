//! Authorized staff tools. The application owns authentication and locked records.
#![forbid(unsafe_code)]

use baskrel_access::{
    Access, Authorized, Denied, Dispatch, Operation, Rejected, Session, Verifier,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidDefinition,
    UnknownTool,
    InvalidArguments,
    Unavailable,
    Denied(Denied),
}

impl From<Denied> for Error {
    fn from(denial: Denied) -> Self {
        Self::Denied(denial)
    }
}

/// Built by the authenticated adapter under the current transaction lock.
/// The expiry is the proposed approval deadline, not an access token value.
pub struct Staff<'a, C: Operation, V> {
    pub access: Option<&'a mut Access<C, V>>,
    pub session: Session,
    pub now_ms: i64,
    pub expires_ms: i64,
}

mod input;
pub use input::{Arguments, Input};
mod output;
pub use output::{Field, Output, Reply};

/// Trusted, static registration. Preparation must be pure and resolve all
/// record-dependent terms against the supplied snapshot.
pub struct Tool<C: Operation, S> {
    pub name: &'static str,
    pub description: &'static str,
    pub permission: C::Permission,
    pub inputs: &'static [Input],
    pub prepare: fn(&S, &Arguments) -> Result<C, Error>,
}

/// The application builds one registry from its selected tools.
pub struct Registry<C: Operation, S> {
    tools: BTreeMap<&'static str, Tool<C, S>>,
    prerequisites: BTreeMap<&'static str, BTreeSet<C::Permission>>,
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl<C: Operation, S> Registry<C, S> {
    pub fn new(definitions: impl IntoIterator<Item = Tool<C, S>>) -> Result<Self, Error> {
        let mut tools = BTreeMap::new();
        for tool in definitions {
            input::validate(tool.inputs)?;
            if !valid_name(tool.name) || tools.insert(tool.name, tool).is_some() {
                return Err(Error::InvalidDefinition);
            }
        }
        Ok(Self {
            tools,
            prerequisites: BTreeMap::new(),
        })
    }

    /// Require additional live grants before discovery and record loading.
    /// Calls accumulate. Keep record scope and approval checks on the operation.
    pub fn require(
        &mut self,
        name: &str,
        grants: impl IntoIterator<Item = C::Permission>,
    ) -> Result<(), Error> {
        let tool = self.tools.get(name).ok_or(Error::InvalidDefinition)?;
        self.prerequisites
            .entry(tool.name)
            .or_default()
            .extend(grants);
        Ok(())
    }

    fn visible(&self, tool: &Tool<C, S>, grants: &BTreeSet<C::Permission>) -> bool {
        grants.contains(&tool.permission)
            && self
                .prerequisites
                .get(tool.name)
                .is_none_or(|extra| extra.is_subset(grants))
    }

    /// Enumerate currently granted tools in name order. Never cache per connection.
    pub fn list<V>(&self, staff: Staff<'_, C, V>) -> Result<Value, Error> {
        let access = staff.access.ok_or(Error::Unavailable)?;
        let grants = access
            .discover(staff.session, staff.now_ms)
            .map_err(Error::Denied)?;
        let tools: Vec<_> = self
            .tools
            .values()
            .filter(|tool| self.visible(tool, grants))
            .map(|tool| {
                json!({
                    "name":tool.name, "description":tool.description,
                    "inputSchema":input::schema(tool.inputs)
                })
            })
            .collect();
        Ok(json!({"resultType":"complete","tools":tools}))
    }

    /// Pass the original arguments object before duplicate keys can be lost.
    /// Only authorized routine operations can reach the supplied handler.
    pub fn call<V: Verifier>(
        &self,
        staff: Staff<'_, C, V>,
        name: &str,
        raw_arguments: &str,
        snapshot: &S,
        run: impl FnOnce(Authorized<C>) -> Result<Output<C::Permission>, Error>,
    ) -> Result<Reply, Error> {
        let now = staff.now_ms;
        self.begin(staff, name, raw_arguments)?
            .complete(now, snapshot, run)
    }

    /// Validate before taking any record locks. Only schema-checked inputs
    /// and a registered tool name are made available to the loader.
    pub fn begin<'a, V: Verifier>(
        &'a self,
        staff: Staff<'a, C, V>,
        name: &str,
        raw_arguments: &str,
    ) -> Result<Call<'a, C, S, V>, Error> {
        let access = staff.access.ok_or(Error::Unavailable)?;
        let (attempt, (tool, arguments)) = access.admit(staff.session, staff.now_ms, |grants| {
            let tool = self
                .tools
                .get(name)
                .filter(|tool| self.visible(tool, grants))
                .ok_or(Rejected::Hidden(Error::UnknownTool))?;
            let arguments =
                Arguments::parse(tool.inputs, raw_arguments).map_err(Rejected::Invalid)?;
            Ok::<_, Rejected<Error>>((tool, arguments))
        })?;
        Ok(Call {
            attempt,
            tool,
            arguments,
            expires_ms: staff.expires_ms,
        })
    }
}

#[must_use]
pub struct Call<'a, C: Operation, S, V> {
    attempt: baskrel_access::Invocation<'a, C, V>,
    tool: &'a Tool<C, S>,
    arguments: Arguments,
    expires_ms: i64,
}
impl<'a, C: Operation, S, V: Verifier> Call<'a, C, S, V> {
    pub fn name(&self) -> &'static str {
        self.tool.name
    }
    pub fn arguments(&self) -> &Arguments {
        &self.arguments
    }
    pub fn expired(self, now_ms: i64) {
        self.attempt.expired(now_ms)
    }
    pub fn complete(
        self,
        now_ms: i64,
        snapshot: &S,
        run: impl FnOnce(Authorized<C>) -> Result<Output<C::Permission>, Error>,
    ) -> Result<Reply, Error> {
        match self.decide(now_ms, snapshot)? {
            Dispatch::Routine(permit, grants) => {
                run(permit).map(|output| Reply::ready(output, grants))
            }
            Dispatch::Pending(challenge) => Ok(Reply::pending(challenge)),
        }
    }
    /// Keep the authenticated grant set through asynchronous projection.
    /// The caller owns the enclosing transaction and must roll back failed writes.
    pub async fn complete_async(
        self,
        now_ms: i64,
        snapshot: &S,
        run: impl AsyncFnOnce(Authorized<C>) -> Result<Output<C::Permission>, Error>,
    ) -> Result<Reply, Error> {
        match self.decide(now_ms, snapshot)? {
            Dispatch::Routine(permit, grants) => Ok(Reply::ready(run(permit).await?, grants)),
            Dispatch::Pending(challenge) => Ok(Reply::pending(challenge)),
        }
    }
    fn decide(self, now_ms: i64, snapshot: &S) -> Result<Dispatch<'a, C>, Error> {
        let tool = self.tool;
        let arguments = self.arguments;
        self.attempt.finish(now_ms, self.expires_ms, |_| {
            let command = (tool.prepare)(snapshot, &arguments).map_err(Rejected::Invalid)?;
            if command.permission() != tool.permission {
                return Err(Rejected::Invalid(Error::InvalidDefinition));
            }
            Ok(command)
        })
    }
}

#[cfg(feature = "uploads")]
pub mod upload;
