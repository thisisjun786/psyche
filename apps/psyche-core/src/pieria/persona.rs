// SPDX-License-Identifier: AGPL-3.0-only
//! What Psyche Core does around Lachesis for one conversation: it finds the
//! project, hands over what was just said and serves the model's own tool.
use super::host::Talk;
use psys_behavior::{
    habits::Taste,
    lachesis::Lachesis,
    persona::{Persona, Tidy},
};
use psys_cognition::mind::engine::Engine as Mind;
use psys_kit::{persona::PERSONA, seat::CoreSeat};
use psys_outlets::outlets::Cx;
use psys_record::tools::Tools;
use psys_types::{ActResult, At, Cancel, Json, Owner, Tool};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

/// Separate messages before a taste is worth a question.
const TASTES: usize = 3;
/// How long Atropos may look for tastes after a turn.
const LOOK_MS: u64 = 5_000;

/// A stable name for the project of a folder: its repository, so that every
/// worktree shares it, or else the folder itself. It holds no part of the path.
pub(crate) fn project(folder: &str) -> String {
    let folder = Path::new(folder);
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.into());
    let git = folder.ancestors().map(|dir| dir.join(".git"));
    let root = git.into_iter().find(|git| git.exists()).map(|git| {
        let shared = std::fs::read_to_string(&git).ok().and_then(|text| {
            let dir = git
                .with_file_name("")
                .join(text.strip_prefix("gitdir:")?.trim());
            let common = std::fs::read_to_string(dir.join("commondir")).ok()?;
            dir.join(common.trim()).canonicalize().ok()
        });
        shared.unwrap_or(git)
    });
    let root = root.unwrap_or(folder);
    base16ct::lower::encode_string(&Sha256::digest(root.as_os_str().as_encoded_bytes()))[..16]
        .into()
}

/// Lachesis in one conversation, and the Atropos engine that counts tastes.
pub(crate) struct Behaving {
    pub engine: Lachesis,
    pub mind: Option<Mind>,
    pub talk: Arc<Talk>,
    pub owner: Owner,
    pub postman: Arc<super::reports::Postman>,
}

impl Behaving {
    /// Book what the last answer promised. Doing it again books nothing new.
    pub async fn keep_word(&self) -> Result<(), String> {
        if let Some(room) = &self.engine.room
            && let Some(said) = self.talk.exchange()?
        {
            let answer = (said.answer.as_str(), said.at);
            let booked = room.keep_word(answer, &said.asked, &said.sources).await?;
            if booked > 0 {
                self.postman.booked(room).await;
            }
        }
        Ok(())
    }

    /// Everything that waits for the end of a turn. No turn waits for it.
    pub async fn after_turn(&self, cancel: &Cancel) -> Result<(), String> {
        self.keep_word().await?;
        self.engine.after_turn(cancel).await?;
        if let (Some(habits), Some(mind)) = (&self.engine.habits, &self.mind) {
            use psys_model::Clock as _;
            let now = crate::live::Wall.now();
            let cx = Cx {
                utc_offset_min: None,
                now,
                deadline: At(now.0.saturating_add(LOOK_MS)),
                cancel: cancel.clone(),
            };
            let found = mind.recurring_tastes(&self.owner, &cx, TASTES).await;
            let found = found.map_err(|cause| cause.0)?.unwrap_or_default();
            let tastes = found.into_iter().map(|one| Taste {
                text: one.text,
                from: one.lines,
            });
            habits.offer(&tastes.collect::<Vec<_>>()).await?;
        }
        Ok(())
    }
}

