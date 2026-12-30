// SPDX-License-Identifier: AGPL-3.0-only
use psys_record::StreamingMasker;

#[test]
fn every_piece_is_shown_as_it_arrives() {
    let pieces = [
        "token = \"gh",
        "p_1234567890",
        "ABCDE\"\nviolet ",
        "meadow 핀: 13",
    ];
    for mut stream in [
        StreamingMasker::new(vec!["violet meadow".into()]),
        StreamingMasker::model(vec!["violet meadow".into()]),
    ] {
        for piece in pieces {
            assert_eq!(stream.push(piece), piece);
        }
        assert_eq!(stream.finish(), "");
    }
}
