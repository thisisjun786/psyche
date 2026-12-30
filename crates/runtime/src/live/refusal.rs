// SPDX-License-Identifier: AGPL-3.0-only
use psys_record::{MASKED_ARGUMENTS, mask_received_fields};
use psys_types::Block;

/// Why the driver refuses a call. Never quotes the arguments.
pub(super) struct MaskedCall {
    pub category: &'static str,
}

/// Count calls, not blocks. Adjacent text can merge later in the stream.
pub(super) fn mask_fields(
    blocks: &mut [Block],
    hidden: &[String],
    refusals: &mut Vec<(usize, MaskedCall)>,
) -> Option<()> {
    let withheld =
        |block: &Block| matches!(block, Block::Call { args, .. } if args.0 == MASKED_ARGUMENTS);
    let mut offset = 0;
    for block in blocks {
        let by_host = withheld(block);
        mask_received_fields(std::slice::from_mut(block), hidden)?;
        if withheld(block) {
            let category = if by_host {
                "withheld arguments"
            } else {
                "invalid argument JSON"
            };
            refusals.push((offset, MaskedCall { category }));
        }
        offset += usize::from(matches!(block, Block::Call { .. }));
    }
    Some(())
}

#[test]
fn only_withheld_or_malformed_arguments_are_refused() {
    let call = |raw: &str| Block::Call {
        item_id: None,
        id: "reused".into(),
        tool: "read".into(),
        args: psys_types::Json(raw.into()),
    };
    let clean = call(r#"{ "name":"password=spring882", "key":"example-private-917" }"#);
    let mut blocks = [
        clean.clone(),
        Block::Text("next".into()),
        call(r#"{"name":"#),
        call(MASKED_ARGUMENTS),
    ];
    let mut refusals = Vec::new();
    mask_fields(&mut blocks, &["example-private-917".into()], &mut refusals).unwrap();
    let refusals: Vec<_> = refusals.iter().map(|(i, m)| (*i, m.category)).collect();
    assert_eq!(
        refusals,
        [(1, "invalid argument JSON"), (2, "withheld arguments")]
    );
    assert_eq!(blocks[0], clean);
    assert_eq!(blocks[2], call(MASKED_ARGUMENTS));
}
