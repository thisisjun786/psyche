// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind one session to explicit foreground and background model routes.
use super::*;
use psyche_model::budget::{Budget, Limits, Task};
use psyche_runtime::{drive::receipts::FileReceipts, host::private::PrivateHost};

/// Output tokens for one background memory request, thinking included.
const MEMORY: u32 = 32_768;

pub(super) struct Tiers {
    pub background: String,
    pub budget: Arc<Budget>,
    gateway: Gateway,
    receipts: Arc<FileReceipts>,
    pub(super) hidden: Vec<String>,
}

fn amount(name: &str) -> Result<Option<u64>, Failure> {
    std::env::var_os(name)
        .map(|value| {
            value.to_str().and_then(|n| n.parse().ok()).ok_or_else(|| {
                Failure::new(
                    Exit::Config,
                    format!("{name} must be a nonnegative integer"),
                )
            })
        })
        .transpose()
}

pub(crate) fn budget_name(key: &SessionKey) -> String {
    let mut digest = Sha256::new();
    for part in [
        key.owner.product(),
        key.owner.person(),
        key.owner.agent(),
        &key.name,
    ] {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    let name = base16ct::lower::encode_string(&digest.finalize());
    format!("budget-{name}.ledger")
}

impl Tiers {
    pub fn open(
        dir: &Path,
        key: &SessionKey,
        gateway: Gateway,
        hidden: &[String],
    ) -> Result<Self, Failure> {
        let background = std::env::var_os("PSYCHE_BACKGROUND_MODEL")
            .unwrap_or_else(|| "deepseek-flash-latest".into())
            .into_string()
            .ok()
            .filter(|s| {
                !s.trim().is_empty()
                    && !s.contains(char::is_control)
                    && !hidden.iter().any(|v| s.contains(v))
            })
            .ok_or_else(|| Failure::new(Exit::Config, "invalid PSYCHE_BACKGROUND_MODEL"))?;
        let limits = Limits {
            window_seconds: amount("PSYCHE_BACKGROUND_WINDOW_SECONDS")?
                .map(|n| {
                    std::num::NonZeroU64::new(n).ok_or_else(|| {
                        Failure::new(
                            Exit::Config,
                            "PSYCHE_BACKGROUND_WINDOW_SECONDS must be positive",
                        )
                    })
                })
                .transpose()?,
            tokens: amount("PSYCHE_BACKGROUND_TOKENS")?.unwrap_or(100_000),
            cost_micros: amount("PSYCHE_BACKGROUND_COST_MICROS")?,
            calls: amount("PSYCHE_BACKGROUND_CALLS")?.unwrap_or(64),
            retries: amount("PSYCHE_BACKGROUND_RETRIES")?.unwrap_or(2),
        };
        let file = dir.join(budget_name(key));
        let budget = Budget::open(&file, limits)
            .map_err(|_| Failure::new(Exit::Session, "cannot confirm the session model budget"))?;
        Ok(Self {
            background,
            budget: Arc::new(budget),
            gateway,
            receipts: Arc::new(FileReceipts::at(dir)),
            hidden: hidden.to_vec(),
        })
    }

    pub fn foreground(&self, model: &str) -> Arc<Gateway> {
        Arc::new(
            self.gateway
                .metered(self.budget.clone(), Task::Foreground, model),
        )
    }

    pub fn background(&self, task: Task) -> Arc<Gateway> {
        Arc::new(
            self.gateway
                .metered(self.budget.clone(), task, &self.background),
        )
    }

    pub fn host(&self, task: Task) -> Arc<PrivateHost> {
        // A reasoning model spends this on thinking first. Comparing or
        // extracting many statements at once does not fit in a short answer,
        // and a cut answer holds up that work until its claim expires.
        let max_output = if task == Task::Memory { MEMORY } else { 4096 };
        Arc::new(
            PrivateHost::recording(self.background(task), max_output, self.receipts.clone())
                .with_hidden(self.hidden.clone()),
        )
    }
}
