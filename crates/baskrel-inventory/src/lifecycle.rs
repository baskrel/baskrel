use crate::{Balance, Error};
use baskrel_values::Quantity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Held,
    Captured,
    Released,
    Expired,
    Restocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Capture,
    Release,
    Expire,
    Restock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    Sale,
    Restock,
}

/// Persist this state and all physical movements atomically. Only a Captured
/// result confirms a capture. Expired means the attempt missed the deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub state: State,
    pub movement: Option<Movement>,
}

/// One lease for all lines in a request. Times use the same trusted
/// millisecond clock. Reload the locked state before applying each operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation {
    pub created_ms: i64,
    pub expires_ms: i64,
    pub state: State,
}

impl Reservation {
    pub fn new(created_ms: i64, expires_ms: i64) -> Result<Self, Error> {
        let lease = Self {
            created_ms,
            expires_ms,
            state: State::Held,
        };
        lease.effective(created_ms)?;
        Ok(lease)
    }

    pub fn effective(self, now_ms: i64) -> Result<State, Error> {
        if self.created_ms < 0 || self.expires_ms <= self.created_ms {
            return Err(Error::Window);
        }
        if now_ms < self.created_ms {
            return Err(Error::Clock);
        }
        if self.state == State::Held && now_ms >= self.expires_ms {
            return Ok(State::Expired);
        }
        Ok(self.state)
    }

    pub fn apply(self, action: Action, now_ms: i64) -> Result<Transition, Error> {
        let current = self.effective(now_ms)?;
        let (state, movement) = match (current, action) {
            (State::Held, Action::Capture) => (State::Captured, Some(Movement::Sale)),
            (State::Held, Action::Release) => (State::Released, None),
            (State::Captured, Action::Restock) => (State::Restocked, Some(Movement::Restock)),
            (State::Held, Action::Expire) => return Err(Error::TooEarly),
            (State::Captured, Action::Capture)
            | (State::Restocked, Action::Restock)
            | (State::Released, Action::Release)
            | (State::Expired, Action::Release | Action::Capture | Action::Expire) => {
                (current, None)
            }
            _ => return Err(Error::Conflict),
        };
        Ok(Transition { state, movement })
    }
}

impl<K: Copy + Eq> Balance<K> {
    /// Apply a transition's movement to one locked position. Other active
    /// reservations remain protected even when the entire balance is claimed.
    pub fn apply(self, movement: Movement, quantity: Quantity<K>) -> Result<Self, Error> {
        let coverage = self.coverage(quantity)?;
        let on_hand = match movement {
            Movement::Sale if coverage.shortage.thousandths > 0 => return Err(Error::Shortage),
            Movement::Sale => self.on_hand.checked_sub(quantity),
            Movement::Restock => self.on_hand.checked_add(quantity),
        }
        .map_err(|_| Error::Overflow)?;
        Ok(Self { on_hand, ..self })
    }
}
