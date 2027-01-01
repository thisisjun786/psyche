// SPDX-License-Identifier: AGPL-3.0-only
//! Local vectors of 384 numbers and remote ones of 2,048 and 4,096 in one
//! database.
use super::{line, pool};
use psys_cognition::mind::{
    claim::Ref,
    ports::{
        Batch,
        EmbeddingSpace::{Compatible, RebuildRequired},
        Item, Mark, Scope, View,
    },
};
use psys_outlets::Owner;
use psys_recall_pg::PgView;

fn vector(dims: usize) -> Vec<f32> {
    let mut vector = vec![0.; dims];
    vector[dims - 1] = 1.;
    vector
}

fn said(id: &str, vector: Vec<f32>) -> Batch {
    Batch {
        said: vec![(line(id, 1), vector)],
        ..Batch::default()
    }
}

fn item(id: &str) -> Item {
    Item::Said(Ref {
        id: id.into(),
        revision: 1,
    })
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn owners_keep_their_own_width_and_never_mix_two() {
    let pool = pool();
    let models = [("local", 384), ("remote", 2048), ("remote", 4096)];
    let mut owners = Vec::new();
    for (name, dims) in models {
        let view = PgView::new(pool.clone(), i32::try_from(dims).unwrap())
            .await
            .unwrap();
        let owner = Owner::new("p", "widths", &format!("a{dims}")).unwrap();
        view.clear(&owner).await.unwrap();
        assert_eq!(view.bound(&owner).await.unwrap(), None);
        let bound = view.bind_embedding(&owner, name, dims).await.unwrap();
        assert_eq!(bound, Compatible);
        let batch = said("first", vector(dims));
        assert!(
            view.supplement(&owner, Mark::default(), &[batch.said[0].0.clone()], &[])
                .await
                .unwrap()
        );
        let filled = [(item("first"), vector(dims))];
        assert!(
            view.supplement(&owner, Mark::default(), &[], &filled)
                .await
                .unwrap()
        );
        owners.push((view, owner, name, dims));
    }
    let db = pool.get().await.unwrap();
    for (view, owner, name, dims) in &owners {
        let space = view.bound(owner).await.unwrap().unwrap();
        assert_eq!((space.name.as_str(), space.dims), (*name, *dims));
        let scope = Scope::default();
        let hits = view.by_meaning(owner, &vector(*dims), scope, 9).await;
        let hits = hits.unwrap();
        assert_eq!(hits.len(), 1);
        assert!((hits[0].score - 1.).abs() < 1e-5);
        for (other, _, name, width) in &owners {
            if width == dims {
                continue;
            }
            // Neither a binding nor a write of another width gets in, also when
            // only the size differs.
            let bound = other.bind_embedding(owner, name, *width).await.unwrap();
            assert_eq!(bound, RebuildRequired);
            let mut batch = said("second", vector(*width));
            batch.upto.record = 1;
            assert!(other.apply(owner, &batch).await.is_err());
            let words = [line("third", 2)];
            let filled = [(item("third"), vector(*width))];
            let fill = other.supplement(owner, Mark::default(), &words, &filled);
            assert!(fill.await.is_err());
        }
        let sizes: Vec<i32> = db
            .query(
                "SELECT DISTINCT d.dims FROM psyche_atropos.docs d
                 WHERE owner=$1 AND embedding IS NOT NULL",
                &[&format!(r#"["p","widths","a{dims}"]"#)],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(sizes, [i32::try_from(*dims).unwrap()]);
        assert_eq!(view.mark(owner).await.unwrap(), Mark::default());
    }

    // Starting over frees an owner for the other model.
    let (local, owner, ..) = &owners[0];
    let (remote, _, name, dims) = &owners[1];
    remote.clear(owner).await.unwrap();
    let bound = remote.bind_embedding(owner, name, *dims).await.unwrap();
    assert_eq!(bound, Compatible);
    let bound = local.bind_embedding(owner, "local", 384).await.unwrap();
    assert_eq!(bound, RebuildRequired);

    // Without a binding the first vector decides.
    remote.clear(owner).await.unwrap();
    let mut batch = said("first", vector(384));
    batch.upto.record = 1;
    local.apply(owner, &batch).await.unwrap();
    let mut batch = said("second", vector(*dims));
    batch.upto.record = 2;
    assert!(remote.apply(owner, &batch).await.is_err());
    for (view, owner, ..) in &owners {
        view.clear(owner).await.unwrap();
    }
}
