// SPDX-License-Identifier: AGPL-3.0-only
//! Compose several kits in one agent. An agent that chats, researches and codes
//! carries only a line for each kit. The model opens a kit when a task calls for
//! it, and its text joins the end of the conversation. Nothing here selects a
//! kit ahead of the model, grants a tool or takes one away.
use crate::Error;
use crate::format::{self, Manifest, Tier, Tiers};
use crate::pack::{self, Packs};

/// A kit as a product declares it. With neither `about` nor `instructions` the
/// name stands for a kit of a chosen pack.
#[derive(Clone, Copy, Debug, Default)]
pub struct Declared<'a> {
    pub kind: &'a str,
    pub about: &'a str,
    pub tools: &'a [String],
    pub instructions: &'a str,
    pub effort: Option<&'a str>,
}

/// One kind of work, ready to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkKit {
    pub kind: String,
    /// Its line in the table of contents.
    pub about: String,
    /// Tools it cannot do without.
    pub needs: Vec<String>,
    /// Further tools for a dedicated run, where they exist.
    pub also: Vec<String>,
    /// Hints for the host.
    pub tiers: Tiers,
    opening: String,
    run: String,
}

impl WorkKit {
    fn read(packs: &Packs, declared: Declared<'_>) -> Result<Self, Error> {
        let kind = declared.kind;
        let refuse = |why| Error::Kit(kind.into(), why);
        let own = !declared.about.trim().is_empty() || !declared.instructions.trim().is_empty();
        let Some(kit) = packs.kit(kind) else {
            if !own {
                return Err(Error::Unknown("kit", kind.into()));
            }
            return Self::own(declared);
        };
        // A product that means its own kit must not get another text by accident.
        if own {
            return Err(refuse("belongs to a pack, so give yours another name"));
        }
        Self::packed(kit)
    }

    /// The kit as its pack describes it.
    pub(crate) fn packed(kit: &pack::Kit) -> Result<Self, Error> {
        let (kind, pages) = (kit.kind, kit.pages);
        let refuse = |why| Error::Kit(kind.into(), why);
        let invalid = |_| refuse("has an invalid manifest");
        let context = Manifest::parse(kind, kit.manifest)
            .map_err(invalid)?
            .context
            .ok_or_else(|| refuse("has no context"))?;
        let text = |names: &[String]| -> Result<String, Error> {
            let find = |name: &String| pages.iter().find(|(page, _)| page == name);
            let texts: Option<Vec<_>> = names.iter().map(|n| Some(find(n)?.1.trim())).collect();
            Ok(texts
                .ok_or_else(|| refuse("includes a page it does not have"))?
                .join("\n\n"))
        };
        Ok(Self {
            kind: kind.into(),
            about: context.about,
            needs: context.needs,
            also: context.also,
            tiers: context.tiers,
            opening: text(&context.opening.include)?,
            run: text(&context.run)?,
        })
    }

    fn own(declared: Declared<'_>) -> Result<Self, Error> {
        let refuse = |why| Error::Kit(declared.kind.into(), why);
        if !format::named(declared.kind) {
            return Err(refuse("needs a plain name"));
        }
        let about = format::about(declared.about)
            .map_err(|_| refuse("needs an about line of at most 80 characters"))?;
        let text = declared.instructions.trim();
        if text.is_empty() {
            return Err(refuse("needs instructions"));
        }
        let repeated = |(i, tool): (usize, &String)| {
            tool.trim().is_empty() || declared.tools[..i].contains(tool)
        };
        if declared.tools.iter().enumerate().any(repeated) {
            return Err(refuse("names an empty or repeated tool"));
        }
        let run = match declared.effort {
            None => None,
            Some("low") => Some(Tier::Low),
            Some("medium") => Some(Tier::Medium),
            Some("high") => Some(Tier::High),
            Some(other) => return Err(Error::Unknown("kit effort", other.into())),
        };
        Ok(Self {
            kind: declared.kind.into(),
            about,
            needs: declared.tools.to_vec(),
            also: Vec::new(),
            tiers: Tiers {
                run,
                background: None,
            },
            opening: text.into(),
            run: text.into(),
        })
    }

    /// What the end of the conversation gets when a task begins. It says where
    /// it ends, so it does not follow the person into the next subject.
    #[must_use]
    pub fn guidance(&self) -> String {
        format!(
            "Kit {}\n{}\n\nThis covers the current task only. Your tools and permissions are the \
             same as before. When the person turns to something else, leave it behind.",
            self.kind, self.opening
        )
    }

    /// The same text for an agent that does nothing else.
    #[must_use]
    pub fn opening(&self) -> &str {
        &self.opening
    }

    /// Every page of the kit, for a run of its own.
    #[must_use]
    pub fn run(&self) -> &str {
        &self.run
    }

    /// The kit's tools among `available`, or `None` without one it needs.
    #[must_use]
    pub fn tools(&self, available: &[&str]) -> Option<Vec<String>> {
        let has = |tool: &&String| available.contains(&tool.as_str());
        self.needs.iter().all(|tool| has(&tool)).then(|| {
            let also = self.also.iter().filter(has);
            self.needs.iter().chain(also).cloned().collect()
        })
    }
}

/// The kits of one agent, in the order of its declaration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kits(Vec<WorkKit>);

