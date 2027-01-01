// SPDX-License-Identifier: AGPL-3.0-only
//! The view is disposable. Vectors are local to a ledger and a named model.
use crate::ledger::{Ledger, reference};
use anyhow::{Result, anyhow, ensure};
use psys_cognition::mind::ports::{Batch, Embed, EmbeddingSpace, RankJudge, Use, View};
use psys_embed::{LocalEmbed, LocalJudge};
use psys_outlets::{Cancel, Owner};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(feature = "test-embed")]
mod fixture;
#[cfg(all(test, feature = "test-embed"))]
mod tests;

pub struct Models {
    cache: PathBuf,
    embed: String,
    judge: Option<String>,
}

impl Models {
    pub fn provisioned(&self) -> bool {
        self.cache.exists()
    }
    pub fn settings(home: &Path) -> Self {
        Self {
            cache: env::var_os("PSYCHE_MIND_CACHE")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("models")),
            embed: env::var("PSYCHE_EMBED_MODEL")
                .unwrap_or_else(|_| psys_embed::DEFAULT_EMBED.into()),
            judge: env::var("PSYCHE_JUDGE_MODEL")
                .ok()
                .filter(|m| m != "none")
                .map(|id| {
                    if id == "default" {
                        psys_embed::DEFAULT_JUDGE.into()
                    } else {
                        id
                    }
                }),
        }
    }

    pub fn fetch(&self) -> Result<Value> {
        psys_embed::fetch(&self.cache, &self.embed)?;
        if let Some(judge) = &self.judge {
            psys_embed::fetch(&self.cache, judge)?;
        }
        Ok(json!({"embed":self.embed,"judge":self.judge}))
    }
    pub fn embed(&self) -> Result<Arc<dyn Embed>> {
        #[cfg(feature = "test-embed")]
        if self.embed == "fixture" {
            return Ok(Arc::new(fixture::Fixture));
        }
        Ok(Arc::new(LocalEmbed::open(&self.cache, &self.embed)?))
    }
    pub fn judge(&self) -> Result<Option<RankJudge>> {
        let open = |id: &String| LocalJudge::open(&self.cache, id);
        let model = self.judge.as_ref().map(open).transpose()?;
        Ok(model.map(|model| RankJudge(Arc::new(model))))
    }
}

pub async fn shared_embed() -> Result<&'static Arc<dyn Embed>> {
    static MODEL: tokio::sync::OnceCell<Arc<dyn Embed>> = tokio::sync::OnceCell::const_new();
    MODEL
        .get_or_try_init(|| async {
            let settings = Models::settings(&crate::home()?);
            tokio::task::spawn_blocking(move || settings.embed()).await?
        })
        .await
}

pub const DATABASE: &str = "PSYCHE_MIND_DATABASE_URL";

pub async fn view(embed: &dyn Embed) -> Result<Box<dyn View>> {
    use deadpool_postgres::{Manager, Pool};
    use psys_cognition::mind::recall::MemoryView;
    use psys_recall_pg::PgView;
    use tokio_postgres::{Config, NoTls};

    let Some(url) = env::var_os(DATABASE) else {
        return Ok(Box::<MemoryView>::default());
    };
    let config = url
        .to_str()
        .and_then(|s| s.parse::<Config>().ok())
        .ok_or_else(|| anyhow!("invalid database configuration"))?;
    let pool = Pool::builder(Manager::new(config, NoTls))
        .max_size(4)
        .build()
        .map_err(|_| anyhow!("cannot create database pool"))?;
    let view = PgView::new(pool, i32::try_from(embed.dims())?)
        .await
        .map_err(|_| anyhow!("cannot initialize PostgreSQL view"))?;
    Ok(Box::new(view))
}

pub async fn sync(ledger: &mut Ledger) -> Result<()> {
    if env::var_os(DATABASE).is_some() {
        let embed = shared_embed().await?.as_ref();
        let view = view(embed).await?;
        project(ledger, embed, view.as_ref()).await?;
    }
    Ok(())
}

