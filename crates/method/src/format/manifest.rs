use super::*;

#[derive(Debug)]
pub struct Manifest {
    pub kind: String,
    pub unavailable: Option<Unavailable>,
    pub skills: Skills,
    pub tools: Vec<String>,
    pub machine: Machine,
    pub outbound: BTreeSet<String>,
    pub writes: Vec<Write>,
    pub secrets: Vec<String>,
    /// What the author says about a budget. Nothing here enforces it.
    pub spend_limit: Option<SpendLimit>,
    pub paid_tools: Vec<PaidTool>,
    pub checks: Checks,
    pub artifacts: Vec<String>,
    pub origin: Origin,
    /// Set when an agent can work with this kit inside a conversation.
    pub context: Option<Context>,
}

/// What a conversation or a dedicated run opens with. It grants no tool.
#[derive(Debug)]
pub struct Context {
    /// The kit's line in an agent's table of contents.
    pub about: String,
    /// Tools of the core that the kit cannot do without.
    pub needs: Vec<String>,
    /// Further tools that a dedicated run also gets where they exist.
    pub also: Vec<String>,
    pub opening: Opening,
    /// Pages for a dedicated run, which has room for all of them.
    pub run: Vec<String>,
    pub tiers: Tiers,
}

/// The pages added to an open conversation, all of them in full.
#[derive(Debug)]
pub struct Opening {
    /// The size the author aims for, in characters. A longer text is no fault.
    pub budget: Option<u64>,
    pub include: Vec<String>,
}

/// Hints. The host decides which model and effort they stand for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tiers {
    pub run: Option<Tier>,
    pub background: Option<Tier>,
}
choices!(Tier { Low => "low", Medium => "medium", High => "high" });

/// The longest line of a table of contents, in characters.
const MAX_ABOUT: usize = 80;

/// One short line, since every kit's stands in the opening.
pub(crate) fn about(text: &str) -> Parsed<String> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_ABOUT || text.contains(char::is_control) {
        return Err(Invalid(
            "kit description, one line of at most 80 characters",
        ));
    }
    Ok(text.into())
}

fn context(v: &Value) -> Parsed<Context> {
    fields(v, &["about", "tools", "opening", "run"], &["tiers"])?;
    let (tools, opening) = (&v["tools"], &v["opening"]);
    fields(tools, &["needs"], &["also"])?;
    fields(opening, &["include"], &["budget"])?;
    let needs = list(&tools["needs"], name)?;
    let also = tools.get("also").map(|t| list(t, name)).transpose()?;
    let also = also.unwrap_or_default();
    unique(needs.iter().chain(&also))?;
    let pages = |v| {
        let pages = list(v, name)?;
        unique(&pages)?;
        if pages.is_empty() {
            return Err(Invalid("empty kit pages"));
        }
        Ok(pages)
    };
    let tier = |key| -> Parsed<Option<Tier>> {
        let tiers = v.get("tiers");
        tiers.and_then(|t| t.get(key)).map(Tier::read).transpose()
    };
    if let Some(tiers) = v.get("tiers") {
        fields(tiers, &[], &["run", "background"])?;
    }
    Ok(Context {
        about: about(string(&v["about"])?)?,
        needs,
        also,
        opening: Opening {
            budget: opening.get("budget").map(number).transpose()?,
            include: pages(&opening["include"])?,
        },
        run: pages(&v["run"])?,
        tiers: Tiers {
            run: tier("run")?,
            background: tier("background")?,
        },
    })
}
#[derive(Debug)]
pub struct Unavailable {
    pub code: String,
    pub reason: String,
}
#[derive(Debug)]
pub struct Skills {
    pub entry: Vec<String>,
    pub listed: Listed,
    pub on_request: Vec<String>,
    pub never: Vec<String>,
}
#[derive(Debug)]
pub enum Listed {
    All,
    Names(Vec<String>),
}
#[derive(Debug)]
pub struct Machine {
    pub os: Option<String>,
    pub memory: Option<u64>,
    pub gpu_memory: Option<u64>,
    pub permissions: Vec<String>,
    pub steady: bool,
    pub fast_link: bool,
}
choices!(Write {
    GitPush => "git_push",
    PullRequest => "pull_request",
    Merge => "merge",
    Upload => "upload",
    MailSend => "mail_send",
    MessageSend => "message_send",
    OrderPlace => "order_place",
});
choices!(SpendLimit { None => "none", Budget => "budget" });
#[derive(Debug)]
pub struct PaidTool {
    pub tool: String,
    pub service: String,
    /// Unknown if the author names none. Zero is free.
    pub price: Option<Price>,
}
#[derive(Debug)]
pub enum Price {
    PerCall(u64),
    PerGpuMinute(u64),
}
#[derive(Debug)]
pub struct Checks {
    pub proof: Vec<Proof>,
    pub judged: Vec<String>,
}
#[derive(Debug)]
pub enum Proof {
    Forge,
    Artifacts,
    Rerun(String),
}
#[derive(Debug)]
pub enum Origin {
    Bundled,
    Plugin { source: String, commit: String },
}

