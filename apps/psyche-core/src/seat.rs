// SPDX-License-Identifier: AGPL-3.0-only
use std::borrow::Cow;

use psys_kit::engines::{Engine, Engines, Kinds};
use psys_runtime::{Module, drive::seat::FileSeat};
#[cfg(test)]
use {
    psys_kit::seat::CoreSeat,
    psys_outlets::seat::{DriverSeat, SourceSeat},
    psys_types::{Owner, Unsure},
    std::path::PathBuf,
};

/// Say the same while a session opens and while a turn waits.
pub(crate) const WAITING: &str =
    "psyche: waiting for engine storage (a write or withdrawal may be running)";

/// Name a wait before the session exists, while a signal still ends the process.
pub(crate) async fn announced<T>(work: impl Future<Output = T>) -> T {
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => result,
        () = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
            eprintln!("{WAITING}");
            work.await
        }
    }
}

pub(crate) mod folders;
mod selection;
#[cfg(test)]
pub(crate) use selection::recovery;
pub(crate) use selection::{
    MARKER, Selected, binding, connected, foreign, publish, select, select_for_chat,
    select_scratch, select_with_notice,
};
pub(crate) use selection::{deliveries, keeps_deliveries};
pub use selection::{remember_in, remember_recovery};

/// What each bundled engine may write, and the part of a run its worker is.
pub(crate) fn engines() -> Engines {
    use Kinds::{Exact, Prefix};
    let engine = |name, module, kinds| Engine {
        name,
        module,
        kinds,
    };
    Engines::new(vec![
        engine(
            "completion",
            Module::Icarus,
            &[
                Exact("edition"),
                Exact("completed"),
                Exact("plan"),
                Exact("artifact"),
                Exact("give_up"),
            ],
        ),
        // The ledger of a goal, and what the core accepted of it.
        engine(
            psys_harness::ENGINE,
            Module::Engine(Cow::Borrowed("Daedalus")),
            &[Exact(psys_harness::KIND)],
        ),
        engine(
            crate::goals::ENGINE,
            Module::Icarus,
            &[Exact(crate::goals::ACCEPTED), Exact(crate::goals::CLOSED)],
        ),
        engine(
            "pieria",
            Module::Icarus,
            &[Prefix("pieria_"), Prefix("lachesis_")],
        ),
        engine(
            "world",
            Module::CRADLE,
            &[Prefix("world_"), Prefix("life_")],
        ),
        // Any space a product declares. It only proposes and notices, so it has nothing but
        // records of its own, or those of a life if people live there.
        engine(
            "space/",
            Module::CRADLE,
            &[Prefix("space_"), Prefix("life_")],
        ),
        // The core itself, for what a space is before anything happens in it.
        engine("clotho", Module::CRADLE, &[Prefix("clotho_")]),
        // Who is who. It is the memory's, and nothing else can rebuild it.
        engine("directory", Module::MOIRAI, &[Prefix("directory_")]),
        engine(
            "moirai",
            Module::MOIRAI,
            // Keep the current journal and correction records until Moirai is replaced.
            &[
                Prefix("mind_"),
                Exact("memory"),
                Exact("draft"),
                Exact("give_up"),
                Exact("selection"),
                Exact("replace"),
            ],
        ),
    ])
    .expect("every engine has one entry")
}

#[cfg(test)]
pub(crate) fn open(path: PathBuf) -> Result<impl CoreSeat, Unsure> {
    let engines = engines();
    let allows = move |engine: &str, owner: &Owner, kind: &str| engines.allows(engine, owner, kind);
    Ok(FileSeat::open(path)?.with_kind_policy(allows))
}

#[cfg(test)]
pub(crate) fn alternate(path: PathBuf) -> impl SourceSeat + DriverSeat {
    psys_kit::seat_test::Alternate(open(path).unwrap())
}
#[cfg(test)]
mod kinds;