pub fn bind(ledger: &Ledger, embed: &dyn Embed) -> Result<()> {
    ledger.db.execute(
        "INSERT OR IGNORE INTO identity VALUES(2,?1)",
        [embed.name()],
    )?;
    let stored: String = ledger
        .db
        .query_row("SELECT name FROM identity WHERE k=2", [], |r| r.get(0))?;
    // Only the default changed, not the owner's choice. The ledger keeps vectors
    // by model and its view is built anew for each process, so it can move on. A
    // database holds the vectors themselves.
    if stored == psys_embed::PREVIOUS_EMBED
        && embed.name() == psys_embed::DEFAULT_EMBED
        && env::var_os(DATABASE).is_none()
    {
        ledger
            .db
            .execute("UPDATE identity SET name=?1 WHERE k=2", [embed.name()])?;
        return Ok(());
    }
    ensure!(
        stored == embed.name(),
        "embedding model changed; set PSYCHE_EMBED_MODEL={stored} or select a separate space"
    );
    Ok(())
}

pub async fn project(ledger: &mut Ledger, embed: &dyn Embed, view: &dyn View) -> Result<Owner> {
    let owner = ledger.owner()?;
    bind(ledger, embed)?;
    let space = view
        .bind_embedding(&owner, embed.name(), embed.dims())
        .await
        .map_err(|_| anyhow!("cannot bind projection embedding model"))?;
    ensure!(
        space == EmbeddingSpace::Compatible,
        "unknown or incompatible embedding model or dimension; rebuild the projection before writing vectors"
    );
    let from = view
        .mark(&owner)
        .await
        .map_err(|_| anyhow!("cannot read view position"))?;
    let upto = ledger.mark()?;
    ensure!(
        from.record <= upto.record && from.withdrawal <= upto.withdrawal,
        "view ahead of ledger"
    );
    if from == upto {
        return Ok(owner);
    }
    let mut batch = Batch {
        upto,
        ..Batch::default()
    };
    let mut ids = Vec::new();
    let mut texts = Vec::new();
    for (line, _) in ledger.lines_after(from.record)? {
        ids.push(line.source.id.clone());
        texts.push(line.text.clone());
        batch.said.push((line, vec![]));
    }
    for (seq, c) in ledger
        .claims()?
        .into_iter()
        .filter(|(s, _)| *s > from.record)
    {
        ids.push(format!("record:{seq}"));
        texts.push(c.text.clone());
        batch.claims.push((seq, c, vec![]));
    }
    batch.verdicts = ledger
        .verdicts()?
        .into_iter()
        .filter(|(s, _)| *s > from.record)
        .collect();
    batch.fallen = ledger
        .db
        .prepare("SELECT id FROM fallen WHERE n>?1 ORDER BY n")?
        .query_map([i64::try_from(from.withdrawal)?], |r| {
            Ok(reference(r.get(0)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let vectors = cached(ledger, embed, &ids, texts).await?;
    let slots = batch
        .said
        .iter_mut()
        .map(|r| &mut r.1)
        .chain(batch.claims.iter_mut().map(|r| &mut r.2));
    for (dest, v) in slots.zip(vectors) {
        *dest = v;
    }
    view.apply(&owner, &batch)
        .await
        .map_err(|_| anyhow!("cannot apply view batch"))?;
    Ok(owner)
}

async fn cached(
    ledger: &mut Ledger,
    embed: &dyn Embed,
    ids: &[String],
    mut texts: Vec<String>,
) -> Result<Vec<Vec<f32>>> {
    let mut missing = Vec::new();
    let mut vectors = vec![vec![]; ids.len()];
    {
        let mut q = ledger
            .db
            .prepare("SELECT data FROM vectors WHERE model=?1 AND id=?2")?;
        for (i, id) in ids.iter().enumerate() {
            let data: Option<Vec<u8>> = q
                .query_row(params![embed.name(), id], |r| r.get(0))
                .optional()?;
            if let Some(blob) = data {
                ensure!(blob.len() == embed.dims() * 4, "invalid cached dimension");
                vectors[i] = blob
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect();
            } else {
                missing.push(i);
            }
        }
    }
    for group in missing.chunks(64) {
        let input: Vec<_> = group
            .iter()
            .map(|&i| std::mem::take(&mut texts[i]))
            .collect();
        let rows = embed
            .embed(&input, Use::Stored, &Cancel::default())
            .await
            .map_err(|_| anyhow!("embedding failed"))?;
        ensure!(rows.len() == group.len(), "missing embeddings");
        let tx = ledger.db.transaction()?;
        for (&i, v) in group.iter().zip(rows) {
            let data = v.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
            tx.execute(
                "INSERT INTO vectors VALUES(?1,?2,?3)",
                params![embed.name(), ids[i], data],
            )?;
            vectors[i] = v;
        }
        tx.commit()?;
    }
    Ok(vectors)
}