impl Kits {
    /// # Errors
    /// Names a kit that does not exist, is declared twice or cannot be used.
    pub fn read<'a>(
        packs: &Packs,
        declared: impl IntoIterator<Item = Declared<'a>>,
    ) -> Result<Self, Error> {
        let mut kits: Vec<WorkKit> = Vec::new();
        for entry in declared {
            let kit = WorkKit::read(packs, entry)?;
            if kits.iter().any(|known| known.kind == kit.kind) {
                return Err(Error::Kit(kit.kind, "is declared twice"));
            }
            kits.push(kit);
        }
        Ok(Self(kits))
    }

    pub fn iter(&self) -> impl Iterator<Item = &WorkKit> {
        self.0.iter()
    }

    #[must_use]
    pub fn get(&self, kind: &str) -> Option<&WorkKit> {
        self.0.iter().find(|kit| kit.kind == kind)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The kits a session can offer: those whose tools it has, without the one
    /// its opening already carries.
    #[must_use]
    pub fn offered(&self, available: &[&str], open: Option<&str>) -> Self {
        let kept = self.iter().filter(|kit| {
            open != Some(kit.kind.as_str())
                && kit
                    .needs
                    .iter()
                    .all(|tool| available.contains(&tool.as_str()))
        });
        Self(kept.cloned().collect())
    }

    /// The only kit of an agent that has exactly one.
    #[must_use]
    pub fn single(&self) -> Option<&WorkKit> {
        match self.0.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// One line for each kit, or nothing when there is none to choose.
    #[must_use]
    pub fn contents(&self) -> Option<String> {
        let line = |kit: &WorkKit| format!("- {}: {}", kit.kind, kit.about);
        (!self.is_empty()).then(|| self.iter().map(line).collect::<Vec<_>>().join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{Kit, Pack};

    fn packs() -> Packs {
        macro_rules! kit {
            ($kind:literal, $needs:literal) => {
                Kit {
                    kind: $kind,
                    manifest: concat!(
                        "{kind: ",
                        $kind,
                        ", skills: {entry: [start], listed: [], on_request: [], never: []}, ",
                        "tools: [], machine: {}, outbound: [], secrets: [], spend_limit: none, ",
                        "paid_tools: [], checks: {proof: [artifacts], judged: []}, ",
                        "result: {artifacts: [out]}, origin: {approval: merge, sandbox: true}, ",
                        "context: {about: Some work, tools: {needs: ",
                        $needs,
                        ", also: [grep, web_fetch]}, ",
                        "opening: {budget: 4, include: [page.md]}, run: [page.md]}}"
                    ),
                    pages: &[("page.md", "Do it well.")],
                }
            };
        }
        static PACK: Pack = Pack {
            name: "desk",
            skills: &[],
            kits: &[
                kit!("code", "[read, edit, shell]"),
                kit!("research", "[read, web_search]"),
            ],
            scenarios: &[],
            retired: "",
        };
        Packs::choose(&[&PACK], ["desk"]).unwrap()
    }

    fn named(kind: &str) -> Declared<'_> {
        Declared {
            kind,
            ..Declared::default()
        }
    }

    #[test]
    fn a_kit_that_cannot_be_used_is_refused_by_name() {
        let refused = |declared: &[Declared<'_>]| {
            Kits::read(&packs(), declared.iter().copied())
                .unwrap_err()
                .to_string()
        };
        assert_eq!(refused(&[named("cdoe")]), "unknown kit \"cdoe\"");
        assert_eq!(
            refused(&[named("code"), named("code")]),
            "kit \"code\" is declared twice"
        );
        let menu = Declared {
            about: "Plan the week's meals",
            instructions: "Ask about allergies first.",
            ..named("menu")
        };
        Kits::read(&packs(), [menu]).unwrap();
        for (declared, why) in [
            (
                Declared {
                    kind: "code",
                    ..menu
                },
                "kit \"code\" belongs to a pack",
            ),
            (
                Declared {
                    about: "a\nb",
                    ..menu
                },
                "kit \"menu\" needs an about line",
            ),
            (
                Declared {
                    instructions: " ",
                    ..menu
                },
                "kit \"menu\" needs instructions",
            ),
            (
                Declared {
                    effort: Some("hihg"),
                    ..menu
                },
                "unknown kit effort \"hihg\"",
            ),
        ] {
            let text = refused(&[declared]);
            assert!(text.starts_with(why), "{text}");
        }
    }

    #[test]
    fn a_kit_that_opens_with_more_text_than_its_budget_composes_whole() {
        let kits = Kits::read(&packs(), [named("code")]).unwrap();
        let text = kits.get("code").unwrap().opening();
        assert_eq!(text, "Do it well.");
        assert!(text.chars().count() > 4);
    }

    #[test]
    fn a_session_offers_what_it_can_open_and_nothing_twice() {
        let kits = Kits::read(&packs(), ["code", "research"].map(named)).unwrap();
        let tools = ["read", "edit", "shell", "grep"];
        let offered = kits.offered(&tools, None);
        assert_eq!(offered.single().unwrap().kind, "code");
        assert_eq!(
            offered.get("code").unwrap().tools(&tools).unwrap(),
            ["read", "edit", "shell", "grep"]
        );
        assert_eq!(kits.get("research").unwrap().tools(&tools), None);
        let none = kits.offered(&tools, Some("code"));
        assert!(none.is_empty());
        assert_eq!(none.contents(), None);
    }
}
