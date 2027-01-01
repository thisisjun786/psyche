// SPDX-License-Identifier: AGPL-3.0-only
//! Each name of `0.0.1-alpha.1` opens the same package as the new one.
use psyche_system as p;
use std::any::TypeId;

#[test]
fn old_and_new_names_are_the_same_types() {
    fn same<Old: 'static, New: 'static>() {
        assert_eq!(TypeId::of::<Old>(), TypeId::of::<New>());
    }
    same::<p::pieria::Invalid, p::lachesis::Invalid>();
    same::<p::moirai::mind::engine::Engine, p::atropos::mind::engine::Engine>();
    same::<p::larnax::Library, p::themis::Library>();
    same::<p::riya::Gateway, p::rhea::Gateway>();
    same::<p::cradle::World, p::clotho::World>();
    same::<p::record::Sessions, p::session_journal::Sessions>();
    same::<p::fleet::Refusal, p::phoebe::Refusal>();
}

#[test]
fn the_step_machine_is_reachable() {
    assert_eq!(
        TypeId::of::<p::daedalus::Ledger>(),
        TypeId::of::<psys_harness::Ledger>()
    );
}

#[test]
fn the_ledger_adapter_is_reachable() {
    assert_eq!(
        TypeId::of::<p::ledger_pg::PgProjection>(),
        TypeId::of::<psys_ledger_pg::PgProjection>()
    );
}
