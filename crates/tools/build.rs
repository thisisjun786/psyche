// SPDX-License-Identifier: AGPL-3.0-only
//! Name this build of the tools after its own sources. The host and its worker
//! are two programs that can come from different builds of one version, and only
//! this name tells them apart. It holds no time, path or machine, so the same
//! sources have the same name everywhere.
use std::{fs, io, path::Path};

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=src");
    println!("cargo::rerun-if-changed=build.rs");
    let mut files = Vec::new();
    collect(Path::new("src"), "", &mut files)?;
    files.sort();
    // FNV-1a. It only has to notice a change, and nobody forges it.
    let mut build = 0xcbf2_9ce4_8422_2325_u64;
    for (name, bytes) in &files {
        let sizes = [name.len(), bytes.len()].map(|size| (size as u64).to_le_bytes());
        for byte in sizes.iter().flatten().chain(name.as_bytes()).chain(bytes) {
            build = (build ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo::rustc-env=PSYCHE_TOOLS_BUILD={build:016x}");
    Ok(())
}

fn collect(folder: &Path, above: &str, files: &mut Vec<(String, Vec<u8>)>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        // Editors leave hidden files of their own here.
        let Some(name) = name.to_str().filter(|name| !name.starts_with('.')) else {
            continue;
        };
        let path = format!("{above}{name}");
        if entry.file_type()?.is_dir() {
            collect(&entry.path(), &format!("{path}/"), files)?;
        } else {
            files.push((path, fs::read(entry.path())?));
        }
    }
    Ok(())
}