impl Skills {
    pub fn names(&self) -> impl Iterator<Item = &String> {
        let listed = match &self.listed {
            Listed::Names(items) => items.as_slice(),
            Listed::All => &[],
        };
        self.entry
            .iter()
            .chain(listed)
            .chain(&self.on_request)
            .chain(&self.never)
    }

    /// Includes requested skills. The host checks file existence separately.
    pub fn can_supply(&self, skill: &str, siblings: &[Manifest]) -> bool {
        let has = |items: &[String]| items.iter().any(|s| s == skill);
        !has(&self.never)
            && (has(&self.entry)
                || has(&self.on_request)
                || match &self.listed {
                    Listed::Names(items) => has(items),
                    Listed::All => !siblings.iter().any(|kit| has(&kit.skills.entry)),
                })
    }

    fn read(v: &Value) -> Parsed<Self> {
        fields(v, &["entry", "listed", "on_request", "never"], &[])?;
        let skills = Self {
            entry: list(&v["entry"], name)?,
            listed: if v["listed"] == "all" {
                Listed::All
            } else {
                Listed::Names(list(&v["listed"], name)?)
            },
            on_request: list(&v["on_request"], name)?,
            never: list(&v["never"], name)?,
        };
        if skills.entry.is_empty() {
            return Err(Invalid("empty entry skills"));
        }
        unique(skills.names())?;
        Ok(skills)
    }
}

fn machine(v: &Value) -> Parsed<Machine> {
    fields(
        v,
        &[],
        &[
            "os",
            "memory",
            "gpu_memory",
            "permissions",
            "steady",
            "fast_link",
        ],
    )?;
    Ok(Machine {
        os: v.get("os").map(name).transpose()?,
        memory: v.get("memory").map(number).transpose()?,
        gpu_memory: v.get("gpu_memory").map(number).transpose()?,
        permissions: v
            .get("permissions")
            .map(|p| list(p, name))
            .transpose()?
            .unwrap_or_default(),
        steady: v.get("steady").map(boolean).transpose()?.unwrap_or(false),
        fast_link: v
            .get("fast_link")
            .map(boolean)
            .transpose()?
            .unwrap_or(false),
    })
}

fn price(v: &Value) -> Parsed<Price> {
    fields(v, &[], &["per_call", "per_gpu_minute"])?;
    match (v.get("per_call"), v.get("per_gpu_minute")) {
        (Some(n), None) => Ok(Price::PerCall(number(n)?)),
        (None, Some(n)) => Ok(Price::PerGpuMinute(number(n)?)),
        _ => Err(Invalid("price")),
    }
}

fn paid_tool(v: &Value) -> Parsed<PaidTool> {
    fields(v, &["tool", "service", "kind"], &["price"])?;
    if string(&v["kind"])? != "metered" {
        return Err(Invalid("paid tool kind"));
    }
    Ok(PaidTool {
        tool: name(&v["tool"])?,
        service: name(&v["service"])?,
        price: v.get("price").map(price).transpose()?,
    })
}

