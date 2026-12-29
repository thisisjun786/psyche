// SPDX-License-Identifier: AGPL-3.0-only
mod layers;

fn main() {
    let profiles = serde_json::json!({
        "coding": layers::arms(&["coding".into()], &["read", "edit", "shell"]),
        "support": layers::arms(&[], &[]),
        "trap": layers::arms(&[], &["edit"]),
    });
    println!("{profiles}");
}
