// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use fixture::Fixture;
use psyche_cognition::mind::recall::MemoryView;

async fn incompatible(name: &str, dims: usize) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ledger = Ledger::open(dir.path(), "space")?;
    let owner = ledger.owner()?;
    bind(&ledger, &Fixture)?;
    let view = MemoryView::default();
    assert_eq!(
        view.bind_embedding(&owner, name, dims).await.unwrap(),
        EmbeddingSpace::Compatible
    );
    let mark = view.mark(&owner).await.unwrap();
    // Check both the caught-up fast path and a row that would write a vector.
    for input in [
        "",
        r#"{"session":"s","id":"1","speaker":"Mira","at":"2025-01-01T00:00:00Z","text":"Oslo"}"#,
    ] {
        ledger.stage(input.as_bytes())?;
        let before: i64 = ledger
            .db
            .query_row("SELECT total_changes()", [], |r| r.get(0))?;
        let error = project(&mut ledger, &Fixture, &view).await.unwrap_err();
        assert!(error.to_string().contains("rebuild the projection"));
        assert_eq!(view.mark(&owner).await.unwrap(), mark);
        let after: i64 = ledger
            .db
            .query_row("SELECT total_changes()", [], |r| r.get(0))?;
        assert_eq!(before, after);
        assert_eq!(
            view.bind_embedding(&owner, name, dims).await.unwrap(),
            EmbeddingSpace::Compatible
        );
    }
    Ok(())
}

#[tokio::test]
async fn reject_another_model_before_projection() -> Result<()> {
    incompatible("other", Fixture.dims()).await
}

#[tokio::test]
async fn reject_another_dimension_before_projection() -> Result<()> {
    incompatible(Fixture.name(), Fixture.dims() + 1).await
}

async fn withdrawal_order(view: Arc<dyn View>) -> Result<()> {
    use crate::seat::Seat;
    let dir = tempfile::tempdir()?;
    let row = |id: &str| {
        json!({"session":"s","id":id,"at":"2025-01-01T00:00:00Z","speaker":"Mira","text":id})
            .to_string()
    };
    let mut ledger = Ledger::open(dir.path(), "order")?;
    let owner = ledger.owner()?;
    let follow = |ledger| async {
        let seat = Arc::new(Seat::new(ledger)?);
        seat.engine(view.clone(), "local".into())
            .with_embed(Arc::new(Fixture))
            .follow(&owner, &Cancel::default())
            .await
            .unwrap();
        Ok::<_, anyhow::Error>(())
    };
    ledger.stage(["A", "B", "Z"].map(row).join("\n").as_bytes())?;
    follow(ledger).await?;
    let center = [reference("Z".into())];
    let original = view.lines(&owner, &center, 1).await.unwrap();
    let mut ledger = Ledger::open(dir.path(), "order")?;
    assert_eq!(ledger.forget("A")?, 1);
    project(&mut ledger, &Fixture, view.as_ref()).await?;
    ledger.stage(row("C").as_bytes())?;
    follow(ledger).await?;
    let lines = view.lines(&owner, &center, 2).await.unwrap();
    assert_eq!(
        lines
            .iter()
            .map(|l| l.source.id.as_str())
            .collect::<Vec<_>>(),
        ["B", "Z", "C"]
    );
    assert_eq!(lines[..2], original);
    assert!(lines[2].place > lines[1].place);
    Ok(())
}

#[tokio::test]
async fn replay_appends_after_withdrawal() -> Result<()> {
    withdrawal_order(Arc::new(MemoryView::default())).await
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector in PSYCHE_MIND_DATABASE_URL"]
async fn postgres_replay_appends_after_withdrawal() -> Result<()> {
    ensure!(env::var_os(DATABASE).is_some(), "missing database");
    withdrawal_order(view(&Fixture).await?.into()).await
}
