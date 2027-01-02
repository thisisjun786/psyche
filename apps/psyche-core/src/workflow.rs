// SPDX-License-Identifier: AGPL-3.0-only
//! Plan mode and skills that the person switches inside an open conversation.
//! Both arrive as host notes at the end of the journal, so the recorded
//! opening keeps its bytes. Neither can grant a permission.
use crate::door::note_name;
use crate::goals::Goals;
use crate::lines::door_skills;
use crate::protocol::{GoalAction, LeftOut, MapAction, SkillView, WorkMode};
use psys_harness::Page;
use psys_kit::hands::PlanMode;
use psys_method::pack::Packs;
use psys_method::{Asset, Layer, Library, Package, Pinned, Publisher, STEPS};
use psys_outlets::envelope::{Reach, Step};
use psys_runtime::{Error, Live};
use psys_types::{Door, Note, Seen};
use rustix::fs::{Mode, OFlags};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Reviewed skills of the project, one folder each.
const SKILLS: &str = ".agents/skills";
/// The same of a product, in its own folder.
const PRODUCT_SKILLS: &str = "methods/skills";
const MAX_SKILL: u64 = 64 * 1024;
const DOMAIN: &str = "conversation";
/// Bundled pages are shared with other hosts. This says how to follow one here.
const HERE: &str = "\n\nIn this conversation: `delegate`, when you have it, starts a subagent. \
    The files and other skills this page names are not on disk. The person can load a skill \
    with `/skill NAME`. Do the step yourself when one is missing.";

/// The journal's name for a mode, and what the model is told.
pub(crate) fn mode_note(mode: WorkMode) -> (&'static str, &'static str) {
    match mode {
        WorkMode::Plan => (
            "mode-plan",
            "Mode: plan. Inspect and propose a plan. Only reads are available, also to children you delegate to.",
        ),
        WorkMode::Default => (
            "mode-default",
            "Mode: default. Resume work under the current permissions.",
        ),
    }
}

/// The methods that a product brings to every project: its packs, and the skills
/// in its own folder, which win over one of a pack.
#[derive(Clone, Default)]
pub(crate) struct Methods {
    pub packs: Packs,
    /// The product's folder, if it has skills of its own.
    pub product: Option<PathBuf>,
}

