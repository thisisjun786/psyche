use std::collections::BTreeSet;

/// The host passes references to original items, never a re-rendered transcript.
/// For ordinary shortening include the prior summary with its full source set.
/// For withdrawal pass the original lines instead, excluding derived summaries.
#[derive(Debug, PartialEq, Eq)]
pub struct Inputs<'a, Item, Source> {
    pub items: Vec<&'a Item>,
    pub from: Vec<Source>,
}

impl<'a, Item, Source: Ord + Clone + 'a> Inputs<'a, Item, Source> {
    /// `fallen` is the answer from the commit seat. A mixed-source note is
    /// indivisible. User, model and tool items have empty source lists.
    pub fn collect(
        original: impl IntoIterator<Item = (&'a Item, &'a [Source])>,
        fallen: &[Source],
    ) -> Self {
        let gone: BTreeSet<_> = fallen.iter().collect();
        let mut used = BTreeSet::new();
        let mut items = Vec::new();
        for (item, sources) in original {
            if sources.iter().any(|s| gone.contains(s)) {
                continue;
            }
            used.extend(sources);
            items.push(item);
        }
        Self {
            items,
            from: used.into_iter().cloned().collect(),
        }
    }
}

/// A changed summary must be recorded with `Withdrawn` before further use.
/// Affected summaries yield clean inputs, never the previous summary.
/// `None` means that no source of this summary was withdrawn.
pub fn refresh<'a, Item: 'a, Source: Ord + Clone + 'a>(
    previous: &[Source],
    fallen: &[Source],
    original: impl IntoIterator<Item = (&'a Item, &'a [Source])>,
) -> Option<Inputs<'a, Item, Source>> {
    previous
        .iter()
        .any(|source| fallen.contains(source))
        .then(|| Inputs::collect(original, fallen))
}
