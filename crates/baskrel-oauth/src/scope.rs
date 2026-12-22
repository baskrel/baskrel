use super::{BTreeSet, Error};

pub(super) enum Policy {
    Staff,
    Customer(BTreeSet<String>),
}

pub(super) enum Scope {
    Staff,
    Customer(String),
}

impl Scope {
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Staff => "staff",
            Self::Customer(value) => value,
        }
    }
}

impl Policy {
    pub(super) fn customer(scopes: &[&str]) -> Result<Self, Error> {
        // RFC 6749 section 3.3. Each registration entry is exactly one scope-token.
        let mut allowed = BTreeSet::new();
        for &value in scopes {
            if value.is_empty()
                || value == "staff"
                || !value
                    .bytes()
                    .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
                || !allowed.insert(value.to_owned())
            {
                return Err(Error::InvalidScope);
            }
        }
        if allowed.is_empty() {
            return Err(Error::InvalidScope);
        }
        Ok(Self::Customer(allowed))
    }

    pub(super) fn requested(&self, scope: Option<&str>) -> Result<Scope, Error> {
        match self {
            Self::Staff if scope.is_none_or(|s| s == "staff") => Ok(Scope::Staff),
            Self::Staff => Err(Error::InvalidScope),
            Self::Customer(allowed) => {
                let mut selected = BTreeSet::new();
                for token in scope.ok_or(Error::InvalidScope)?.split(' ') {
                    if !allowed.contains(token) || !selected.insert(token) {
                        return Err(Error::InvalidScope);
                    }
                }
                Ok(Scope::Customer(
                    selected.into_iter().collect::<Vec<_>>().join(" "),
                ))
            }
        }
    }
}
