// SPDX-License-Identifier: MIT
mod layers;

fn main() {
    let profiles = serde_json::json!({
        "coding": layers::arms(&["coding".into()], &["read", "edit", "shell"]),
        "support": layers::arms(&[], &[]),
        "trap": layers::arms(&[], &["edit"]),
    });
    println!("{profiles}");
}
