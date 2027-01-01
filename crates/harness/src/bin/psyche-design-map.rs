//! Check, read and edit the design map of one checkout without a model or a
//! network connection. With Git installed it also looks up the commits and
//! tests that verified cards name. Without Git it skips only that.
use std::path::{Path, PathBuf};
use std::{env, error, fs, io, process};

use psys_harness::design_map::{Checkout, Decision, DesignMap, Format, Issue, Kind};

const USAGE: &str = "Usage: psyche-design-map <command> [--dir <checkout>]

  check  [--check-doc] [--doc <path>]     Check the map, its evidence and the live paths
  brief  [<id>] [--agent]                 List the cards, or print one card's brief
  doc    [--doc <path>]                   Write the summary (default docs/DESIGN-MAP.md)
  record <decision.json> [--aligned]      Add a decision to the feed and its cards
  issue  <id> [--title <title>]           Print an issue draft for an aligned card
  link   <id> <number>                    Note the issue opened for a card";

type Failure = Box<dyn error::Error>;

struct Folder(PathBuf);

impl Folder {
    /// Whether Git answered yes or no, or `None` if it could not answer.
    fn git(&self, args: &[&str]) -> Option<(bool, String)> {
        let mut git = process::Command::new("git");
        // A partial clone must not reach for the network here.
        git.env("GIT_NO_LAZY_FETCH", "1").arg("-C").arg(&self.0);
        let output = git.args(args).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        match output.status.code()? {
            0 => Some((true, text)),
            1 => Some((false, text)),
            _ => None,
        }
    }
}

impl Checkout for Folder {
    fn read(&self, path: &str) -> io::Result<Option<String>> {
        match fs::read_to_string(self.0.join(path)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        }
    }
    fn exists(&self, path: &str) -> bool {
        self.0.join(path).exists()
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let folder = self.0.join(path);
        if !folder.is_dir() {
            return Ok(Vec::new());
        }
        fs::read_dir(folder)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    }
    fn has_commit(&self, sha: &str) -> Option<bool> {
        let commit = format!("{sha}^{{commit}}");
        let found = self.git(&["rev-parse", "--quiet", "--verify", &commit]);
        if found.is_some_and(|(found, _)| found) {
            return Some(true);
        }
        let (_, shallow) = self.git(&["rev-parse", "--is-shallow-repository"])?;
        (shallow == "false").then_some(false)
    }
    fn has_code(&self, pattern: &str) -> Option<bool> {
        let code = [".", ":(exclude).design-map", ":(exclude)docs"];
        let search = ["grep", "--untracked", "-qE", "-e", pattern, "--"];
        Some(self.git(&[&search[..], &code].concat())?.0)
    }
}

/// Replace a file in one step, so a stopped write never leaves half a map.
fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut draft = path.as_os_str().to_owned();
    draft.push(format!(".{}.tmp", process::id()));
    fs::write(&draft, text)?;
    fs::rename(&draft, path)
}

#[derive(Default)]
struct Args {
    words: Vec<String>,
    dir: Option<String>,
    doc: Option<String>,
    title: Option<String>,
    check_doc: bool,
    agent: bool,
    aligned: bool,
}

fn args() -> Result<Args, Failure> {
    let (mut args, mut rest) = (Args::default(), env::args().skip(1));
    while let Some(arg) = rest.next() {
        let slot = match arg.as_str() {
            "--check-doc" => {
                args.check_doc = true;
                continue;
            }
            "--agent" => {
                args.agent = true;
                continue;
            }
            "--aligned" => {
                args.aligned = true;
                continue;
            }
            "--dir" => &mut args.dir,
            "--doc" => &mut args.doc,
            "--title" => &mut args.title,
            flag if flag.starts_with('-') => return Err(USAGE.into()),
            _ => {
                args.words.push(arg);
                continue;
            }
        };
        let value = rest.next().filter(|value| !value.starts_with('-'));
        *slot = Some(value.ok_or(USAGE)?);
    }
    Ok(args)
}

fn run() -> Result<(), Failure> {
    let args = args()?;
    let words: Vec<&str> = args.words.iter().map(String::as_str).collect();
    let root = PathBuf::from(args.dir.as_deref().unwrap_or("."));
    let doc = root.join(args.doc.as_deref().unwrap_or("docs/DESIGN-MAP.md"));
    let checkout = Folder(root.clone());
    let load = || DesignMap::load(&checkout);
    match words[..] {
        ["check"] => {
            let map = load()?;
            if args.check_doc && fs::read_to_string(&doc)? != map.summary() {
                return Err(format!("{} does not match the map", doc.display()).into());
            }
            let count = |kind| map.map().items.iter().filter(|i| i.kind == kind).count();
            println!(
                "[{}] OK · mechanisms {} · pillars {} · evidence {} · decisions {} · cargo crates {}",
                map.map().project.name,
                count(Kind::Mechanism),
                count(Kind::Pillar),
                map.evidence().len(),
                map.decisions().len(),
                map.crates()
            );
        }
        ["brief"] => println!("{}", load()?.list()),
        ["brief", id] => {
            let format = if args.agent {
                Format::Agent
            } else {
                Format::Issue
            };
            println!("{}", load()?.brief(id, format)?);
        }
        ["doc"] => write(&doc, &load()?.summary())?,
        ["record", file] => {
            let entry = Decision::parse(&fs::read_to_string(file)?)?;
            let map = load()?.record(&checkout, &entry, args.aligned)?;
            for (path, text) in map.writes(&entry) {
                write(&root.join(path), &text)?;
            }
        }
        ["issue", id] => match load()?.issue(id, args.title.as_deref())? {
            Issue::Linked { repo, numbers } => {
                for number in numbers {
                    println!("Already linked: https://github.com/{repo}/issues/{number}");
                }
            }
            Issue::Draft(draft) => println!(
                "Repo: {}\nTitle: {}\nMilestone: {}\n\n{}",
                draft.repo,
                draft.title,
                draft.milestones.join(" or "),
                draft.body
            ),
        },
        ["link", id, number] => {
            let map = load()?.link_issue(&checkout, id, number.parse()?)?;
            write(&root.join(".design-map/map.json"), &map.map_json())?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        process::exit(1);
    }
}
