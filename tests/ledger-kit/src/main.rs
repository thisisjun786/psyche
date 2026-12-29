// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
mod follow;
mod input;
mod ledger;
mod operations;
mod questions;
mod redraw;

use input::Fixture;
use psyche_outlets::{Owner, commit::Unsure};
use std::{env, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn owner(person: &str) -> Result<Owner> {
    Owner::new("ledger", person, "observer").ok_or_else(|| "invalid owner".into())
}
fn error(e: Unsure) -> String {
    e.0
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    let backend = if cfg!(feature = "postgres") {
        "postgres"
    } else {
        "file"
    };
    assert_eq!(env::var("BACKEND")?, backend);
    if args.get(1).is_some_and(|p| p == "init") {
        follow::connect(false).await?;
        return Ok(());
    }
    let data = env::var("DATA")?;
    let mut fixture = Fixture::load(Path::new(&data))?;
    let phase = args.get(1).ok_or("phase required")?;
    let started = std::time::Instant::now();
    let seat = ledger::open(false).await?;
    if phase == "pending" {
        return ledger::pending(&seat, &fixture.groups[args[2].parse::<usize>()?]).await;
    }
    println!("SEAT {backend}");
    let mode = match phase.as_str() {
        "redraw" | "redraw-rebuild" | "derived" | "derived-rebuild" => {
            redraw::prepare(&seat, &mut fixture, phase).await?;
            "rebuild"
        }
        "rebuild" => "rebuild",
        "initial" | "writer" | "server" => {
            ledger::load(&seat, &fixture, phase).await?;
            phase.as_str()
        }
        _ => return Err("unknown phase".into()),
    };
    let view = follow::apply(&seat, &fixture, mode).await?;
    println!("TIME {phase} {}", started.elapsed().as_micros());
    if let Some(path) = env::var_os("PREPARE_READS") {
        operations::prepare(&fixture, Path::new(&data), Path::new(&path))?;
    }
    questions::score(&view, &fixture, Path::new(&data)).await
}
