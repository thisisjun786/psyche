use super::*;

/// Names and declarations from the same release as the scenario.
pub struct Catalog<'a> {
    pub kits: &'a [Manifest],
    pub how: &'a [&'a str],
    pub what: &'a [&'a str],
    pub retired: &'a str,
}
#[derive(Debug)]
pub struct Scenario {
    pub id: String,
    pub version: u64,
    pub category: Category,
    pub name: Words,
    pub summary: Words,
    pub search_words: Words<Vec<String>>,
    pub inputs: Vec<Input>,
    pub playbook: Playbook,
    pub kits: Vec<String>,
    pub connections: Vec<Connection>,
    pub effects: Effects,
    pub modes: Vec<Mode>,
    pub availability: Availability,
    pub steps: Vec<Step>,
    /// A synthetic example only.
    pub result: Words,
    pub handoff: Handoff,
}
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Words<T = String> {
    pub ko: T,
    pub en: T,
}
#[derive(Debug)]
pub struct Input {
    pub key: String,
    pub kind: InputType,
    pub label: Words,
    pub required: bool,
    pub differs_from: Option<String>,
}
#[derive(Debug)]
pub enum InputType {
    Text { max_length: u64 },
    Number { unit: Unit, min: u64, max: u64 },
    Date,
    TimeWindow,
    Document { accepts: Vec<DocumentForm> },
}
#[derive(Debug)]
pub struct Playbook {
    pub how: String,
    pub what: Option<String>,
}
#[derive(Debug)]
pub struct Effects {
    pub reads: Vec<ReadSource>,
    pub changes_source: bool,
    pub writes: Vec<Write>,
    pub delivers: bool,
    pub charges: bool,
}
#[derive(Debug)]
pub enum Availability {
    Runnable,
    ExampleOnly { reason: Words },
}
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Step {
    pub by: Actor,
    pub text: Words,
}
#[derive(Debug)]
pub struct Handoff {
    pub text: Words,
    pub url: Option<String>,
}

choices!(Category {
    Travel => "travel",
    DailyLife => "daily_life",
    Shopping => "shopping",
    Work => "work",
});
choices!(Unit { Krw => "krw", Pieces => "pieces" });
choices!(DocumentForm { PastedText => "pasted_text", TextFile => "text_file" });
choices!(Connection {
    Calendar => "calendar",
    Discord => "discord",
    Mail => "mail",
    Slack => "slack",
});
choices!(Mode { Once => "once", Recurring => "recurring", Conditional => "conditional" });
choices!(ReadSource { GivenDocuments => "given_documents", PublicWeb => "public_web" });
choices!(Actor { Agent => "agent", Person => "person" });

fn distinct<T: Ord>(v: &Value, read: impl Fn(&Value) -> Parsed<T>) -> Parsed<Vec<T>> {
    let items = list(v, read)?;
    unique(&items)?;
    Ok(items)
}

fn id(v: &Value) -> Parsed<String> {
    let s = string(v)?;
    if s.len() > 64
        || s.split('-').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return Err(Invalid("ID"));
    }
    Ok(s.into())
}

fn line(v: &Value) -> Parsed<String> {
    let s = string(v)?;
    if s.is_empty()
        || s.trim() != s
        || s.chars().count() > 200
        || s.contains(char::is_control)
        || s.contains(['\u{2028}', '\u{2029}'])
    {
        return Err(Invalid("display line"));
    }
    Ok(s.into())
}
fn bilingual<T>(v: &Value, read: impl Fn(&Value) -> Parsed<T>) -> Parsed<Words<T>> {
    fields(v, &["ko", "en"], &[])?;
    Ok(Words {
        ko: read(&v["ko"])?,
        en: read(&v["en"])?,
    })
}
fn words(v: &Value) -> Parsed<Words> {
    bilingual(v, line)
}

fn input(v: &Value) -> Parsed<Input> {
    let constraints = |extra: &[&str]| fields(v, &["key", "type", "label", "required"], extra);
    let kind = match string(&v["type"])? {
        "text" => {
            constraints(&["max_length", "differs_from"])?;
            InputType::Text {
                max_length: positive(&v["max_length"])?,
            }
        }
        "number" => {
            constraints(&["unit", "min", "max", "differs_from"])?;
            let (min, max) = (number(&v["min"])?, number(&v["max"])?);
            if min > max || max >= 100_000_000 {
                return Err(Invalid("number range"));
            }
            InputType::Number {
                unit: Unit::read(&v["unit"])?,
                min,
                max,
            }
        }
        "date" | "time_window" => {
            constraints(&["differs_from"])?;
            if v["type"] == "date" {
                InputType::Date
            } else {
                InputType::TimeWindow
            }
        }
        "document" => {
            constraints(&["accepts", "differs_from"])?;
            let accepts = distinct(&v["accepts"], DocumentForm::read)?;
            if accepts.is_empty() {
                return Err(Invalid("document forms"));
            }
            InputType::Document { accepts }
        }
        _ => return Err(Invalid("input type")),
    };
    Ok(Input {
        key: id(&v["key"])?,
        kind,
        label: words(&v["label"])?,
        required: boolean(&v["required"])?,
        differs_from: v.get("differs_from").map(id).transpose()?,
    })
}

fn inputs(v: &Value) -> Parsed<Vec<Input>> {
    let inputs = list(v, input)?;
    unique(inputs.iter().map(|i| &i.key))?;
    for input in &inputs {
        if let Some(other) = &input.differs_from
            && (other == &input.key
                || !inputs.iter().any(|i| {
                    &i.key == other
                        && std::mem::discriminant(&input.kind) == std::mem::discriminant(&i.kind)
                }))
        {
            return Err(Invalid("differs_from"));
        }
    }
    Ok(inputs)
}