pub(crate) struct Workflow {
    pub plan: PlanMode,
    pub folder: PathBuf,
    /// Those of the product that this session runs.
    pub methods: Methods,
    pub goals: Arc<Goals>,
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
        // A door that checks may try things out in a copy. Plan mode may not.
        let probing = self.plan.reach() == Reach::Probe;
        if mode == self.mode() && !probing {
            return Ok(());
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

    pub fn skills(&self) -> (Vec<SkillView>, Vec<LeftOut>) {
        let (library, left_out) = library(&self.methods, &self.folder);
        let mut offered = library.offered(DOMAIN);
        // The doors come first, in the order work goes through them.
        offered.sort_by_key(|skill| {
            let door = Door::parse(&skill.summary().name);
            (door.is_none(), door)
        });
        let skills = offered.iter().map(|skill| SkillView {
            name: skill.summary().name.clone(),
            about: skill.summary().description.clone(),
            project: skill.layer() == Layer::Team,
        });
        (skills.collect(), left_out)
    }

    /// Pin the skill the person named and give its body to the model once.
    /// `devkit/bug-fix` opens one playbook of a skill that carries some, and
    /// `dwsw` is the door `dw` together with the skill that its ending adds.
    ///
    /// The doors that only look also turn on plan mode, whichever layer their
    /// text comes from. Only the bundled `dg` ends it: a project's page must
    /// not lift a restriction.
    pub async fn use_skill(&self, live: &Live, name: &str) -> Result<Added, Error> {
        const UNKNOWN: Error = Error::Invalid("Unknown skill. Use /skills to list them.");
        let library = library(&self.methods, &self.folder).0;
        let find = |name: &str| library.on_request(DOMAIN, name).map_err(|_| UNKNOWN);
        let door = door_skills(name);
        let (base, playbook) = match (door, name.split_once('/')) {
            (Some((door, _)), _) => (door.name(), None),
            (None, Some((base, playbook))) => (base, Some(playbook)),
            (None, None) => (name, None),
        };
        let skill = find(base)?;
        let mut text = self.methods.given(&skill, &self.folder);
        if let Some(playbook) = playbook {
            let page = skill
                .resource(&format!("playbooks/{playbook}.md"))
                .ok()
                .and_then(|page| String::from_utf8(page).ok())
                .ok_or(UNKNOWN)?;
            let head = text.lines().next().unwrap_or_default();
            text = format!("{head}\nPlaybook {playbook}\n\n{page}");
        }
        let bundled = skill.layer() == Layer::Official;
        // `HERE` follows the last bundled page, and a project's page comes after it.
        let mut ends_bundled = bundled;
        let mut project = skill.layer() == Layer::Team;
        // One note holds both pages, so the model never has half of them.
        if let Some((_, Some(modifier))) = door {
            let modifier = find(modifier)?;
            let official = modifier.layer() == Layer::Official;
            if bundled && !official {
                text.push_str(HERE);
            }
            let more = self.methods.given(&modifier, &self.folder);
            text = format!("{text}\n\n{more}");
            ends_bundled = official;
            project |= modifier.layer() == Layer::Team;
        }
        if ends_bundled {
            text.push_str(HERE);
        }
        add(live, "skill", text).await?;
        let mode = match door {
            Some((door, _)) if PlanMode::needed(Reach::of(door)) => WorkMode::Plan,
            Some(_) if bundled => WorkMode::Default,
            _ => self.mode(),
        };
        let changed = mode != self.mode();
        if changed {
            self.set_mode(live, mode).await?;
        }
        if let Some((door, _)) = door {
            self.open_door(live, door).await?;
        }
        Ok(Added {
            name: name.into(),
            project,
            mode: changed.then_some(mode),
        })
    }

    /// Write the envelope down, so that the same one is there after a restart.
    async fn open_door(&self, live: &Live, door: Door) -> Result<(), Error> {
        let reach = Reach::of(door);
        // A door that only looks narrows at once. The copy of one that checks
        // waits until the journal says so.
        if reach == Reach::Look {
            self.plan.set(true);
        }
        let now = match reach {
            Reach::Act => self.plan.reach(),
            reach => reach,
        };
        add(live, note_name(door), crate::door::note(door, now)).await?;
        if reach == Reach::Probe {
            self.plan.probe();
        }
        Ok(())
    }

    pub async fn goal(&self, live: &Live, action: GoalAction) -> (bool, String) {
        let mut reply = self.goals.act(action).await;
        if let Some(note) = reply.note.take()
            && add(live, crate::goals::NOTE, note).await.is_err()
        {
            reply.text.push_str("\n\nThe model was not told.");
        }
        (reply.ok, reply.text)
    }

    /// Tell the model what changed about the goals since it last heard of them.
    /// The person's words go through either way.
    pub async fn follow_goals(&self, live: &Live) {
        let last = live.last_note(crate::goals::NOTE);
        let told = match self.goals.load().await {
            Ok(Some(text)) if crate::goals::news(last.as_deref(), &text) => {
                let added = add(live, crate::goals::NOTE, text).await;
                added.map_err(|e| e.to_string())
            }
            Ok(_) => Ok(()),
            Err(cause) => Err(cause),
        };
        if let Err(cause) = told {
            eprintln!("psyche: The open goals cannot be read. {cause}");
        }
    }

    pub async fn map(&self, live: &Live, action: MapAction) -> (bool, String) {
        let mut reply = crate::map::run(&self.folder, action);
        for (name, text) in std::mem::take(&mut reply.notes) {
            if add(live, name, text).await.is_err() {
                reply.text.push_str("\n\nThe model was not told.");
                break;
            }
        }
        (reply.ok, reply.text)
    }
}

/// A skill that the model now has, and the mode if it changed with it.
pub(crate) struct Added {
    pub name: String,
    pub project: bool,
    pub mode: Option<WorkMode>,
}

async fn add(live: &Live, name: &str, text: String) -> Result<(), Error> {
    let note = Note {
        text,
        from: vec![],
        seen: Seen::ModelOnly,
    };
    live.add_note(name.into(), note).await
}

impl Methods {
    /// What the model gets of a skill. A page of the project or the product can
    /// name files beside it, so it comes with the folder they are in.
    fn given(&self, skill: &Pinned, folder: &Path) -> String {
        skill.instructions() + &self.place(skill, folder)
    }

