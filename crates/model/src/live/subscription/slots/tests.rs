// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::live::subscription::{Provider, subscription_diagnostic};
use psys_types::At;

pub(super) const OPUS: &str = "claude-opus-5-6";
pub(super) const HAIKU: &str = "claude-haiku-5-5";
const DAY: u64 = 24 * HOUR;

pub(super) fn settings(names: &[&str], pin: Option<&str>, order: &[&str]) -> Subscription {
    let sign_in = |name: &&str| SignIn {
        account: (*name).into(),
        directory: Some(format!("/{name}").into()),
        managed: false,
    };
    Subscription {
        provider: Provider::Claude,
        sign_ins: names.iter().map(sign_in).collect(),
        pin: pin.map(Into::into),
        order: order.iter().map(|name| (*name).into()).collect(),
        program: None,
        state: None,
        oauth: None,
        cutoff: Default::default(),
    }
}

fn slots(names: &[&str], pin: Option<&str>, order: &[&str]) -> Slots {
    Slots::open(&settings(names, pin, order)).unwrap()
}

/// A provider without a client, such as a direct HTTP connection.
#[derive(Default)]
pub(super) struct Provided {
    asked: Mutex<Vec<String>>,
    measured: Mutex<Vec<String>>,
    /// What each sign-in reports when it is asked for an answer.
    refuses: BTreeMap<&'static str, fn() -> Report>,
    /// Used fraction and hours until the weekly reset.
    room: BTreeMap<&'static str, (f64, u64)>,
}

impl Ask for Provided {
    type Answer = ();
    fn measure<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async {
            self.measured.lock().unwrap().push(slot.account.clone());
            if let Some((used, hours)) = self.room.get(&*slot.account) {
                slot.report(weekly(*used, *hours, false));
            }
        })
    }
    fn ask<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, Result<(), Halt>> {
        Box::pin(async {
            self.asked.lock().unwrap().push(slot.account.clone());
            match self.refuses.get(&*slot.account).map(|report| report()) {
                None => Ok(()),
                Some(report) => {
                    let halt = match &report {
                        Report::AuthError => Halt::SignedOut,
                        _ => Halt::Exhausted,
                    };
                    slot.report(report);
                    Err(halt)
                }
            }
        })
    }
}

pub(super) fn weekly(used: f64, hours: u64, payable: bool) -> Report {
    Report::Headroom {
        name: "weekly".into(),
        window: Window {
            family: None,
            used,
            reset_at: Some(clock::now() + hours * HOUR),
            weekly: true,
        },
        payable,
    }
}

fn reached() -> Report {
    Report::RateLimit {
        family: Some("opus".into()),
        reset_at: Some(clock::now() + 2 * DAY),
    }
}

pub(super) async fn serve(
    slots: &Slots,
    model: &str,
    provider: &Provided,
) -> Result<String, ModelError> {
    let mut account = None;
    let _seat = slots.serve(model, None, &mut account, provider).await?;
    Ok(account.unwrap())
}

#[tokio::test]
async fn a_new_conversation_follows_pin_then_order_then_room_then_the_list() {
    let room = || BTreeMap::from([("a", (0.7, 100)), ("b", (0.5, 100)), ("c", (0.1, 100))]);
    let names = ["a", "b", "c"];
    for (pin, order, room, expected) in [
        (Some("b"), &["c"][..], room(), "b"),
        (None, &["b", "a"], room(), "b"),
        (None, &[], room(), "c"),
        (None, &[], BTreeMap::new(), "a"),
        // Similar room: spend the one that renews within a day first.
        (
            None,
            &[],
            BTreeMap::from([("a", (0.3, 100)), ("b", (0.35, 20)), ("c", (0.32, 23))]),
            "b",
        ),
        (
            None,
            &[],
            BTreeMap::from([("a", (0.3, 100)), ("b", (0.35, 50)), ("c", (0.9, 1))]),
            "a",
        ),
    ] {
        let provider = Provided {
            room,
            ..Provided::default()
        };
        let slots = slots(&names, pin, order);
        assert_eq!(serve(&slots, OPUS, &provider).await.unwrap(), expected);
        // A chosen place needs no measurement.
        let measured = provider.measured.lock().unwrap().len();
        assert_eq!(
            measured,
            if pin.is_some() || !order.is_empty() {
                0
            } else {
                3
            }
        );
    }
}

