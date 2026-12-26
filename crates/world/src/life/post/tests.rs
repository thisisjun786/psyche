// SPDX-License-Identifier: MIT
use super::*;
use crate::life::support::*;

fn outside(time: Ms, to: &[&str]) -> Body {
    Body::In(In {
        source: "harbor".into(),
        revision: 3,
        author: "visitor".into(),
        to: to.iter().map(|s| s.to_string()).collect(),
        text: "High tide.".into(),
        at: time,
    })
}

fn bedtime(post: Option<&str>) -> Body {
    Body::Sleep(Sleep {
        agent: "reed".into(),
        day: 0,
        at: at(0, 23, 30),
        next_wake: at(1, 7, 30),
        went: vec![],
        summary: None,
        post: post.map(String::from),
        shifts: vec![],
        matters: vec![],
    })
}

fn wake(agent: &str, day: u32, posts: &[Seq]) -> Body {
    Body::Wake(Wake {
        agent: agent.into(),
        day,
        at: at(day.into(), 8, 0),
        until: at(day.into(), 22, 0),
        tries: vec![],
        plans: vec![],
        read: posts.to_vec(),
        comments: posts
            .iter()
            .map(|&post| Comment {
                post,
                text: format!("Day {day}"),
            })
            .collect(),
        gave_up: false,
    })
}

#[test]
fn only_public_words_and_bedtime_posts_appear_in_time_order() {
    let time = at(1, 1, 0);
    let life = fold(
        &setting(),
        &[
            ("quiet".into(), 0, bedtime(None)),
            ("letter".into(), time, outside(time, &["kite"])),
            ("sleep".into(), time, bedtime(Some("Low tide."))),
            ("late".into(), time, outside(at(0, 22, 0), &[])),
            ("news".into(), time, outside(time, &[])),
        ],
    );
    let posts = timeline(&life, at(0, 22, 0));
    assert_eq!(posts.iter().map(|p| p.0).collect::<Vec<_>>(), [4, 3, 5]);
    let night = posts[1].1;
    assert_eq!(night.at, at(0, 23, 30));
    assert_eq!(
        (&*night.author, &*night.text, &night.source),
        ("reed", "Low tide.", &None)
    );
    let news = posts[2].1;
    assert_eq!((&*news.author, &*news.text), ("visitor", "High tide."));
    assert_eq!(news.source, Some(("harbor".into(), 3)));
    assert_eq!(timeline(&life, time), [(5, news)]);
}

#[test]
fn unread_excludes_own_and_already_shown_posts_per_reader() {
    let life = fold(
        &setting(),
        &[
            ("sleep".into(), 1, bedtime(Some("Waves"))),
            ("late".into(), 2, outside(at(0, 12, 0), &[])),
            ("wake".into(), 3, wake("kite", 1, &[2])),
        ],
    );
    assert_eq!(unread(&life, "reed"), [2]);
    assert_eq!(unread(&life, "kite"), [1]);
    assert_eq!(unread(&life, "fern"), [2, 1]);
}

#[test]
fn each_other_reader_comments_once_at_first_waking() {
    let life = fold(
        &setting(),
        &[
            ("sleep".into(), 1, bedtime(Some("Waves"))),
            ("self".into(), 2, wake("reed", 1, &[1])),
            ("first".into(), 3, wake("kite", 1, &[1, 1, 99])),
            ("second".into(), 4, wake("fern", 1, &[1])),
            ("again".into(), 5, wake("kite", 2, &[1])),
        ],
    );
    assert_eq!(life.posts.len(), 1);
    let post = &life.posts[&1];
    assert_eq!(post.read_by, ["kite".into(), "fern".into()].into());
    assert_eq!(
        post.comments,
        [
            ("kite".into(), at(1, 8, 0), "Day 1".into()),
            ("fern".into(), at(1, 8, 0), "Day 1".into())
        ]
    );
}

#[test]
fn withdrawing_a_post_removes_its_comments_without_retargeting() {
    let s = setting();
    let records = [
        record(1, "outside", 1, &outside(1, &[])),
        record(2, "sleep", 2, &bedtime(Some("Waves"))),
        record(3, "wake", 3, &wake("kite", 1, &[1])),
    ];
    let mut before = Life::start(&s);
    let mut after = Life::start(&s);
    for rec in &records {
        before.apply(&s, rec).unwrap();
        if rec.seq != 1 {
            after.apply(&s, rec).unwrap();
        }
    }
    assert_eq!(timeline(&before, 0)[0].1.comments.len(), 1);
    assert_eq!(timeline(&after, 0), [(2, &before.posts[&2])]);
}