fn effects(v: &Value, inputs: &[Input], kits: &[String], catalog: &Catalog<'_>) -> Parsed<Effects> {
    fields(
        v,
        &["reads", "changes_source", "writes", "delivers", "charges"],
        &[],
    )?;
    let effects = Effects {
        reads: distinct(&v["reads"], ReadSource::read)?,
        changes_source: boolean(&v["changes_source"])?,
        writes: distinct(&v["writes"], Write::read)?,
        delivers: boolean(&v["delivers"])?,
        charges: boolean(&v["charges"])?,
    };
    let mut writes = BTreeSet::new();
    let mut delivers = false;
    let mut charges = false;
    for kind in kits {
        let kit = catalog
            .kits
            .iter()
            .find(|k| &k.kind == kind)
            .ok_or(Invalid("kit reference"))?;
        writes.extend(kit.writes.iter().copied());
        delivers |= !kit.writes.is_empty() || !kit.outbound.is_empty();
        charges |= kit.spend_limit == SpendLimit::Budget;
    }
    let documents = inputs
        .iter()
        .any(|i| matches!(i.kind, InputType::Document { .. }));
    if effects.reads.contains(&ReadSource::GivenDocuments) != documents
        || effects.delivers != delivers
        || effects.charges != charges
        || (effects.changes_source && writes.is_empty())
        || writes != effects.writes.iter().copied().collect()
    {
        return Err(Invalid("effects"));
    }
    Ok(effects)
}

fn availability(v: &Value) -> Parsed<Availability> {
    fields(v, &["status"], &["reason"])?;
    match (string(&v["status"])?, v.get("reason")) {
        ("runnable", None) => Ok(Availability::Runnable),
        ("example_only", Some(reason)) => Ok(Availability::ExampleOnly {
            reason: words(reason)?,
        }),
        _ => Err(Invalid("availability")),
    }
}

impl Scenario {
    /// The file stem excludes the YAML extension. Version history and human
    /// review of examples remain release checks.
    pub fn parse(stem: &str, yaml: &str, catalog: &Catalog<'_>) -> Parsed<Self> {
        let v = document(yaml)?;
        fields(
            &v,
            &[
                "id",
                "version",
                "category",
                "name",
                "summary",
                "search_words",
                "inputs",
                "playbook",
                "kits",
                "connections",
                "effects",
                "modes",
                "availability",
                "steps",
                "result",
                "handoff",
            ],
            &[],
        )?;
        let id = id(&v["id"])?;
        if id != stem || catalog.retired.lines().any(|s| s.trim() == id) {
            return Err(Invalid("file name or retired ID"));
        }
        let book = &v["playbook"];
        fields(book, &["how"], &["what"])?;
        let playbook = Playbook {
            how: name(&book["how"])?,
            what: book.get("what").map(name).transpose()?,
        };
        if !catalog.how.contains(&playbook.how.as_str())
            || playbook
                .what
                .as_deref()
                .is_some_and(|w| !catalog.what.contains(&w))
        {
            return Err(Invalid("playbook reference"));
        }
        unique(catalog.kits.iter().map(|kit| &kit.kind))?;
        let kits = distinct(&v["kits"], name)?;
        let inputs = inputs(&v["inputs"])?;
        let effects = effects(&v["effects"], &inputs, &kits, catalog)?;
        let search_words = bilingual(&v["search_words"], |v| distinct(v, line))?;
        let modes = distinct(&v["modes"], Mode::read)?;
        let steps = distinct(&v["steps"], |s| {
            fields(s, &["by", "text"], &[])?;
            Ok(Step {
                by: Actor::read(&s["by"])?,
                text: words(&s["text"])?,
            })
        })?;
        if modes.is_empty()
            || steps.is_empty()
            || search_words.ko.is_empty()
            || search_words.en.is_empty()
        {
            return Err(Invalid("empty modes, steps or search words"));
        }
        let availability = availability(&v["availability"])?;
        let takes_paste = inputs.iter().any(|input| match &input.kind {
            InputType::Document { accepts } => accepts.contains(&DocumentForm::PastedText),
            _ => false,
        });
        if matches!(availability, Availability::Runnable) && takes_paste {
            let limit = |s: &str| {
                s.split(|c: char| !c.is_ascii_digit() && c != ',')
                    .any(|part| matches!(part.trim_matches(','), "4,000" | "4000"))
            };
            if !steps
                .iter()
                .any(|step| limit(&step.text.ko) && limit(&step.text.en))
            {
                return Err(Invalid("pasted text limit notice"));
            }
        }
        let result = &v["result"];
        fields(result, &["synthetic", "text"], &[])?;
        if !boolean(&result["synthetic"])? {
            return Err(Invalid("synthetic result"));
        }
        let handoff = &v["handoff"];
        fields(handoff, &["text"], &["url"])?;
        Ok(Self {
            id,
            version: positive(&v["version"])?,
            category: Category::read(&v["category"])?,
            name: words(&v["name"])?,
            summary: words(&v["summary"])?,
            search_words,
            inputs,
            playbook,
            kits,
            connections: distinct(&v["connections"], Connection::read)?,
            effects,
            modes,
            availability,
            steps,
            result: words(&result["text"])?,
            handoff: Handoff {
                text: words(&handoff["text"])?,
                url: handoff.get("url").map(https).transpose()?,
            },
        })
    }
}
