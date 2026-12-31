//! Authorized staff tools. The application owns authentication and locked records.
#![forbid(unsafe_code)]

use baskrel_access::{
    Access, Authorized, Denied, Dispatch, Operation, Permission, Protection, Rejected, Session,
    Verifier,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::RefUnwindSafe;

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

type Mapped<C, S> = dyn Fn(&S, &Arguments) -> Result<C, Error> + Send + Sync + RefUnwindSafe;

enum Preparation<C, S> {
    Direct(fn(&S, &Arguments) -> Result<C, Error>),
    Mapped(Box<Mapped<C, S>>),
}

struct Registered<C: Operation, S> {
    name: &'static str,
    description: &'static str,
    permission: C::Permission,
    required: BTreeSet<C::Permission>,
    owner_only: bool,
    inputs: &'static [Input],
    prepare: Preparation<C, S>,
}

impl<C: Operation, S> Registered<C, S> {
    fn visible(&self, grants: &BTreeSet<C::Permission>, owner: bool) -> bool {
        if self.owner_only {
            owner
                && self
                    .required
                    .iter()
                    .all(|p| *p == self.permission || grants.contains(p))
        } else {
            self.required.is_subset(grants)
        }
    }

    fn prepare(&self, snapshot: &S, args: &Arguments) -> Result<C, Error> {
        let command = match &self.prepare {
            Preparation::Direct(f) => f(snapshot, args)?,
            Preparation::Mapped(f) => f(snapshot, args)?,
        };
        if command.permission() != self.permission {
            return Err(Error::InvalidDefinition);
        }
        Ok(command)
    }
}

/// The application builds one registry from its selected tools.
pub struct Registry<C: Operation, S> {
    tools: BTreeMap<&'static str, Registered<C, S>>,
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
            let registered = Registered {
                name: tool.name,
                description: tool.description,
                permission: tool.permission,
                required: BTreeSet::from([tool.permission]),
                owner_only: false,
                inputs: tool.inputs,
                prepare: Preparation::Direct(tool.prepare),
            };
            if !valid_name(tool.name) || tools.insert(tool.name, registered).is_some() {
                return Err(Error::InvalidDefinition);
            }
        }
        Ok(Self { tools })
    }

    /// Structural administration tools use the verified owner with active
    /// Admin profile in place of a primary business grant. Preserve prerequisites.
    pub fn owner_only(definitions: impl IntoIterator<Item = Tool<C, S>>) -> Result<Self, Error> {
        let mut registry = Self::new(definitions)?;
        for tool in registry.tools.values_mut() {
            tool.owner_only = true;
        }
        Ok(registry)
    }

    /// Adapt a domain registry to the host's command, snapshot and permission types.
    /// Each tool keeps distinct required grants and legacy confirmation.
    /// The host operation must delegate scope checks to the wrapped command with
    /// the actor and corresponding live grants, including on approval and retry.
    pub fn extend_mapped<D: Operation + 'static, T: 'static>(
        &mut self,
        source: Registry<D, T>,
        select: fn(&S) -> Option<&T>,
        wrap: fn(D) -> C,
        grant: fn(D::Permission) -> C::Permission,
    ) -> Result<(), Error>
    where
        C: 'static,
        S: 'static,
        D::Permission: Send + Sync + RefUnwindSafe,
    {
        let mut additions = BTreeMap::new();
        for (name, mut tool) in source.tools {
            if self.tools.contains_key(name) {
                return Err(Error::InvalidDefinition);
            }
            let permission = grant(tool.permission);
            let mut required = BTreeSet::new();
            for original in std::mem::take(&mut tool.required) {
                let mapped = if original == tool.permission {
                    permission
                } else {
                    grant(original)
                };
                if !required.insert(mapped)
                    || (original.protection() == Protection::Confirm
                        && mapped.protection() == Protection::Routine)
                {
                    return Err(Error::InvalidDefinition);
                }
            }
            let mapped = Registered {
                name,
                description: tool.description,
                permission,
                required,
                owner_only: tool.owner_only,
                inputs: tool.inputs,
                prepare: Preparation::Mapped(Box::new(move |snapshot, args| {
                    let inner = select(snapshot).ok_or(Error::InvalidDefinition)?;
                    tool.prepare(inner, args).map(wrap)
                })),
            };
            additions.insert(name, mapped);
        }
        self.tools.append(&mut additions);
        Ok(())
    }

    /// Require additional live grants before discovery and record loading.
    /// Calls accumulate. Keep record scope and approval checks on the operation.
    pub fn require(
        &mut self,
        name: &str,
        grants: impl IntoIterator<Item = C::Permission>,
    ) -> Result<(), Error> {
        let tool = self.tools.get_mut(name).ok_or(Error::InvalidDefinition)?;
        tool.required.extend(grants);
        Ok(())
    }

    fn visible(
        &self,
        grants: &BTreeSet<C::Permission>,
        name: &str,
        owner: bool,
    ) -> Option<&Registered<C, S>> {
        self.tools
            .get(name)
            .filter(|tool| tool.visible(grants, owner))
    }

    /// Recheck a saved tool name against live grants without retaining raw arguments.
    /// This grants no authority to execute or to disclose a saved result.
    pub fn permitted(&self, grants: &BTreeSet<C::Permission>, name: &str) -> Option<C::Permission> {
        self.permitted_for(grants, name, false)
    }

    /// Use the current [Access::is_owner] result from this admission.
    pub fn permitted_for(
        &self,
        grants: &BTreeSet<C::Permission>,
        name: &str,
        owner: bool,
    ) -> Option<C::Permission> {
        self.visible(grants, name, owner)
            .map(|tool| tool.permission)
    }

    /// Distinguish a saved standalone preview from a plain read after checking
    /// visibility with [Self::permitted]. A preview carries no business key.
    pub fn is_mutation(&self, name: &str) -> bool {
        self.tools.get(name).is_some_and(|tool| {
            tool.inputs
                .iter()
                .any(|i| matches!(i, Input::Flag("preview")))
                && tool
                    .inputs
                    .iter()
                    .any(|i| matches!(i, Input::Text("request_key", _)))
        })
    }

    /// Enumerate currently granted tools in name order. Never cache per connection.
    pub fn list<V>(&self, staff: Staff<'_, C, V>) -> Result<Value, Error> {
        let access = staff.access.ok_or(Error::Unavailable)?;
        let owner = access.is_owner(staff.session, staff.now_ms);
        let grants = access
            .discover(staff.session, staff.now_ms)
            .map_err(Error::Denied)?;
        let tools: Vec<_> = self
            .tools
            .values()
            .filter(|tool| tool.visible(grants, owner))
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
        let owner = access.is_owner(staff.session, staff.now_ms);
        let (attempt, selected) = access.admit(staff.session, staff.now_ms, |grants| {
            self.select_for(grants, name, raw_arguments, owner)
        })?;
        Ok(Call {
            attempt,
            tool: selected.tool,
            arguments: selected.arguments,
            expires_ms: staff.expires_ms,
        })
    }

    /// Use inside Access::admit when the host needs the locked grants during loading.
    pub fn select(
        &self,
        grants: &BTreeSet<C::Permission>,
        name: &str,
        raw_arguments: &str,
    ) -> Result<Selection<'_, C, S>, Rejected<Error>> {
        self.select_for(grants, name, raw_arguments, false)
    }

    /// Use the current [Access::is_owner] result from this admission.
    pub fn select_for(
        &self,
        grants: &BTreeSet<C::Permission>,
        name: &str,
        raw_arguments: &str,
        owner: bool,
    ) -> Result<Selection<'_, C, S>, Rejected<Error>> {
        let tool = self
            .visible(grants, name, owner)
            .ok_or(Rejected::Hidden(Error::UnknownTool))?;
        let arguments = Arguments::parse(tool.inputs, raw_arguments).map_err(Rejected::Invalid)?;
        Ok(Selection { tool, arguments })
    }
}

/// Schema-checked inputs and registration. This grants no execution authority.
pub struct Selection<'a, C: Operation, S> {
    tool: &'a Registered<C, S>,
    arguments: Arguments,
}
impl<C: Operation, S> Selection<'_, C, S> {
    pub fn name(&self) -> &'static str {
        self.tool.name
    }
    pub fn arguments(&self) -> &Arguments {
        &self.arguments
    }
    pub fn permission(&self) -> C::Permission {
        self.tool.permission
    }
    pub fn prepare(&self, snapshot: &S) -> Result<C, Error> {
        self.tool.prepare(snapshot, &self.arguments)
    }
}

#[must_use]
pub struct Call<'a, C: Operation, S, V> {
    attempt: baskrel_access::Invocation<'a, C, V>,
    tool: &'a Registered<C, S>,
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
        self.attempt.finish(now_ms, self.expires_ms, |_| {
            self.tool
                .prepare(snapshot, &self.arguments)
                .map_err(Rejected::Invalid)
        })
    }
}

#[cfg(feature = "uploads")]
pub mod upload;
