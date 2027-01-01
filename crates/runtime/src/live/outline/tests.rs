// SPDX-License-Identifier: AGPL-3.0-only
#![expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
use super::*;

struct Fixed(fn(Printed) -> Shown);
impl Outline for Fixed {
    fn outline(&self, printed: Printed, _: Cancel) -> BoxFuture<'_, Shown> {
        Box::pin(async move { (self.0)(printed) })
    }
}

struct Silent;
impl Outline for Silent {
    fn outline(&self, _: Printed, _: Cancel) -> BoxFuture<'_, Shown> {
        Box::pin(std::future::pending())
    }
}

async fn ask(outline: impl Outline + 'static, mut result: ActResult) -> (ActResult, usize) {
    let question = Question {
        outline: Arc::new(outline),
        tool: "shell".into(),
        args: "{}".into(),
        focus: Focus::default(),
        withdrawn: vec![],
    };
    let gaps = question.ask(&mut result).await;
    (result, gaps.iter().map(Range::len).sum())
}

#[tokio::test(start_paused = true)]
async fn an_outline_that_fails_changes_nothing() {
    let text = "한 줄\n".repeat(100);
    let done = || ActResult::Completed(text.clone());
    let cut = |printed: Printed| Shown::Without(vec![4..printed.text.len() + 9]);
    // Rounded outward to whole characters and clipped to the text.
    assert_eq!(ask(Fixed(cut), done()).await, (done(), text.len() - 4));
    assert_eq!(
        ask(Fixed(|_| panic!("a broken outline")), done()).await,
        (done(), 0)
    );
    assert_eq!(ask(Silent, done()).await, (done(), 0));
    let short = ActResult::Completed("한 줄".into());
    for other in [
        short,
        ActResult::Failed(text.clone()),
        ActResult::Unknown,
        ActResult::Interrupted,
        ActResult::Quoted {
            files: vec![],
            text: text.clone(),
            from: vec![],
        },
        ActResult::Stopped {
            gone: true,
            text: text.clone(),
        },
    ] {
        let never = Fixed(|_| panic!("nobody asks about this"));
        assert_eq!(ask(never, other.clone()).await, (other, 0));
    }
    let (other, _) = ask(Fixed(|_| Shown::Instead("sorted".into())), done()).await;
    assert_eq!(other, ActResult::Completed("sorted".into()));
}

#[test]
fn both_ends_show_only_if_everything_left_fits() {
    let view = psys_types::output::VIEW;
    let text = "a".repeat(view * 2);
    let entry = |result: ActResult, gap: Range<usize>| {
        let mut entry = result.into_entry("call".into());
        leave_out(&mut entry, std::slice::from_ref(&gap));
        match entry {
            Entry::ToolResult { view, gaps, .. } => (view, gaps),
            other => panic!("{other:?}"),
        }
    };
    let done = || ActResult::Completed(text.clone());
    let fits = 10..view + 10;
    assert_eq!(entry(done(), fits.clone()), (0..view * 2, vec![fits]));
    assert_eq!(entry(done(), 10..20), (0..usize::MAX, vec![10..20]));
    // Not for this text.
    assert_eq!(entry(done(), 10..view * 3), (0..usize::MAX, vec![]));
    let failed = ActResult::Failed(text.clone());
    assert_eq!(entry(failed, 10..20), (0..usize::MAX, vec![]));
}
