// SPDX-License-Identifier: AGPL-3.0-only
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// The keyboard and pointer of one screen. Clones share them.
#[derive(Clone, Debug)]
pub struct Hands {
    state: Arc<Mutex<State>>,
    lease: Duration,
    quiet: Duration,
}

#[derive(Debug, Default)]
struct State {
    /// Counts the leases, so that an old one never passes for the current one.
    turn: u64,
    held: Option<Held>,
    person: Option<Instant>,
}

#[derive(Debug)]
struct Held {
    by: String,
    until: Instant,
}

/// Why nobody else gets the keyboard and pointer now.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Busy {
    #[error("{0} holds the keyboard and pointer")]
    Agent(String),
    #[error("the person is using the keyboard or pointer")]
    Person,
}

/// Why a lease no longer holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Lost {
    #[error("the person is using the keyboard or pointer")]
    Person,
    #[error("the lease ran out")]
    Expired,
    #[error("the lease belongs to another screen")]
    Elsewhere,
}

impl Default for Hands {
    fn default() -> Self {
        Self::new(Duration::from_secs(30), Duration::from_secs(2))
    }
}

impl Hands {
    /// A lease ends after `lease` without an act. Once the person stops, no
    /// agent takes over before `quiet` has passed.
    #[must_use]
    pub fn new(lease: Duration, quiet: Duration) -> Self {
        Self {
            state: Arc::default(),
            lease,
            quiet,
        }
    }

    /// Take the keyboard and pointer. Dropping the lease gives them back.
    ///
    /// # Errors
    /// Another agent holds them, or the person is using them.
    pub fn take(&self, agent: &str) -> Result<Lease, Busy> {
        let now = Instant::now();
        let mut state = self.state();
        if state
            .person
            .is_some_and(|at| now.duration_since(at) < self.quiet)
        {
            return Err(Busy::Person);
        }
        if let Some(held) = &state.held
            && now < held.until
        {
            return Err(Busy::Agent(held.by.clone()));
        }
        state.turn += 1;
        state.held = Some(Held {
            by: agent.into(),
            until: now + self.lease,
        });
        Ok(Lease {
            hands: self.clone(),
            turn: state.turn,
        })
    }

    /// The person typed or moved the pointer. Whoever shows the screen calls
    /// this, and the agent's lease ends at once.
    pub fn person(&self) {
        let mut state = self.state();
        state.person = Some(Instant::now());
        state.held = None;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The right to use the keyboard and pointer of one screen for a short time.
#[derive(Debug)]
pub struct Lease {
    hands: Hands,
    turn: u64,
}

impl Lease {
    /// Ask right before each input to `screen`. A yes renews the lease.
    ///
    /// # Errors
    /// Send nothing. The lease has ended or is for another screen.
    pub fn check(&self, screen: &Hands) -> Result<(), Lost> {
        if !Arc::ptr_eq(&self.hands.state, &screen.state) {
            return Err(Lost::Elsewhere);
        }
        let now = Instant::now();
        let mut state = self.hands.state();
        if state.turn != self.turn {
            return Err(Lost::Expired);
        }
        match &mut state.held {
            None => Err(Lost::Person),
            Some(held) if held.until <= now => Err(Lost::Expired),
            Some(held) => {
                held.until = now + self.hands.lease;
                Ok(())
            }
        }
    }

    /// Whether the person took over since this lease began. It renews nothing.
    /// A screen asks it while an act is under way, to stop what has not left yet.
    #[must_use]
    pub fn taken_over(&self) -> bool {
        let state = self.hands.state();
        state.turn == self.turn && state.held.is_none()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.hands.state();
        if state.turn == self.turn {
            state.held = None;
        }
    }
}
