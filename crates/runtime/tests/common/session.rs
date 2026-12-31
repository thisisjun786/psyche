// SPDX-License-Identifier: AGPL-3.0-only
//! A child's result ends with the session a later call can continue. Its name
//! is random, so a scene that compares whole texts takes it out here.

pub fn without_session(text: &str) -> String {
    let mut text = text.to_owned();
    while let Some(start) = text.find("\n\n[child session: child-") {
        let length = text[start..].find(']').expect("a closed session name") + 1;
        text.replace_range(start..start + length, "");
    }
    text
}
