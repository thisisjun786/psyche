// SPDX-License-Identifier: AGPL-3.0-only
//! Who uses which tab in this process, over whichever connection.
use psys_surface::Hands;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// The same tab can be reached through several addresses.
static TABS: Mutex<BTreeMap<String, Shared>> = Mutex::new(BTreeMap::new());

fn tabs() -> MutexGuard<'static, BTreeMap<String, Shared>> {
    TABS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What all pages of one tab have in common.
#[derive(Clone, Default)]
pub struct Shared {
    pub hands: Hands,
    /// Held during an act, so that a tab does one at a time.
    pub turn: Arc<tokio::sync::Mutex<()>>,
}

impl Shared {
    /// All connections to one tab take turns here.
    pub fn of(tab: &str) -> Self {
        let mut tabs = tabs();
        // One that no connection uses still counts until its lease and the pause of the
        // person are over.
        tabs.retain(|other, shared| {
            other == tab || Arc::strong_count(&shared.turn) > 1 || shared.hands.take("").is_err()
        });
        tabs.entry(tab.into()).or_default().clone()
    }

    /// Check after taking the turn. A close ahead of us may have retired this tab.
    pub fn current(&self, tab: &str) -> bool {
        tabs().get(tab).is_some_and(|shared| shared.same(self))
    }

    /// The tab is closed. A light browser may give its id to a new one.
    pub fn forget(&self, tab: &str) {
        let mut tabs = tabs();
        if tabs.get(tab).is_some_and(|shared| shared.same(self)) {
            tabs.remove(tab);
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.turn, &other.turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_surface::Busy;

    #[test]
    fn an_unused_tab_stays_only_while_somebody_is_at_its_keyboard() {
        let known = |tab: &str| tabs().contains_key(tab);
        for tab in ["free", "held", "person"] {
            Shared::of(tab);
        }
        let lease = Shared::of("held").hands.take("Mara").unwrap();
        Shared::of("person").hands.person();
        Shared::of("another");
        assert!(!known("free") && known("held") && known("person"));
        let busy = Shared::of("held").hands.take("Ben").unwrap_err();
        assert_eq!(busy, Busy::Agent("Mara".into()));
        drop(lease);
        Shared::of("one more");
        assert!(!known("held") && known("person"));
    }
}
