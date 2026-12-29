// SPDX-License-Identifier: AGPL-3.0-only
use crate::Cancel;
use alloc::{sync::Arc, task::Wake};
use core::{
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
    task::{Context, Poll, Waker},
};
use std::{sync::Barrier, thread, vec::Vec};

#[derive(Default)]
struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[test]
fn cancel_wakes_each_waiter_once_using_its_latest_waker() {
    let token = Cancel::default();
    let old = Arc::new(Counter::default());
    let current = Arc::new(Counter::default());
    let waker = Waker::from(current.clone());
    let mut cx = Context::from_waker(&waker);
    let mut first = token.cancelled();
    let mut second = token.cancelled();
    let stale = Waker::from(old.clone());
    assert!(
        Pin::new(&mut first)
            .poll(&mut Context::from_waker(&stale))
            .is_pending()
    );
    assert!(Pin::new(&mut first).poll(&mut cx).is_pending());
    assert!(Pin::new(&mut second).poll(&mut cx).is_pending());
    token.clone().cancel();
    token.cancel();
    assert_eq!(old.0.load(SeqCst), 0);
    assert_eq!(current.0.load(SeqCst), 2);
    assert_eq!(Pin::new(&mut first).poll(&mut cx), Poll::Ready(()));
    assert_eq!(Pin::new(&mut second).poll(&mut cx), Poll::Ready(()));
    assert_eq!(
        Pin::new(&mut token.cancelled()).poll(&mut cx),
        Poll::Ready(())
    );
}

#[test]
fn dropped_waiters_release_their_wakers_and_reuse_space() {
    let token = Cancel::default();
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    let mut keep = token.cancelled();
    assert!(Pin::new(&mut keep).poll(&mut cx).is_pending());
    let refs = Arc::strong_count(&counter);
    for _ in 0..10_000 {
        let mut wait = token.cancelled();
        assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
        drop(wait);
        assert_eq!(Arc::strong_count(&counter), refs);
    }
    assert_eq!(token.0.waiters.lock().unwrap().slots.len(), 2);
    token.cancel();
    assert_eq!(counter.0.load(SeqCst), 1);
}

#[test]
fn cancellation_racing_registration_either_wakes_or_is_ready() {
    let tokens: Vec<_> = (0..1_000).map(|_| Cancel::default()).collect();
    let barrier = Barrier::new(2);
    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    let mut pending = Vec::new();
    thread::scope(|scope| {
        scope.spawn(|| {
            for token in &tokens {
                barrier.wait();
                token.cancel();
            }
        });
        for token in &tokens {
            let mut wait = token.cancelled();
            barrier.wait();
            if Pin::new(&mut wait).poll(&mut cx).is_pending() {
                pending.push(wait);
            }
        }
    });
    assert_eq!(counter.0.load(SeqCst), pending.len());
    for mut wait in pending {
        assert!(Pin::new(&mut wait).poll(&mut cx).is_ready());
    }
}