fn proof(v: &Value, skills: &Skills) -> Parsed<Proof> {
    match v.as_str() {
        Some("forge") => Ok(Proof::Forge),
        Some("artifacts") => Ok(Proof::Artifacts),
        Some(_) => Err(Invalid("proof")),
        None => {
            fields(v, &["rerun"], &[])?;
            let path = string(&v["rerun"])?;
            let (skill, _) = path.split_once('/').ok_or(Invalid("rerun path"))?;
            if !path.split('/').all(named) || !skills.can_supply(skill, &[]) {
                return Err(Invalid("rerun skill or path"));
            }
            Ok(Proof::Rerun(path.into()))
        }
    }
}

fn origin(v: &Value) -> Parsed<Origin> {
    fields(v, &["approval", "sandbox"], &["source", "commit"])?;
    if !boolean(&v["sandbox"])? {
        return Err(Invalid("sandbox"));
    }
    match (string(&v["approval"])?, v.get("source"), v.get("commit")) {
        ("merge", None, None) => Ok(Origin::Bundled),
        ("owner", Some(source), Some(commit)) => {
            let commit = string(commit)?;
            if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Invalid("commit"));
            }
            Ok(Origin::Plugin {
                source: https(source)?,
                commit: commit.into(),
            })
        }
        _ => Err(Invalid("origin")),
    }
}

impl Manifest {
    /// Read one manifest against its folder name. For a collection, also
    /// check rerun file membership with the other kits via [Skills::can_supply].
    pub fn parse(folder: &str, yaml: &str) -> Parsed<Self> {
        let v = document(yaml)?;
        fields(
            &v,
            &[
                "kind",
                "skills",
                "tools",
                "machine",
                "outbound",
                "secrets",
                "paid_tools",
                "checks",
                "result",
                "origin",
            ],
            &["writes", "unavailable", "context", "spend_limit"],
        )?;
        let kind = name(&v["kind"])?;
        if kind != folder {
            return Err(Invalid("kit folder"));
        }
        let unavailable = v
            .get("unavailable")
            .map(|u| {
                fields(u, &["code", "reason"], &[])?;
                let reason = string(&u["reason"])?;
                if reason.trim().is_empty() {
                    return Err(Invalid("unavailable reason"));
                }
                Ok(Unavailable {
                    code: name(&u["code"])?,
                    reason: reason.into(),
                })
            })
            .transpose()?;
        let skills = Skills::read(&v["skills"])?;
        let spend_limit = v.get("spend_limit").map(SpendLimit::read).transpose()?;
        let paid_tools = list(&v["paid_tools"], paid_tool)?;
        unique(paid_tools.iter().map(|p| &p.tool))?;
        let checks = &v["checks"];
        fields(checks, &["proof", "judged"], &[])?;
        let checks = Checks {
            proof: list(&checks["proof"], |p| proof(p, &skills))?,
            judged: list(&checks["judged"], name)?,
        };
        if checks.proof.is_empty() && checks.judged.is_empty() {
            return Err(Invalid("empty checks"));
        }
        fields(&v["result"], &["artifacts"], &[])?;
        Ok(Self {
            kind,
            unavailable,
            skills,
            spend_limit,
            paid_tools,
            checks,
            tools: list(&v["tools"], name)?,
            machine: machine(&v["machine"])?,
            outbound: list(&v["outbound"], |s| host(string(s)?))?
                .into_iter()
                .collect(),
            writes: v
                .get("writes")
                .map(|w| list(w, Write::read))
                .transpose()?
                .unwrap_or_default(),
            secrets: list(&v["secrets"], name)?,
            artifacts: list(&v["result"]["artifacts"], name)?,
            origin: origin(&v["origin"])?,
            context: v.get("context").map(context).transpose()?,
        })
    }
}
