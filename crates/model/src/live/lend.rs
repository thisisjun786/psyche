// SPDX-License-Identifier: AGPL-3.0-only
//! What a hub needs to serve many remote conversations from one connection.
//!
//! Each conversation gets a gateway of its own. It shares sockets, sign-ins
//! and known limits with the others, but never which account answered last.
use super::{Gateway, Seen, subscription::slots::Slots, transport::Carrier};
use crate::relay::{Extra, Reader, ThinkingData};
use psys_outlets::usage::Measurement;
use psys_types::Format;
use std::sync::{Arc, Mutex, PoisonError};

/// One conversation's view of a [`Gateway`].
pub struct Lent(Gateway);

impl Gateway {
    fn slots(&self) -> Option<&Slots> {
        match &self.carrier {
            Carrier::Http(_) | Carrier::Hub(_) => None,
            Carrier::Subscription(lane) => Some(&lane.slots),
            Carrier::Direct(lane) => Some(&lane.slots),
            Carrier::Grok(_, direct) => Some(&direct.slots),
        }
    }

    /// The subscription accounts behind this connection, in the order in which
    /// a new conversation tries them. An API key route has none.
    #[must_use]
    pub fn accounts(&self) -> Vec<String> {
        let slots = self.slots().into_iter().flat_map(Slots::iter);
        slots.map(|slot| slot.account.clone()).collect()
    }

    /// Let each subscription account answer at most this many requests at the
    /// same time, over every conversation lent from this gateway. One more
    /// fails with [`BudgetStop::Busy`](psys_types::BudgetStop::Busy) and is not sent.
    pub fn limit_accounts(&self, most: usize) {
        for slot in self.slots().into_iter().flat_map(Slots::iter) {
            slot.limit(most);
        }
    }

    /// Who reads this gateway's requests. `None` for a connection to another
    /// hub, which is never passed on.
    #[must_use]
    pub fn reader(&self) -> Option<Reader> {
        Some(match &self.carrier {
            Carrier::Http(http) | Carrier::Grok(http, _) => match &http.riya {
                Some(riya) => Reader::Chat(riya.provider.clone()),
                None => Reader::Direct,
            },
            Carrier::Subscription(_) => Reader::Client,
            Carrier::Direct(_) => Reader::ChatGpt,
            Carrier::Hub(_) => return None,
        })
    }

    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// Serve one more conversation. `accounts` narrows a subscription and is
    /// ignored for an API key. `None` if none of them is configured here.
    #[must_use]
    pub fn lend(&self, affinity: String, accounts: &[String]) -> Option<Lent> {
        let carrier = match &self.carrier {
            Carrier::Http(http) => Carrier::Http(http.clone()),
            Carrier::Subscription(lane) => Carrier::Subscription(Arc::new(lane.lend(accounts)?)),
            Carrier::Direct(lane) => Carrier::Direct(Arc::new(lane.lend(accounts)?)),
            Carrier::Grok(http, direct) => {
                Carrier::Grok(http.clone(), Arc::new(direct.lend(accounts)?))
            }
            Carrier::Hub(_) => return None,
        };
        let mut gateway = self.clone();
        gateway.carrier = carrier;
        gateway.affinity = affinity;
        gateway.previous = None;
        Some(Lent(gateway))
    }
}

impl Lent {
    #[must_use]
    pub const fn gateway(&self) -> &Gateway {
        &self.0
    }

    /// The gateway for one request. `emit` also gets what the measurement
    /// leaves out.
    #[must_use]
    pub fn metered(&self, emit: impl Fn(Measurement, Extra) + Send + Sync + 'static) -> Gateway {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let counted = seen.clone();
        let mut gateway = self.0.with_observer(move |measurement| {
            let Seen { thought, prompt } = *counted.lock().unwrap_or_else(PoisonError::into_inner);
            let extra = Extra {
                prompt_tokens: prompt,
                thinking: ThinkingData {
                    tokens: thought.tokens,
                    seen: thought.seen,
                },
            };
            emit(measurement, extra);
        });
        gateway.recorder.witness = Some(seen);
        gateway
    }

    /// The worker's journal says who answered last. An account that already
    /// answered here, or that this conversation may not use, changes nothing.
    pub fn remember(&self, model: &str, account: &str) {
        if let Some(slots) = self.0.slots() {
            slots.remember(model, account);
        }
    }

    /// Official clients that wait for another request of this conversation.
    #[must_use]
    pub fn waiting(&self) -> usize {
        match &self.0.carrier {
            Carrier::Subscription(lane) => lane.waiting(),
            _ => 0,
        }
    }

    /// End those clients. The next request starts a new one.
    pub fn dismiss(&self) {
        if let Carrier::Subscription(lane) = &self.0.carrier {
            lane.dismiss();
        }
    }
}
