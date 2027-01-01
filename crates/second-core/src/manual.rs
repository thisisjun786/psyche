// SPDX-License-Identifier: AGPL-3.0-only
//! How the harbour log works, for the keeper who asks it.
use psys_kit::guide::{Manual, Topic};

#[must_use]
pub fn manual() -> Manual {
    Manual {
        product: "Harbour log",
        version: env!("CARGO_PKG_VERSION"),
        beyond: "",
        topics: vec![
            Topic {
                name: "facts",
                about: "what the notebook remembers",
                text: "The notebook keeps each sentence of yours that starts with \"My\". Say \
                    \"don't keep it\" to leave a detail out. Withdrawing a message takes its facts \
                    with it."
                    .into(),
            },
            Topic {
                name: "tide",
                about: "why the harbour changes while nobody talks",
                text: "The harbour turns at set times, also between conversations. The next \
                    answer knows the news."
                    .into(),
            },
        ],
    }
}