    /// Where the files beside a page are. Empty for a page of a pack.
    fn place(&self, skill: &Pinned, folder: &Path) -> String {
        let skills = match skill.layer() {
            Layer::Team => Some(folder.join(SKILLS)),
            Layer::Product => self.product.as_ref().map(|own| own.join(PRODUCT_SKILLS)),
            _ => None,
        };
        skills.map_or_else(String::new, |skills| {
            format!(
                "\n\nThe folder of the skill {} is {}. Relative paths on its page start there.",
                skill.summary().name,
                skills.join(skill.folder()).display()
            )
        })
    }
}

/// The same for a command that names a skill before there is a conversation.
///
/// # Errors
/// There is no such skill.
pub(crate) fn instructions(
    methods: &Methods,
    folder: &Path,
    name: &str,
) -> Result<String, psys_method::Error> {
    let skill = library(methods, folder).0.on_request(DOMAIN, name)?;
    Ok(methods.given(&skill, folder))
}

/// The page of a skill, for whoever does a step with it.
pub(crate) fn page(methods: &Methods, folder: &Path, name: &str) -> Result<Page, String> {
    let method = library(methods, folder)
        .0
        .on_request(DOMAIN, name)
        .map_err(|_| format!("There is no skill {name}. Use /skills to list them."))?;
    Ok(Page {
        name: name.into(),
        revision: revision(method.body()),
        text: method.body().to_owned() + &methods.place(&method, folder),
    })
}

/// A short name for exactly this text.
pub(crate) fn revision(text: &str) -> String {
    psys_harness::digest(text.as_bytes())
        .chars()
        .take(12)
        .collect()
}

/// The steps that a method brings, for a goal. A skill of the project or the
/// product lists them in the same file as one of a pack.
pub(crate) fn steps(methods: &Methods, folder: &Path, name: &str) -> Result<Vec<Step>, String> {
    let library = library(methods, folder).0;
    let method = library
        .on_request(DOMAIN, name)
        .map_err(|_| format!("There is no skill {name}. Use /skills to list them."))?;
    match method.steps() {
        Ok(steps) if steps.is_empty() => Err(format!("The skill {name} brings no steps.")),
        Ok(steps) => Ok(steps),
        Err(error) => Err(format!(
            "The skill {name} cannot be used for a goal: {error}"
        )),
    }
}

/// Every skill a person can name. The project's own win over one of the same name
/// in the product's folder, and those over one of its packs. Nothing loads before
/// the person asks for it, and the list and the receipt mark a project's skill.
/// Also say which folders hold no valid one.
fn library(methods: &Methods, folder: &Path) -> (Library, Vec<LeftOut>) {
    let mut library = Library::new(&methods.packs).expect("the packs in this program are valid");
    let mut left_out = Vec::new();
    let own = methods.product.as_deref();
    let sources = own
        .map(|own| (own, PRODUCT_SKILLS, Publisher::Product))
        .into_iter()
        .chain([(folder, SKILLS, Publisher::Team)]);
    for (root, skills, publisher) in sources {
        for name in folders(root, skills) {
            let path = root.join(skills).join(&name);
            let installed = files(root, &path).and_then(|files| {
                Package::index(&name, files)
                    .and_then(|package| library.install(publisher, package))
                    .map_err(|error| wrong(&error))
            });
            if let Err(why) = installed {
                left_out.push(LeftOut {
                    folder: format!("{skills}/{name}"),
                    why,
                });
            }
        }
    }
    (library, left_out)
}

/// What a person has to change so that a page is taken.
fn wrong(error: &psys_method::Error) -> String {
    use psys_method::Error;
    match error {
        Error::Invalid("folder name") => {
            "the name in SKILL.md is not the name of the folder".into()
        }
        Error::Invalid("front matter" | "unterminated front matter") => {
            "SKILL.md does not start with valid front matter between two --- lines".into()
        }
        Error::Invalid("disabled for model invocation") => {
            "SKILL.md sets disable-model-invocation".into()
        }
        Error::Invalid(what) => format!("SKILL.md has no valid {what}"),
        Error::Duplicate => "another folder has a skill of this name".into(),
        error => error.to_string(),
    }
}

/// Where a path really is, if that is still in the folder of its owner.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    path.canonicalize()
        .ok()
        .filter(|path| path.starts_with(root))
}

fn folders(root: &Path, skills: &str) -> Vec<String> {
    let Some(at) = inside(root, &root.join(skills)) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&at) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .flatten()
        .filter(|entry| inside(root, &entry.path()).is_some_and(|path| path.is_dir()))
        // A name that is not UTF-8 opens no file here and counts as skipped.
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The page of a skill, and its steps if it lists some.
fn files(root: &Path, skill: &Path) -> Result<BTreeMap<String, Asset>, String> {
    let page = read(root, skill, "SKILL.md")?.ok_or("it has no SKILL.md")?;
    let mut files = BTreeMap::from([("SKILL.md".to_owned(), Asset::from(page))]);
    if let Some(steps) = read(root, skill, STEPS)? {
        files.insert(STEPS.into(), Asset::from(steps));
    }
    Ok(files)
}

fn read(root: &Path, skill: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    let page = skill.join(name);
    if fs::symlink_metadata(&page).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Ok(None);
    }
    let page = inside(root, &page)
        .ok_or_else(|| format!("its {name} is a link that leads nowhere in the project"))?;
    let unread = |error: io::Error| format!("{name} cannot be read ({error})");
    let file = open(&page).map_err(unread)?;
    let meta = file.metadata().map_err(unread)?;
    if !meta.is_file() {
        return Err(format!("{name} is not a file"));
    }
    let mut page = Vec::new();
    file.take(MAX_SKILL + 1)
        .read_to_end(&mut page)
        .map_err(unread)?;
    if page.len() as u64 > MAX_SKILL {
        return Err(format!("{name} is over {} KiB", MAX_SKILL / 1024));
    }
    Ok(Some(page))
}

