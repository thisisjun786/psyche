// SPDX-License-Identifier: AGPL-3.0-only
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let cache = args.next().ok_or("expected cache directory")?;
    let first = args.next().ok_or("expected at least one model ID")?;
    for model in std::iter::once(first).chain(args) {
        psyche_embed::fetch(std::path::Path::new(&cache), &model)?;
        println!("verified {model}");
    }
    Ok(())
}
