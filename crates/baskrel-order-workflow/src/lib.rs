//! One order's operational progress. The host owns stage IDs, permissions,
//! trusted time, order scope and persistence. No transition mutates an order.
#![forbid(unsafe_code)]
use baskrel_orders::Stamp;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Policy,
    Audit,
    History,
    Stale,
    Transition,
    Permission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition<S, P> {
    pub revision: u64,
    pub from: S,
    pub to: S,
    pub permission: P,
    pub stamp: Stamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress<S, P> {
    policy: Workflow<S, P>,
    started: Stamp,
    history: Vec<Transition<S, P>>,
}

impl<S: Copy, P> Progress<S, P> {
    pub fn version(&self) -> u64 {
        self.policy.version
    }
    pub fn stage(&self) -> S {
        self.history
            .last()
            .map_or(self.policy.initial, |change| change.to)
    }
    pub fn revision(&self) -> u64 {
        self.history.len() as u64
    }
    pub fn started(&self) -> Stamp {
        self.started
    }
    pub fn history(&self) -> &[Transition<S, P>] {
        &self.history
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow<S, P> {
    version: u64,
    initial: S,
    edges: Arc<BTreeMap<S, BTreeMap<S, P>>>,
}

impl<S: Copy + Ord, P: Copy + Eq> Workflow<S, P> {
    /// Version the graph immutably. Every edge needs exactly one grant.
    /// Stages without outgoing edges are terminal. Rework cycles are allowed.
    pub fn new(
        version: u64,
        initial: S,
        edges: impl IntoIterator<Item = (S, S, P)>,
    ) -> Result<Self, Error> {
        let mut routes = BTreeMap::<S, BTreeMap<S, P>>::new();
        for (from, to, permission) in edges {
            if from == to
                || routes
                    .entry(from)
                    .or_default()
                    .insert(to, permission)
                    .is_some()
            {
                return Err(Error::Policy);
            }
        }
        if version == 0 || routes.is_empty() {
            return Err(Error::Policy);
        }
        let mut visited = BTreeSet::new();
        let mut pending = vec![initial];
        while let Some(stage) = pending.pop() {
            if visited.insert(stage)
                && let Some(next) = routes.get(&stage)
            {
                pending.extend(next.keys().copied());
            }
        }
        if routes.keys().any(|stage| !visited.contains(stage)) {
            return Err(Error::Policy);
        }
        Ok(Self {
            version,
            initial,
            edges: Arc::new(routes),
        })
    }

    /// Require one final stage with no outgoing edges. Every reachable
    /// stage must have a path to it. Rework cycles may still occur.
    pub fn require_terminal(self, terminal: S) -> Result<Self, Error> {
        if self.edges.contains_key(&terminal) {
            return Err(Error::Policy);
        }
        let mut predecessors = BTreeMap::<S, Vec<S>>::new();
        for (&from, routes) in self.edges.iter() {
            for &to in routes.keys() {
                predecessors.entry(to).or_default().push(from);
            }
        }
        let mut pending = vec![terminal];
        let mut visited = BTreeSet::new();
        while let Some(stage) = pending.pop() {
            if visited.insert(stage)
                && let Some(previous) = predecessors.get(&stage)
            {
                pending.extend(previous);
            }
        }
        if self
            .edges
            .keys()
            .chain(predecessors.keys())
            .all(|s| visited.contains(s))
        {
            Ok(self)
        } else {
            Err(Error::Policy)
        }
    }

    pub fn start(&self, started: Stamp) -> Result<Progress<S, P>, Error> {
        if started.actor == 0 || started.at_ms < 0 {
            return Err(Error::Audit);
        }
        Ok(Progress {
            policy: self.clone(),
            started,
            history: Vec::new(),
        })
    }

    /// Replay trusted rows in order using the original immutable policy.
    /// The host checks order scope and the final revision against its locked
    /// record. A missing suffix is indistinguishable from an earlier history.
    pub fn restore(
        &self,
        version: u64,
        started: Stamp,
        history: &[Transition<S, P>],
    ) -> Result<Progress<S, P>, Error> {
        if version != self.version {
            return Err(Error::Policy);
        }
        let mut progress = self.start(started)?;
        for row in history {
            let revision = progress.revision();
            if row.revision != revision + 1 || row.from != progress.stage() {
                return Err(Error::History);
            }
            self.advance(&mut progress, revision, row.to, row.permission, row.stamp)?;
        }
        Ok(progress)
    }

    pub fn permission(&self, from: S, to: S) -> Option<P> {
        self.edges.get(&from)?.get(&to).copied()
    }

    /// Use only the grant verified for this exact command, actor and order.
    pub fn advance(
        &self,
        progress: &mut Progress<S, P>,
        expected: u64,
        to: S,
        granted: P,
        stamp: Stamp,
    ) -> Result<(), Error> {
        if self != &progress.policy {
            return Err(Error::Policy);
        }
        if expected != progress.revision() {
            return Err(Error::Stale);
        }
        let from = progress.stage();
        let permission = self.permission(from, to).ok_or(Error::Transition)?;
        if granted != permission {
            return Err(Error::Permission);
        }
        let previous = progress
            .history
            .last()
            .map_or(progress.started, |change| change.stamp);
        if stamp.actor == 0 || stamp.at_ms < previous.at_ms {
            return Err(Error::Audit);
        }
        progress.history.push(Transition {
            revision: expected + 1,
            from,
            to,
            permission,
            stamp,
        });
        Ok(())
    }
}
