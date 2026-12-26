// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Every order of two drivers on one seat: a crash at any point, a withdrawal, a stop and a start, giving way, an answer
//! that is not known to be written. Two steps, the second made from the record of the first.
use super::common::{Data, Engine, Seat};
use psyche_outlets::{At, Json, Owner, commit::*, outlets::SourceRef, seat_test::block};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};
const HOLD: u64 = 10;
const TRIES: u8 = 2;
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum At_ {
    Look,
    Chosen(u8),
    Asking(u8, u64, u64),
    Answered(u8, u64, u64),
    GiveUp(u8, u64, u64),
}
#[derive(Clone)]
struct W {
    data: Data,
    now: u64,
    p: [At_; 2],
    crashes: u8,
    withdrawn: bool,
    switched: u8,
    yields: u8,
    unsure: u8,
}
type Print = (
    Vec<(StepKey, String)>,
    Vec<(StepKey, (u64, u64))>,
    Vec<(StepKey, u8)>,
    (bool, u64),
    u64,
    [At_; 2],
    [u8; 4],
    bool,
);
fn owner() -> Owner {
    Owner::new("app", "p", "a").unwrap()
}
fn src(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}
fn seat(d: &Data, off: &'static str) -> Seat {
    Seat {
        data: Arc::new(Mutex::new(d.clone())),
        off,
    }
}
fn step(w: &W, n: u8) -> Option<Step> {
    let basis = if n == 0 {
        vec![src("s")]
    } else {
        vec![src(&format!(
            "record:{}",
            w.data.records.iter().find(|r| r.key.0 == "0")?.seq
        ))]
    };
    Some(Step {
        engine: "e".into(),
        owner: owner(),
        key: StepKey(n.to_string()),
        basis,
        seen: None,
    })
}
/// What `next` of an engine sees: which steps are finished.
fn due(w: &W, off: &'static str) -> Option<Step> {
    let done = block(seat(&w.data, off).done("e", &owner(), 0, 9)).unwrap();
    (0..2)
        .filter(|n| !done.iter().any(|(_, k)| k.0 == n.to_string()))
        .find_map(|n| step(w, n))
}
fn print(w: &W) -> Print {
    // Fences are only compared, so they are numbered from the ones still in use.
    let mut f: Vec<u64> = w
        .data
        .held
        .values()
        .map(|h| h.0)
        .chain(w.p.iter().filter_map(|p| match p {
            At_::Look | At_::Chosen(_) => None,
            At_::Asking(_, _, f) | At_::Answered(_, _, f) | At_::GiveUp(_, _, f) => Some(*f),
        }))
        .collect();
    f.sort();
    f.dedup();
    let nf = |x: u64| f.iter().position(|y| *y == x).unwrap() as u64;
    let e = &w.data.engines["e"];
    let np = |p: &At_| match *p {
        At_::Look => At_::Look,
        At_::Chosen(n) => At_::Chosen(n),
        At_::Asking(n, g, x) => At_::Asking(n, e.generation - g, nf(x)),
        At_::Answered(n, g, x) => At_::Answered(n, e.generation - g, nf(x)),
        At_::GiveUp(n, g, x) => At_::GiveUp(n, e.generation - g, nf(x)),
    };
    (
        w.data
            .records
            .iter()
            .map(|r| (r.key.clone(), r.proposal.kind.clone()))
            .collect(),
        w.data
            .held
            .iter()
            .map(|(k, h)| (k.clone(), (nf(h.0), h.1.saturating_sub(w.now))))
            .collect(),
        w.data
            .tries
            .iter()
            .map(|(k, t)| (k.clone(), (*t).min(TRIES)))
            .collect(),
        (e.on, 0),
        0,
        [np(&w.p[0]), np(&w.p[1])],
        [w.crashes, w.switched, w.yields, w.unsure],
        w.withdrawn,
    )
}
fn nexts(w: &W, off: &'static str) -> Result<Vec<(String, W)>, String> {
    let mut v = vec![];
    for i in 0..2 {
        let mut go = |s: &str, n: W| v.push((format!("{s} {i}"), n));
        if w.crashes < 2 && w.p[i] != At_::Look {
            let mut n = w.clone();
            n.p[i] = At_::Look;
            n.crashes += 1;
            go("crash", n);
        }
        match w.p[i].clone() {
            At_::Look => {
                if let Some(s) = due(w, off) {
                    let mut n = w.clone();
                    n.p[i] = At_::Chosen(s.key.0.parse().unwrap());
                    go("choose", n);
                }
            }
            At_::Chosen(k) => {
                if let Some(s) = step(w, k) {
                    let st = seat(&w.data, off);
                    let c = block(st.claim(s, At(w.now), HOLD, TRIES)).unwrap();
                    let mut n = w.clone();
                    n.data = st.data.lock().unwrap().clone();
                    match c {
                        Claimed::Yours(c) => {
                            let live = |p: &At_| matches!(*p, At_::Asking(m, _, f) | At_::Answered(m, _, f) if m == k && w.data.held.get(&StepKey(k.to_string())).is_some_and(|h| h.0 == f && h.1 > w.now));
                            if live(&w.p[1 - i]) {
                                return Err(format!("step {k} is held by two"));
                            }
                            n.p[i] = At_::Asking(k, c.generation(), c.fence());
                            go("claim", n);
                        }
                        Claimed::GiveUp(c) => {
                            n.p[i] = At_::GiveUp(k, c.generation(), c.fence());
                            go("give up", n);
                        }
                        Claimed::Held(u) => {
                            n.now = u.0;
                            n.p[i] = At_::Look;
                            go("wait", n);
                        }
                        Claimed::Already | Claimed::No(_) => {
                            n.p[i] = At_::Look;
                            go("not mine", n);
                        }
                    }
                }
            }
            At_::Asking(k, g, f) => {
                let mut n = w.clone();
                n.p[i] = At_::Answered(k, g, f);
                go("answer", n);
                if w.yields < 1 {
                    let mut n = w.clone();
                    let st = seat(&w.data, off);
                    block(st.release(Claim::issue(step(w, k).unwrap(), g, f))).unwrap();
                    n.data = st.data.lock().unwrap().clone();
                    n.p[i] = At_::Look;
                    n.yields += 1;
                    go("give way", n);
                }
            }
            At_::Answered(k, g, f) | At_::GiveUp(k, g, f) => {
                let s = step(w, k).unwrap();
                let kind = if matches!(w.p[i], At_::GiveUp(..)) {
                    "none"
                } else {
                    "memory"
                };
                let p = Proposal {
                    kind: kind.into(),
                    at: At(0),
                    body: Json("{}".into()),
                    made_from: s.basis.clone(),
                };
                let st = seat(&w.data, off);
                let r = block(st.commit(Claim::issue(s, g, f), p)).unwrap();
                let mut n = w.clone();
                n.data = st.data.lock().unwrap().clone();
                n.p[i] = At_::Look;
                if let Committed::Written(_) = r {
                    if w.withdrawn {
                        return Err("committed from a withdrawn source".into());
                    }
                    if !w.data.engines["e"].on {
                        return Err("committed while stopped".into());
                    }
                }
                go("commit", n.clone());
                if w.unsure < 1 {
                    n.unsure += 1;
                    go("commit, answer lost", n);
                }
            }
        }
    }
    if !w.withdrawn {
        let mut n = w.clone();
        n.withdrawn = true;
        n.data.sources.insert("s".into(), None);
        v.push(("withdraw".into(), n));
    }
    if w.switched < 2 {
        let mut n = w.clone();
        let e: &mut Engine = n.data.engines.get_mut("e").unwrap();
        e.on = !e.on;
        e.generation += 1;
        n.switched += 1;
        v.push((if n.switched == 1 { "stop" } else { "start" }.into(), n));
    }
    Ok(v)
}
fn check(w: &W, off: &'static str) -> Result<(), String> {
    for k in ["0", "1"] {
        if w.data.records.iter().filter(|r| r.key.0 == k).count() > 1 {
            return Err(format!("step {k} is committed twice"));
        }
    }
    if w.withdrawn
        && !block(seat(&w.data, off).read("e", &owner(), 0, 9))
            .unwrap()
            .is_empty()
    {
        return Err("a withdrawn thing is read".into());
    }
    Ok(())
}
fn explore(off: &'static str) -> Result<usize, String> {
    let mut data = Data::default();
    data.engines.insert(
        "e".into(),
        Engine {
            on: true,
            generation: 1,
        },
    );
    data.sources.insert("s".into(), Some(1));
    let first = W {
        data,
        now: 0,
        p: [At_::Look, At_::Look],
        crashes: 0,
        withdrawn: false,
        switched: 0,
        yields: 0,
        unsure: 0,
    };
    let mut seen = HashSet::from([print(&first)]);
    let mut q = VecDeque::from([(first, String::new())]);
    let (mut to, mut ends): (HashMap<Print, Vec<Print>>, Vec<Print>) = (HashMap::new(), vec![]);
    while let Some((w, path)) = q.pop_front() {
        let here = print(&w);
        // Good ends: both steps done, or nothing may be done any more.
        if w.data.records.len() == 2 || w.withdrawn || !w.data.engines["e"].on {
            ends.push(here.clone());
        }
        for (s, n) in nexts(&w, off).map_err(|e| format!("{e}: {path}"))? {
            let path = format!("{path} > {s}");
            check(&n, off).map_err(|e| format!("{e}: {path}"))?;
            let p = print(&n);
            to.entry(p.clone()).or_default().push(here.clone());
            if seen.insert(p) {
                q.push_back((n, path));
            }
        }
    }
    let mut ok: HashSet<Print> = ends.iter().cloned().collect();
    while let Some(p) = ends.pop() {
        for b in to.get(&p).into_iter().flatten() {
            if ok.insert(b.clone()) {
                ends.push(b.clone());
            }
        }
    }
    if ok.len() != seen.len() {
        return Err(format!(
            "{} places never reach an end",
            seen.len() - ok.len()
        ));
    }
    Ok(seen.len())
}
#[test]
fn no_order_breaks_the_contract() {
    let r = explore("");
    println!("{r:?}");
    assert!(r.is_ok(), "{r:?}");
}
#[test]
fn a_seat_without_a_rule_breaks_in_some_order() {
    let missed: Vec<_> = [
        "already",
        "held",
        "fence",
        "withdrawn",
        "generation",
        "read-withdrawn",
        "chain",
    ]
    .into_iter()
    .filter(|o| {
        let r = explore(o);
        println!("{o}: {r:?}");
        r.is_ok()
    })
    .collect();
    assert!(missed.is_empty(), "missed {missed:?}");
}