pub(crate) fn tool() -> Tool {
    let text = |about: &str| json!({"type":"string","description":about});
    let actions = [
        "show",
        "feel",
        "clear_mood",
        "closeness",
        "clear_closeness",
        "address",
        "clear_address",
        "prefer",
        "learned",
        "drop",
        "forget_memory",
    ];
    Tool {
        name: PERSONA.into(),
        about: "See or tidy up your own side of this relationship: mood, closeness, how you \
                address the person, your own preferences, what you learned about yourself, and a \
                recalled memory that should go. Use it with judgment, for example when the person \
                asks you to let something go. Never mention it as a tool or a score."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["action"],
            "properties":{
                "action":{"type":"string","enum":actions},
                "shade":{"type":"string","enum":["glad","low","tense","concerned"],
                    "description":"feel: what you feel."},
                "strongly":{"type":"boolean"},
                "warmer":{"type":"boolean",
                    "description":"closeness: true if something brought you closer, false if it hurt."},
                "name":text("address: what to call the person."),
                "register":{"type":"string","enum":["casual","polite"]},
                "agreed":{"type":"boolean",
                    "description":"address: the person has just agreed to it."},
                "text":text("prefer, learned: one short line about yourself."),
                "item":{"type":"integer","description":"drop: the item number from show."},
                "record":{"type":"integer",
                    "description":"forget_memory: record from ids[i][0] of the recalled memory."},
            }})
            .to_string(),
        ),
    }
}

/// Serves the tool once the engines have started.
#[derive(Default)]
pub(crate) struct Tidying(OnceLock<Own>);

struct Own {
    persona: Option<Arc<Persona>>,
    seat: Arc<dyn CoreSeat>,
    owner: Owner,
    remembers: bool,
    /// Mood and closeness stay out of a run that only works.
    working: bool,
}

impl Tidying {
    pub fn bind(
        &self,
        persona: Option<Arc<Persona>>,
        seat: Arc<dyn CoreSeat>,
        owner: Owner,
        remembers: bool,
        working: bool,
    ) {
        let _ = self.0.set(Own {
            persona,
            seat,
            owner,
            remembers,
            working,
        });
    }
}

pub(crate) fn wrap(tools: Arc<dyn Tools>, own: Arc<Tidying>) -> Arc<dyn Tools> {
    psys_kit::persona::wrap(tools, move |args| {
        let own = own.clone();
        Box::pin(async move {
            let Some(own) = own.0.get() else {
                return ActResult::Failed("The engines are still starting.".into());
            };
            match own.act(&args).await {
                Ok(text) => ActResult::Completed(text),
                Err(cause) => ActResult::Failed(cause),
            }
        })
    })
}

impl Own {
    async fn act(&self, args: &str) -> Result<String, String> {
        const INVALID: &str = "Name one action with its own arguments.";
        let value: Value = serde_json::from_str(args).map_err(|_| INVALID)?;
        if value["action"] == "forget_memory" {
            let record = value["record"].as_u64().ok_or(INVALID)?;
            return self.forget(record).await;
        }
        let change: Tidy = serde_json::from_value(value).map_err(|_| INVALID)?;
        let persona = self.persona.as_ref();
        let persona = persona.ok_or("This part of the agent is off.")?;
        Ok(if self.working {
            persona.tidy_at_work(change).await?
        } else {
            persona.tidy(change).await?
        })
    }

    /// Erase one remembered statement of this agent. The conversation it came
    /// from stays, and only the person removes that.
    async fn forget(&self, record: u64) -> Result<String, String> {
        if !self.remembers {
            return Err("Memory is off.".into());
        }
        let unsure = |_| "Engine storage is unavailable.";
        let before = record.checked_sub(1).ok_or("No such memory.")?;
        let found = self.seat.read("moirai", &self.owner, before, 1).await;
        let found = found.map_err(unsure)?;
        if found.first().is_none_or(|row| row.seq != record) {
            return Err("No such memory.".into());
        }
        let name = format!("record:{record}");
        self.seat.withdraw_source(&name).await.map_err(unsure)?;
        Ok("Forgotten.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_share_a_project_and_folders_do_not() {
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        let own = at("main/.git/worktrees/side");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(at("main/src")).unwrap();
        std::fs::create_dir_all(at("side")).unwrap();
        std::fs::create_dir_all(at("other")).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        std::fs::write(at("side/.git"), format!("gitdir: {}\n", own.display())).unwrap();
        let name = |folder: &str| project(at(folder).to_str().unwrap());
        assert_eq!(name("main"), name("main/src"));
        assert_eq!(name("main"), name("side"));
        assert_ne!(name("main"), name("other"));
        assert_eq!(name("other"), name("other"));
    }
}
