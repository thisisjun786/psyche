// SPDX-License-Identifier: MIT
use psyche_outlets::model::ModelError;
use std::{env, fs::File, path::PathBuf, sync::LazyLock, time::Duration};

pub(crate) fn slot_limit() -> anyhow::Result<Option<u8>> {
    static LIMIT: LazyLock<Result<Option<u8>, &'static str>> = LazyLock::new(|| {
        env::var_os("PSYCHE_SLOT_LIMIT")
            .map(|value| {
                value
                    .to_str()
                    .and_then(|s| s.parse::<u8>().ok())
                    .filter(|n| (1..=64).contains(n))
                    .ok_or("PSYCHE_SLOT_LIMIT must be an integer from 1 to 64")
            })
            .transpose()
    });
    (*LIMIT).map_err(anyhow::Error::msg)
}

pub async fn acquire(model: &str) -> Result<Option<File>, ModelError> {
    let Some(root) = env::var_os("PSYCHE_SLOT_ROOT") else {
        return Ok(None);
    };
    let dir = PathBuf::from(root).join(model.replace('/', "_"));
    let invalid = || ModelError::Fatal("shared slot unavailable".into());
    std::fs::create_dir_all(&dir).map_err(|_| invalid())?;
    let slots = slot_limit()
        .map_err(|e| ModelError::Fatal(e.to_string()))?
        .unwrap_or(if model == super::OPUS { 6 } else { 8 });
    let mut waiting = false;
    loop {
        for i in 0..slots {
            let file = File::options()
                .create(true)
                .append(true)
                .open(dir.join(i.to_string()))
                .map_err(|_| invalid())?;
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(_)) => return Err(invalid()),
            }
        }
        if !waiting {
            eprintln!(
                "{}",
                serde_json::json!({"event":"slot_wait","model":model,"limit":slots})
            );
            waiting = true;
        }
        tokio::time::sleep(Duration::from_millis(180)).await;
    }
}