fn open(page: &Path) -> io::Result<File> {
    // A pipe in place of the file must not block the conversation.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(rustix::fs::open(page, flags, Mode::empty())?.into())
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
    fn a_project_adds_and_replaces_skills_and_follows_no_link_out_of_it() {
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
            methods: Methods {
                packs: crate::packs::choose(&["coding".into()]).unwrap(),
                product: None,
            },
            goals: Arc::default(),
        };
        let (skills, skipped) = workflow.skills();
        let project: Vec<_> = skills.iter().filter(|s| s.project).collect();
        let names: Vec<_> = project.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["arena", "deploy", "tdd"]);
        assert_eq!(project[1].about, "About deploy");
        for name in names {
            assert_eq!(skills.iter().filter(|s| s.name == name).count(), 1);
        }
        let first: Vec<_> = skills[..4].iter().map(|s| s.name.as_str()).collect();
        assert_eq!(first, Door::ALL.map(Door::name));
        let reasons: Vec<_> = skipped
            .iter()
            .map(|LeftOut { folder, why }| (folder.as_str(), why.as_str()))
            .collect();
        assert_eq!(
            reasons,
            [
                (".agents/skills/large", "SKILL.md is over 64 KiB"),
                (
                    ".agents/skills/linked",
                    "its SKILL.md is a link that leads nowhere in the project"
                ),
                (
                    ".agents/skills/other",
                    "the name in SKILL.md is not the name of the folder"
                ),
            ]
        );
        for name in ["aim", "devkit", "interrogate", "swarm"] {
            assert!(skills.iter().any(|s| s.name == name && !s.project));
        }
        let (library, _) = library(&workflow.methods, &workflow.folder);
        for name in ["tdd", "arena"] {
            let skill = library.on_request(DOMAIN, name).unwrap();
            assert_eq!(skill.layer(), Layer::Team);
            assert_eq!(skill.shadowed(), [Layer::Official]);
        }
        let text = library.on_request(DOMAIN, "deploy").unwrap().instructions();
        assert!(text.starts_with("Themis skill deploy (Team, "), "{text}");
        assert!(text.ends_with(")\nCheck the staging host."), "{text}");

        // A command line finds them too, with the folder of their other files.
        let named = |name: &str| instructions(&workflow.methods, &workflow.folder, name);
        for name in ["deploy", "tdd"] {
            let text = named(name).unwrap();
            assert!(text.starts_with(&format!("Themis skill {name} (Team, ")));
            let at = root.join(name);
            assert!(text.contains(&format!(" is {}. ", at.display())), "{text}");
        }
        let aim = named("aim").unwrap();
        assert!(aim.starts_with("Themis skill aim (Official, ") && !aim.contains(SKILLS));
        assert!(named("other").is_err());

        // However many there are, each one is offered.
        for n in 0..150 {
            let name = format!("many-{n}");
            write(&root, &name, &page(&name, "Go."));
        }
        let (skills, skipped) = workflow.skills();
        assert_eq!(skills.iter().filter(|s| s.project).count(), 153);
        assert_eq!(skipped.len(), 3);

        // A folder of skills linked from elsewhere is ignored as a whole.
        let linked = dir.path().join("linked-work");
        fs::create_dir(&linked).unwrap();
        symlink(dir.path().join("work/.agents"), linked.join(".agents")).unwrap();
        assert!(folders(&linked, SKILLS).is_empty());
    }

    #[test]
    fn links_within_the_project_lead_to_its_skills() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        write(
            &project.join(".claude/skills"),
            "deploy",
            &page("deploy", "Go."),
        );
        write(&project.join("shared"), "audit", &page("audit", "Look."));
        symlink("../../shared/audit", project.join(".claude/skills/audit")).unwrap();
        fs::create_dir(project.join(".claude/skills/notes")).unwrap();
        fs::write(project.join("notes.md"), page("notes", "Write.")).unwrap();
        symlink(
            "../../../notes.md",
            project.join(".claude/skills/notes/SKILL.md"),
        )
        .unwrap();
        fs::create_dir(project.join(".agents")).unwrap();
        symlink("../.claude/skills", project.join(SKILLS)).unwrap();

        assert_eq!(folders(project, SKILLS), ["audit", "deploy", "notes"]);
        let (library, skipped) = library(&Methods::default(), project);
        assert_eq!(skipped, []);
        for name in ["audit", "deploy", "notes"] {
            let skill = library.on_request(DOMAIN, name).unwrap();
            assert_eq!(skill.layer(), Layer::Team);
        }
    }
}
