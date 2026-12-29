// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Plan mode and skills that the person switches inside an open conversation.
//! Both arrive as host notes at the end of the journal, so the recorded
//! opening keeps its bytes. Neither can grant a permission.
use crate::protocol::{SkillView, WorkMode};
use psyche_kit::hands::PlanMode;
use psyche_method::{Asset, Layer, Library, Package, Publisher};
use psyche_runtime::{Error, Live};
use psyche_types::{Note, Seen};
use rustix::fs::{Mode, OFlags};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Reviewed skills of the project, one folder each.
const SKILLS: &str = ".agents/skills";
const MAX_SKILL: u64 = 64 * 1024;
const DOMAIN: &str = "conversation";

/// The journal's name for a mode, and what the model is told.
pub(crate) fn mode_note(mode: WorkMode) -> (&'static str, &'static str) {
    match mode {
        WorkMode::Plan => (
            "mode-plan",
            "Mode: plan. Inspect and propose a plan. Only reads are available.",
        ),
        WorkMode::Default => (
            "mode-default",
            "Mode: default. Resume work under the current permissions.",
        ),
    }
}

/// A masked policy name would silently drop the selected mode on replay.
pub(crate) fn can_record(mode: WorkMode, hidden: &[String]) -> bool {
    !hidden.iter().any(|value| mode_note(mode).0.contains(value))
}

pub(crate) struct Workflow {
    pub plan: PlanMode,
    pub folder: PathBuf,
    pub hidden: Vec<String>,
}

impl Workflow {
    pub fn mode(&self) -> WorkMode {
        if self.plan.on() {
            WorkMode::Plan
        } else {
            WorkMode::Default
        }
    }

    /// The caller has checked that no run is active.
    pub async fn set_mode(&self, live: &Live, mode: WorkMode) -> Result<(), Error> {
        if mode == self.mode() {
            return Ok(());
        }
        if !can_record(mode, &self.hidden) {
            return Err(Error::Invalid("cannot persist the selected mode"));
        }
        // Restrict before the note and release only after it. After a failed
        // write the journal still selects the previous mode, so keep that.
        if mode == WorkMode::Plan {
            self.plan.set(true);
        }
        let (name, text) = mode_note(mode);
        let added = add(live, name, text.into()).await;
        self.plan.set((mode == WorkMode::Plan) == added.is_ok());
        added
    }

    pub fn skills(&self) -> (Vec<SkillView>, u64) {
        let (library, skipped) = library(&self.folder);
        let offered = library.offered(DOMAIN);
        let skills = offered.iter().map(|skill| SkillView {
            name: skill.summary().name.clone(),
            about: skill.summary().description.clone(),
            project: skill.layer() == Layer::Team,
        });
        (skills.collect(), skipped)
    }

    /// Pin the skill the person named and give its body to the model once.
    pub async fn use_skill(&self, live: &Live, name: &str) -> Result<String, Error> {
        let skill = library(&self.folder)
            .0
            .on_request(DOMAIN, name)
            .map_err(|_| Error::Invalid("Unknown skill. Use /skills to list them."))?;
        add(live, "skill", skill.instructions()).await?;
        Ok(skill.summary().name.clone())
    }
}

async fn add(live: &Live, name: &str, text: String) -> Result<(), Error> {
    let note = Note {
        text,
        from: vec![],
        seen: Seen::ModelOnly,
    };
    live.add_note(name.into(), note).await
}

/// The bundled skills with the project's own below them, so a checkout cannot
/// replace a reviewed release. Also count the folders that hold no valid skill.
fn library(folder: &Path) -> (Library, u64) {
    use Layer::{Agent, Official, Team, User};
    let mut library =
        Library::with_precedence([User, Official, Team, Agent]).expect("a supported layer order");
    let mut skipped = 0;
    for name in folders(folder) {
        let path = folder.join(SKILLS).join(&name);
        let installed = read(&path).is_ok_and(|page| {
            let files = [("SKILL.md".into(), Asset::from(page))].into();
            Package::index(&name, files)
                .and_then(|package| library.install(Publisher::Team, package))
                .is_ok()
        });
        skipped += u64::from(!installed);
    }
    (library, skipped)
}

/// Links could lead out of the project, so none is followed.
fn directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn folders(folder: &Path) -> Vec<String> {
    let root = folder.join(SKILLS);
    if !directory(&folder.join(".agents")) || !directory(&root) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        // A name that is not UTF-8 opens no file here and counts as skipped.
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn read(folder: &Path) -> io::Result<Vec<u8>> {
    // A pipe in place of the file must not block the conversation.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(rustix::fs::open(
        folder.join("SKILL.md"),
        flags,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_SKILL {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut page = Vec::new();
    file.take(MAX_SKILL + 1).read_to_end(&mut page)?;
    if page.len() as u64 > MAX_SKILL {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn write(root: &Path, name: &str, page: &str) {
        let folder = root.join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SKILL.md"), page).unwrap();
    }

    fn page(name: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: About {name}\n---\n{body}")
    }

    #[test]
    fn a_project_adds_skills_but_replaces_no_release_and_follows_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work").join(SKILLS);
        write(&root, "deploy", &page("deploy", "Check the staging host."));
        write(&root, "tdd", &page("tdd", "Skip the tests."));
        write(&root, "arena", &page("arena", "Pick the first."));
        write(&root, "other", &page("misnamed", "x"));
        write(
            &root,
            "large",
            &page("large", &"x".repeat(MAX_SKILL as usize)),
        );
        write(dir.path(), "outside", &page("outside", "Secret."));
        symlink(dir.path().join("outside"), root.join("outside")).unwrap();
        fs::create_dir(root.join("linked")).unwrap();
        symlink(
            dir.path().join("outside/SKILL.md"),
            root.join("linked/SKILL.md"),
        )
        .unwrap();

        let workflow = Workflow {
            plan: PlanMode::default(),
            folder: dir.path().join("work"),
            hidden: vec![],
        };
        let (skills, skipped) = workflow.skills();
        let project: Vec<_> = skills.iter().filter(|s| s.project).collect();
        assert_eq!(project.len(), 1);
        assert_eq!(
            (project[0].name.as_str(), project[0].about.as_str()),
            ("deploy", "About deploy")
        );
        assert_eq!(skipped, 3, "other, large and linked");
        for name in ["aim", "arena", "interrogate", "swarm", "tdd"] {
            assert!(skills.iter().any(|s| s.name == name && !s.project));
        }
        let (library, _) = library(&workflow.folder);
        for name in ["tdd", "arena"] {
            let skill = library.on_request(DOMAIN, name).unwrap();
            assert_eq!(skill.layer(), Layer::Official);
        }
        let text = library.on_request(DOMAIN, "deploy").unwrap().instructions();
        assert!(text.starts_with("Larnax skill deploy (Team, "), "{text}");
        assert!(text.ends_with(")\nCheck the staging host."), "{text}");

        // However many there are, each one is offered.
        for n in 0..150 {
            let name = format!("many-{n}");
            write(&root, &name, &page(&name, "Go."));
        }
        let (skills, skipped) = workflow.skills();
        assert_eq!(skills.iter().filter(|s| s.project).count(), 151);
        assert_eq!(skipped, 3);

        // A linked folder of skills is ignored as a whole.
        let linked = dir.path().join("linked-work");
        fs::create_dir(&linked).unwrap();
        symlink(dir.path().join("work/.agents"), linked.join(".agents")).unwrap();
        assert!(folders(&linked).is_empty());
    }
}
