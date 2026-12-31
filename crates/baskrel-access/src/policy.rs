use super::{Access, Actor, BTreeMap, Denied, Operation, Permission, Profile, Protection, Session};

/// Approval required after grants and record scope have been checked.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub enum Tier {
    Routine,
    Ask,
    Passkey,
}

impl Tier {
    /// Resolve a legacy grant when the store has not adopted an action policy.
    pub fn legacy(permission: impl Permission) -> Self {
        match permission.protection() {
            Protection::Routine => Self::Routine,
            Protection::Confirm => Self::Passkey,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Kind {
    Configurable,
    Money,
    Attempt,
    Erasure,
    Security,
    /// Owner-only inspection, separate from business reads.
    PolicyList,
    /// Owner-only changes to this approval policy.
    PolicyChange,
    CancelCommitted,
}

impl Kind {
    pub fn default_tier(self) -> Tier {
        match self {
            Self::Configurable | Self::PolicyList => Tier::Routine,
            Self::Money
            | Self::Attempt
            | Self::Erasure
            | Self::Security
            | Self::PolicyChange
            | Self::CancelCommitted => Tier::Passkey,
        }
    }
}

/// A stable action code and its classification in the trusted store catalogue.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Effect {
    pub code: u32,
    pub kind: Kind,
}

/// One validated store policy. The owner binding comes from verified provisioning.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Policy {
    revision: u64,
    owner: u64,
    actions: BTreeMap<u32, Kind>,
    overrides: BTreeMap<u32, Tier>,
}

impl Policy {
    pub fn new(
        revision: u64,
        owner: u64,
        catalogue: &[Effect],
        overrides: &[(u32, Tier)],
    ) -> Result<Self, Denied> {
        if revision == 0 || catalogue.is_empty() {
            return Err(Denied::InvalidChange);
        }
        let mut actions = BTreeMap::new();
        for &Effect { code, kind } in catalogue {
            if code == 0 || actions.insert(code, kind).is_some() {
                return Err(Denied::InvalidChange);
            }
        }
        let mut settings = BTreeMap::new();
        for &(code, tier) in overrides {
            if !matches!(
                actions.get(&code),
                Some(Kind::Configurable | Kind::PolicyList)
            ) || settings.insert(code, tier).is_some()
            {
                return Err(Denied::InvalidChange);
            }
        }
        // Drop explicit defaults only after checking for duplicate codes.
        settings.retain(|_, tier| *tier != Tier::Routine);
        Ok(Self {
            revision,
            owner,
            actions,
            overrides: settings,
        })
    }

    /// Build the first revision from a verified owner's existing protections.
    /// Map every configurable action once, including custom actions. Aliases
    /// share a code and must use the strongest protection of any route.
    pub fn from_legacy(
        owner: u64,
        catalogue: &[Effect],
        mappings: &[(u32, Protection)],
        overrides: &[(u32, Tier)],
    ) -> Result<Self, Denied> {
        let mut policy = Self::new(1, owner, catalogue, overrides)?;
        let mut remaining = policy.actions.clone();
        for &(code, protection) in mappings {
            let kind = remaining.remove(&code).ok_or(Denied::InvalidChange)?;
            if protection == Protection::Confirm && kind.default_tier() != Tier::Passkey {
                policy.overrides.insert(code, Tier::Passkey);
            }
        }
        if remaining.values().any(|kind| *kind == Kind::Configurable) {
            return Err(Denied::InvalidChange);
        }
        Ok(policy)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn owner(&self) -> u64 {
        self.owner
    }

    /// Check the actor from a live session in this policy's store.
    pub fn require_owner(&self, actor: Actor) -> Result<(), Denied> {
        if actor.profile != Profile::Admin || actor.person != self.owner {
            return Err(Denied::Permission);
        }
        Ok(())
    }

    pub fn catalogue(&self) -> impl Iterator<Item = Effect> {
        self.actions
            .iter()
            .map(|(&code, &kind)| Effect { code, kind })
    }

    pub fn overrides(&self) -> impl Iterator<Item = (u32, Tier)> {
        self.overrides.iter().map(|(&code, &tier)| (code, tier))
    }

    /// Resolve every effect, including those following a mandatory action.
    pub fn tier(&self, codes: &[u32]) -> Result<Tier, Denied> {
        self.resolve(codes).map(|(tier, _)| tier)
    }

    pub(super) fn resolve(&self, codes: &[u32]) -> Result<(Tier, bool), Denied> {
        if codes.is_empty() {
            return Err(Denied::InvalidRequest);
        }
        let mut strongest = Tier::Routine;
        let mut owner_only = false;
        for code in codes {
            let kind = self.actions.get(code).ok_or(Denied::InvalidRequest)?;
            if matches!(kind, Kind::PolicyList | Kind::PolicyChange) {
                if codes.len() != 1 {
                    return Err(Denied::InvalidRequest);
                }
                owner_only = true;
            }
            let tier = self
                .overrides
                .get(code)
                .copied()
                .unwrap_or(kind.default_tier());
            strongest = strongest.max(tier);
        }
        Ok((strongest, owner_only))
    }
}

impl<C: Operation, V> Access<C, V> {
    /// Structural visibility only. Still admit the attempt and check the
    /// exact operation under the same authority lock before acting.
    pub fn is_owner(&self, session: Session, now_ms: i64) -> bool {
        self.grants(session, now_ms).is_ok()
            && self
                .policy()
                .is_some_and(|p| p.require_owner(session.actor()).is_ok())
    }

    /// Trusted adapters must not expose the unfiltered policy to clients.
    pub fn policy(&self) -> Option<&Policy> {
        self.policy.as_ref()
    }

    /// Attach the trusted policy loaded under this store's authority lock.
    /// Storage must reload it after restoring a snapshot.
    pub fn install_policy(&mut self, policy: Policy) -> Result<(), Denied> {
        if let Some(active) = &self.policy {
            if active == &policy {
                return Ok(());
            }
            if policy.revision() <= active.revision() {
                return Err(Denied::InvalidChange);
            }
        }
        self.pending
            .retain(|_, request| request.matches_policy(&policy));
        self.policy = Some(policy);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adoption_requires_unambiguous_custom_mappings_and_keeps_stricter_protection() {
        let catalogue = [
            Effect {
                code: 1,
                kind: Kind::Configurable,
            },
            Effect {
                code: 2,
                kind: Kind::Configurable,
            },
            Effect {
                code: 3,
                kind: Kind::Money,
            },
            Effect {
                code: 4,
                kind: Kind::PolicyList,
            },
            Effect {
                code: 5,
                kind: Kind::PolicyChange,
            },
        ];
        let protected = (1, Protection::Confirm);
        let custom = (2, Protection::Routine);
        let adopt = |mappings: &[_]| {
            Policy::from_legacy(42, &catalogue, mappings, &[(1, Tier::Ask), (2, Tier::Ask)])
        };
        for mappings in [
            &[protected][..],
            &[protected, custom, (1, Protection::Routine)],
            &[protected, custom, (99, Protection::Confirm)],
        ] {
            assert_eq!(adopt(mappings), Err(Denied::InvalidChange));
        }
        let policy = adopt(&[protected, custom, (3, Protection::Confirm)]).unwrap();
        assert_eq!(
            policy.overrides().collect::<Vec<_>>(),
            [(1, Tier::Passkey), (2, Tier::Ask)]
        );
        assert_eq!(policy.tier(&[3]), Ok(Tier::Passkey));
        assert_eq!(policy.tier(&[4]), Ok(Tier::Routine));
    }
}
