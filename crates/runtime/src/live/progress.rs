// SPDX-License-Identifier: AGPL-3.0-only
//! A small live view of a command that still runs. It carries at most two
//! short lines, a few times a second at most, and never enters the journal.
use super::*;
use psys_session_journal::tools::Output;
use std::time::Duration;

/// How often the output is looked at.
const STEP: Duration = Duration::from_millis(500);
/// Silence is told after this long and again after as much.
const QUIET: u64 = 30;
/// Enough bytes for two lines of ordinary output.
const LOOK: usize = 4096;
const LINES: usize = 2;
const WIDTH: usize = 160;

pub(super) struct Preview {
    feed: Feed,
    run: RunId,
    call_id: String,
    /// Set once something was withdrawn. The complete result is then checked
    /// for copies, which a preview cannot be.
    hidden: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Preview {
    /// Runs until dropped.
    pub(super) async fn follow(self, output: Output) {
        let (mut seen, mut shown, mut told) = (0, Vec::new(), 0);
        let mut ticks = tokio::time::interval(STEP);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticks.tick().await;
        loop {
            ticks.tick().await;
            let total = output.total();
            let mut news = false;
            if total != seen {
                seen = total;
                let lines = last_lines(&output.text(LOOK));
                news = lines != shown;
                shown = lines;
            }
            let quiet = output.quiet().as_secs() / QUIET * QUIET;
            if news || quiet != told {
                told = quiet;
                self.tell(&shown, (quiet > 0).then_some(quiet));
            }
        }
    }
}

impl Preview {
    /// A withdrawal clears the previews under the same lock, so none that it
    /// did not see can follow it.
    fn tell(&self, lines: &[String], quiet: Option<u64>) {
        let mut log = self.feed.log.lock().expect("event log");
        let lines = if (self.hidden)() { &[] } else { lines };
        log.push(Event {
            run: self.run,
            seq: None,
            kind: EventKind::ToolProgress {
                call_id: self.call_id.clone(),
                lines: lines.to_vec(),
                quiet,
            },
        });
        drop(log);
        self.feed.changed.send_replace(());
    }
}

impl driver::Driver {
    /// None for a child, whose own events have no readers.
    pub(super) fn preview(&self, act: Act) -> Result<Option<Preview>, Error> {
        if self.feed.parent.is_some() {
            return Ok(None);
        }
        Ok(Some(Preview {
            feed: self.feed.clone(),
            run: self.session.run(),
            call_id: self.call(act)?.0,
            hidden: {
                let withdrawn = self.session.withdrawal_filter();
                Box::new(move || withdrawn.requires_buffering())
            },
        }))
    }
}

/// The last lines a person could read. A progress bar redraws one line, so
/// only what stands there now counts.
fn last_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<_> = text
        .rsplit('\n')
        .filter_map(|line| line.rsplit('\r').map(plain).find(|part| !part.is_empty()))
        .take(LINES)
        .collect();
    lines.reverse();
    lines
}

/// One line without terminal control, or nothing if it is not text.
fn plain(line: &str) -> String {
    let mut text = String::new();
    let mut broken = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // A control sequence ends at its first letter.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // A title or link ends with a bell or a string terminator.
                Some(']' | 'P' | '_' | '^') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || c == '\u{1b}' && chars.next_if_eq(&'\\').is_some() {
                            break;
                        }
                    }
                }
                Some('(' | ')') => drop(chars.next()),
                _ => {}
            },
            '\u{fffd}' => broken += 1,
            '\t' => text.push(' '),
            // These hide or reorder what stands beside them.
            '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}' => {}
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    if broken * 4 > text.chars().count() {
        return String::new();
    }
    crate::compact::clip(&text, WIDTH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_short_readable_lines_are_shown() {
        for (text, lines) in [
            ("", &[][..]),
            ("one\ntwo\n\nthree\n\n", &["two", "three"]),
            ("\u{1b}[32mok\u{1b}[0m   \n", &["ok"]),
            ("\u{1b}]0;title\u{7}ready", &["ready"]),
            (
                "\u{1b}]8;;https://x\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                &["link"],
            ),
            // The bar as it stands now, also right after it was cleared.
            (" 10%\r 55%\r", &["55%"]),
            ("a\r\nb\r\n", &["a", "b"]),
            ("text\n\u{0}\u{1}\u{fffd}\u{fffd}x\n", &["text"]),
            ("safe\u{202e}evil", &["safeevil"]),
            ("cut \u{1b}[3", &["cut"]),
        ] {
            assert_eq!(last_lines(text), lines, "{text:?}");
        }
        let long = last_lines(&"가".repeat(500));
        assert_eq!(long[0].chars().count(), WIDTH + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn changes_are_told_at_a_bounded_pace() {
        let feed = Feed::new();
        let preview = Preview {
            feed: feed.clone(),
            run: RunId(1),
            call_id: "a".into(),
            hidden: Box::new(|| false),
        };
        let output = Output::default();
        let task = tokio::spawn(preview.follow(output.clone()));
        for n in 0..1000 {
            output.push(format!("line {n}\n").as_bytes());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
        task.abort();
        let log = feed.log.lock().unwrap();
        // Five seconds of flood, then nothing new to tell.
        assert!((5..=11).contains(&log.previews.len()));
        let EventKind::ToolProgress { lines, quiet, .. } = &log.previews.back().unwrap().1.kind
        else {
            panic!("expected progress");
        };
        assert_eq!(lines, &["line 998", "line 999"]);
        assert_eq!(*quiet, None);
        assert!(log.kept.is_empty());
    }

    #[test]
    fn a_withdrawal_silences_lines_that_were_shown_before() {
        let feed = Feed::new();
        let hidden = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gone = hidden.clone();
        let preview = Preview {
            feed: feed.clone(),
            run: RunId(1),
            call_id: "a".into(),
            hidden: Box::new(move || gone.load(std::sync::atomic::Ordering::Acquire)),
        };
        let shown = ["words".to_owned()];
        preview.tell(&shown, None);
        hidden.store(true, std::sync::atomic::Ordering::Release);
        preview.tell(&shown, Some(30));
        let log = feed.log.lock().unwrap();
        let lines: Vec<_> = (log.previews.iter())
            .map(|(_, event)| match &event.kind {
                EventKind::ToolProgress { lines, .. } => lines.len(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(lines, [1, 0]);
    }

    #[test]
    fn what_only_mattered_for_a_moment_is_not_kept_for_good() {
        let feed = Feed::new();
        let child = psys_types::SessionKey {
            owner: psys_types::Owner::new("app", "reader", "guide").unwrap(),
            name: "child".into(),
        };
        for n in 0..3 * PREVIEWS {
            let kind = match n % 3 {
                0 => EventKind::ChildActivity {
                    child: child.clone(),
                    call_id: "a".into(),
                    tool: None,
                },
                1 => EventKind::TaskEnded {
                    id: "task-1".into(),
                    how: psys_types::How::Done,
                },
                _ => EventKind::Text("b".into()),
            };
            feed.transient(RunId(1), kind);
        }
        let log = feed.log.lock().unwrap();
        assert!(log.kept.is_empty());
        assert_eq!(log.previews.len(), PREVIEWS);
    }
}