#[tokio::test]
async fn a_conversation_stays_on_its_sign_in_until_that_closes() {
    let slots = slots(&["a", "b"], Some("a"), &[]);
    slots.remember(OPUS, "b");
    slots.remember(OPUS, "a");
    let provider = Provided::default();
    // The journal's sign-in wins over the pin and over more room elsewhere.
    slots.slots[1].report(weekly(0.9, 100, false));
    for model in [OPUS, OPUS, HAIKU] {
        assert_eq!(serve(&slots, model, &provider).await.unwrap(), "b");
    }
    slots.slots[1].report(reached());
    assert_eq!(serve(&slots, OPUS, &provider).await.unwrap(), "a");
    // Another model family on the same sign-in is still open.
    assert_eq!(serve(&slots, HAIKU, &provider).await.unwrap(), "b");
    // The conversation does not move back by itself.
    slots.slots[1].known.lock().unwrap().limits.clear();
    assert_eq!(serve(&slots, OPUS, &provider).await.unwrap(), "a");
    assert!(provider.measured.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_sign_in_differs_from_a_limit_and_recovers_when_it_answers() {
    let slots = slots(&["a", "b"], None, &["a", "b"]);
    let mut provider = Provided::default();
    provider.refuses.insert("a", || Report::AuthError);
    assert_eq!(serve(&slots, OPUS, &provider).await.unwrap(), "b");
    assert!(slots.slots[0].standing().needs_sign_in);
    assert!(slots.slots[0].standing().limits.is_empty());

    provider.refuses.insert("b", reached);
    let error = serve(&slots, OPUS, &provider).await.unwrap_err();
    let ModelError::Fatal(reason) = error else {
        panic!()
    };
    let stop = subscription_diagnostic(&reason).unwrap();
    assert!(stop.text.contains("or needs a new sign-in"));
    let At(resumes) = stop.resumes.unwrap();
    assert!(resumes.abs_diff(clock::now() + 2 * DAY) < 60_000);
    // Nobody else is left, so each request tries the failed one again.
    provider.refuses.clear();
    assert_eq!(serve(&slots, OPUS, &provider).await.unwrap(), "a");
    assert!(!slots.slots[0].standing().needs_sign_in);
}

#[tokio::test]
async fn the_first_reset_is_reported_once_every_sign_in_is_closed() {
    let slots = slots(&["a", "b"], None, &[]);
    for (slot, hours) in slots.slots.iter().zip([50, 30]) {
        slot.report(Report::RateLimit {
            family: None,
            reset_at: Some(clock::now() + hours * HOUR),
        });
    }
    let provider = Provided::default();
    let error = serve(&slots, OPUS, &provider).await.unwrap_err();
    assert!(provider.asked.lock().unwrap().is_empty());
    let ModelError::Fatal(reason) = error else {
        panic!()
    };
    let stop = subscription_diagnostic(&reason).unwrap();
    assert!(stop.text.contains("reached its limit") && !stop.text.contains("sign-in again"));
    let At(resumes) = stop.resumes.unwrap();
    assert!(resumes.abs_diff(clock::now() + 30 * HOUR) < 60_000);
    assert!(subscription_diagnostic(&format!("{reason} for person@example.invalid")).is_none());
}

#[test]
fn limits_end_at_their_reset_and_are_shared_through_the_state_folder() {
    let folder = tempfile::tempdir().unwrap();
    let mut settings = settings(&["a"], None, &[]);
    settings.state = Some(folder.path().join("state"));
    let open = || Slot::new(&settings, &settings.sign_ins[0]);
    let (first, second) = (open(), open());
    let limit = |family: Option<&str>, at: u64| Report::RateLimit {
        family: family.map(Into::into),
        reset_at: Some(at),
    };
    let now = clock::now();
    first.report(limit(Some("opus"), now + DAY));
    assert_eq!(second.limited(OPUS), Some(now + DAY));
    assert_eq!(second.limited(HAIKU), None);
    second.report(limit(None, now + HOUR));
    // The longer limit counts for the model that both cover.
    assert_eq!(first.limited(OPUS), Some(now + DAY));
    assert_eq!(first.limited(HAIKU), Some(now + HOUR));
    // A shorter window that is also reached does not reopen the longer one.
    first.report(limit(None, now + 7 * DAY));
    second.report(limit(None, now + 5 * HOUR));
    assert_eq!(first.limited(HAIKU), Some(now + 7 * DAY));
    // A reset in the past cannot be right, so the shortest window applies.
    let third = Slot::new(&self::settings(&["b"], None, &[]), &settings.sign_ins[0]);
    third.report(limit(None, now - 1));
    assert!(third.limited(OPUS).unwrap() >= now + WINDOW);
    third
        .known
        .lock()
        .unwrap()
        .limits
        .insert(String::new(), now);
    assert_eq!(third.limited(OPUS), None);
    let stored = std::fs::read_dir(folder.path().join("state")).unwrap();
    for file in stored {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains("\"a\"") && !text.contains("/a"));
    }
}

#[test]
fn a_late_report_about_a_replaced_account_is_ignored() {
    let folder = tempfile::tempdir().unwrap();
    let mut settings = settings(&["a"], None, &[]);
    settings.state = Some(folder.path().into());
    let slot = || Slot::new(&settings, &settings.sign_ins[0]);
    let (early, late) = (slot(), slot());
    let limit = || Report::RateLimit {
        family: None,
        reset_at: Some(clock::now() + DAY),
    };
    early.belongs_to("old");
    early.report_for("old", limit());
    assert!(late.limited(OPUS).is_some());
    late.belongs_to("new");
    assert_eq!(late.limited(OPUS), None);
    // The first process still remembers the old account.
    early.report_for("old", weekly(0.1, 100, true));
    early.report_for("old", limit());
    for slot in [&early, &late] {
        assert_eq!(slot.limited(OPUS), None);
        assert!(!slot.fresh("old") && !slot.fresh("new"));
    }
    early.report_for("new", weekly(0.1, 100, true));
    assert!(late.fresh("new") && !late.fresh("old"));
}

/// A reading informs the choice between accounts. Only a refusal closes one.
#[tokio::test]
async fn an_account_near_or_at_its_limit_is_still_asked() {
    for used in [0.98, 0.99, 1.0] {
        for payable in [true, false] {
            let slots = slots(&["a"], None, &[]);
            let slot = &slots.slots[0];
            slot.report(weekly(used, 30, payable));
            assert!(!slot.guarded() && slot.standing().limits.is_empty());
            assert_eq!(slot.standing().used, Some(used));
            let mut provider = Provided::default();
            assert_eq!(serve(&slots, OPUS, &provider).await.unwrap(), "a");
            // The refusal that follows keeps the reset that was read before it.
            let Some((family, reset_at)) = slot.spent(OPUS) else {
                assert!(used < 1.0);
                continue;
            };
            assert!(family.is_none() && reset_at.is_some());
            slot.refused(OPUS);
            assert_eq!(slot.limited(OPUS), reset_at);
            provider.asked.get_mut().unwrap().clear();
            serve(&slots, OPUS, &provider).await.unwrap_err();
            assert!(provider.asked.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn an_unnamed_refusal_closes_every_model_for_the_shortest_window() {
    let slots = slots(&["a"], None, &[]);
    let slot = &slots.slots[0];
    slot.report(weekly(0.4, 100, false));
    slot.refused(OPUS);
    for model in [OPUS, HAIKU] {
        let until = slot.limited(model).unwrap();
        assert!(until.abs_diff(clock::now() + WINDOW) < 60_000);
    }
}

#[test]
fn a_cutoff_is_the_owners_choice_and_counts_at_once() {
    let folder = tempfile::tempdir().unwrap();
    let mut settings = settings(&["a"], None, &[]);
    settings.state = Some(folder.path().into());
    let mut at = |percent: Option<f64>| {
        settings.cutoff = percent.map(|percent| Cutoff::percent(percent).unwrap());
        Slot::new(&settings, &settings.sign_ins[0])
    };
    let used = |used| weekly(used, 100, true);
    let slot = at(Some(98.0));
    slot.report(used(0.979));
    assert_eq!(slot.limited(OPUS), None);
    slot.report(used(0.98));
    assert!(slot.limited(OPUS).is_some() && slot.standing().limits.len() == 1);
    // Nothing is left early once the setting is gone.
    assert_eq!(at(None).limited(OPUS), None);
    // What one setting closed, another opens. Only a full window stays shut.
    assert_eq!(at(Some(100.0)).limited(OPUS), None);
    slot.report(used(0.9));
    assert_eq!(slot.limited(OPUS), None);
    assert!(at(Some(90.0)).limited(OPUS).is_some());
    slot.report(used(1.0));
    assert!(at(Some(100.0)).limited(OPUS).is_some());
    assert_eq!(at(None).limited(OPUS), None);
    // Nobody pays past this limit, so the cutoff leaves it alone.
    slot.report(weekly(1.0, 100, false));
    assert_eq!(at(Some(90.0)).limited(OPUS), None);
}

/// Older versions closed accounts on a reading. Nothing tells those limits from
/// a refusal, so they end with the update and a real one is learned again.
#[test]
fn a_file_from_before_open_accounts_closes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let mut settings = settings(&["a"], None, &[]);
    settings.state = Some(folder.path().into());
    let slot = || Slot::new(&settings, &settings.sign_ins[0]);
    let file = slot().file.unwrap();
    let until = clock::now() + 100 * HOUR;
    for revision in [None, Some(1), Some(REVISION)] {
        let mut known = serde_json::json!({"owner":"me","limits":{"":until},"payable":["weekly"],
            "windows":{"weekly":{"family":null,"used":0.98,"reset_at":until,"weekly":true}}});
        if let Some(revision) = revision {
            known["revision"] = revision.into();
        }
        std::fs::write(&file, known.to_string()).unwrap();
        let kept = (revision == Some(REVISION)).then_some(until);
        assert_eq!(slot().limited(OPUS), kept, "{revision:?}");
        assert_eq!(slot().standing().used, Some(0.98));
    }
    std::fs::write(&file, r#"{"revision":1}"#).unwrap();
    slot().report(Report::RateLimit {
        family: None,
        reset_at: Some(until),
    });
    assert_eq!(slot().limited(OPUS), Some(until));
}

#[cfg(unix)]
#[test]
fn a_cutoff_that_cannot_be_saved_still_counts_in_this_process() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let mode = |mode| {
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let mut settings = settings(&["a"], None, &[]);
    settings.state = Some(folder.path().into());
    settings.cutoff = Cutoff::percent(98.0);
    let slot = Slot::new(&settings, &settings.sign_ins[0]);
    slot.report(weekly(0.4, 100, true));
    mode(0o500);
    let writable = tempfile::NamedTempFile::new_in(folder.path()).is_ok();
    slot.report(weekly(0.98, 100, true));
    assert!(slot.limited(OPUS).is_some() && slot.limited(OPUS).is_some());
    let other = Slot::new(&settings, &settings.sign_ins[0]);
    // An administrator can write there anyway.
    assert_eq!(other.limited(OPUS).is_some(), writable);
    mode(0o700);
    slot.report(weekly(0.98, 100, true));
    assert!(other.limited(OPUS).is_some());
}
