// SPDX-License-Identifier: MIT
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
