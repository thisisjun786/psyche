// SPDX-License-Identifier: AGPL-3.0-only
//! Public pipe format. No outlet, execution or journal types cross this boundary.
pub use crate::clotho::opened::SpaceView;
pub use psys_behavior::{
    adaptation::{Kind as CorrectionKind, Verdict as RuleAdvice},
    contacts::ReportView,
    habits::{Decision as RuleDecision, RuleView, State as RuleState},
    initiative::Preference as ContactPreference,
    questions::{Choice as DecisionChoice, View as DecisionView},
};
pub use psys_kit::work_list::Part as WorkPart;
pub use psys_runtime::Reason as QuestionReason;
use psys_types::{Delivery, Entry, Item, Reset};
pub use psys_types::{How as Outcome, Role};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read, Write};

const MAX_LINE: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    Interrupt,
    Follow,
}

impl From<When> for Delivery {
    fn from(when: When) -> Self {
        match when {
            When::Interrupt => Self::Immediate,
            When::Follow => Self::FollowUp,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Prompt {
        id: u64,
        text: String,
        /// Absolute paths of files on this computer that go with the message.
        /// Core has read them once it answers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<std::path::PathBuf>,
        /// Who wrote it, in a chat that several people share.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<Box<Speaker>>,
    },
    Words {
        id: u64,
        run: String,
        when: When,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<std::path::PathBuf>,
        /// Who wrote it, in a chat that several people share.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<Box<Speaker>>,
    },
    TakeBack {
        id: u64,
        message: String,
    },
    Decision {
        id: u64,
        run: String,
        act: u64,
        revision: u64,
        permission: String,
        allow: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal_reason: Option<String>,
    },
    Stop {
        id: u64,
        run: String,
    },
    Status {
        id: u64,
    },
    History {
        id: u64,
    },
    Forget {
        id: u64,
        seq: u64,
    },
    Shorten {
        id: u64,
        words: String,
    },
    Replay {
        id: u64,
        after: u64,
    },
    /// Summarize the earlier exchanges when the next message arrives.
    Compact {
        id: u64,
        /// What the summary must keep.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        focus: String,
    },
    /// At least one of the two. A new model starts with its own default effort.
    ChangeModel {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// `default` leaves the choice to the model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// The `provider` of a route in `models`, for a model on that route.
        /// Without it, Core finds the provider by the name of the model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    Close {
        id: u64,
    },
    /// Plan first, or return to ordinary permissions. Only between runs.
    SetMode {
        id: u64,
        mode: WorkMode,
    },
    /// The client shows a page or a window of the agent and saw the person use
    /// its keyboard or pointer. The agent lets go at once.
    PersonInput {
        id: u64,
    },
    /// List the skills the person can ask for.
    Skills {
        id: u64,
    },
    /// Give the model one reviewed skill by name. It grants nothing.
    UseSkill {
        id: u64,
        skill: String,
        /// The message to send once the model has the skill.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Who wrote that message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<Box<Speaker>>,
    },
    /// Read the folder's design map, or record a decision in it.
    Map {
        id: u64,
        action: MapAction,
    },
    /// Show the goals of this project, or move one on. Only a person sends these.
    Goal {
        id: u64,
        action: Box<GoalAction>,
    },
    /// Which case the conversation works on. Corrections stay with it.
    SetCase {
        id: u64,
        task: String,
        case: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipient: Option<String>,
    },
    /// Save a correction made in an earlier message of this session.
    Correct {
        id: u64,
        seq: u64,
        kind: CorrectionKind,
        change: String,
        #[serde(default, skip_serializing_if = "CorrectionOrigin::is_direct")]
        origin: CorrectionOrigin,
    },
    DecideRule {
        id: u64,
        rule: String,
        decision: RuleDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipient: Option<String>,
    },
    Rules {
        id: u64,
    },
    /// Read the room, or change how it may be contacted.
    Contacts {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preference: Option<ContactPreference>,
    },
    /// An obligation the host has accepted. It reaches the room when due.
    Promise {
        id: u64,
        promise: String,
        due_ms: u64,
        text: String,
    },
    CheckIn {
        id: u64,
        text: String,
        /// What the host sees the person doing. Only the judge reads it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<String>,
    },
    /// Mark a message of this session as an open decision, or list them.
    Undecided {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Decide {
        id: u64,
        decision: String,
        choice: DecisionChoice,
    },
    /// Every space of this conversation. It only looks. Spaces are opened and ended by talking.
    Spaces {
        id: u64,
    },
    /// What the background engines are doing. For a status view that asks often.
    Debug {
        id: u64,
    },
    /// The models that this conversation can change to.
    Models {
        id: u64,
    },
    /// Show a temporary draft of one edit. Nothing is written or kept.
    Offer {
        id: u64,
        path: String,
        before: String,
        after: String,
    },
    /// Start the turn that keeps a promise. Only Psyche asks for it, so no client
    /// can send it.
    #[serde(skip)]
    Due {
        due: crate::pieria::turns::Due,
    },
}

/// Who wrote a message in a chat that several people share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speaker {
    pub name: String,
    pub id: String,
    /// This is the person the agent belongs to.
    #[serde(default)]
    pub owner: bool,
}

impl From<Speaker> for psys_types::Speaker {
    fn from(Speaker { name, id, owner }: Speaker) -> Self {
        Self { name, id, owner }
    }
}

/// Where a promised report will come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arrives {
    /// In the chat of the messenger where it was promised.
    Origin,
    /// In the home chat of the messenger.
    Home,
    /// In this conversation, or in the home chat if this one is closed then.
    HereOrHome,
    /// In a conversation that is open then, or else in the next one.
    Conversation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    /// Only reads and lookups are available.
    Plan,
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MapAction {
    /// Card counts, open gates and unfinished cards.
    Status,
    Check,
    /// Show one card and give it to the model.
    Brief {
        card: String,
    },
    /// Only for a decision the person made. `aligned` says they also finished
    /// the dialogue on its cards.
    Record {
        /// The decision as JSON, or the path of a file in the folder.
        entry: String,
        #[serde(default)]
        aligned: bool,
    },
}

impl MapAction {
    /// Whether it adds to the conversation.
    pub fn adds(&self) -> bool {
        matches!(self, Self::Brief { .. } | Self::Record { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalAction {
    /// Every open goal with its cards, its steps and what comes next.
    Status,
    Open(GoalPlan),
    /// Start a step. The model gets its task, what it owes and when to stop.
    Begin {
        goal: String,
        step: String,
    },
    /// Name the evidence of a step that runs. Psyche looks at each one itself.
    Done {
        goal: String,
        step: String,
        /// A command that finished in this conversation since the step started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
        /// `NAME=PATH` for an output, or a path for a `(file)` line.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        /// The person looked at what no command can show.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        seen: bool,
        /// What the receiver of an outward act confirmed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<String>,
    },
    Skip {
        goal: String,
        step: String,
        reason: String,
    },
    /// Let a step that ended run once more.
    Again {
        goal: String,
        step: String,
    },
    /// Close the goal. Refused while anything is missing.
    Accept {
        goal: String,
    },
    /// Give the goal up as it is. What was not delivered stays on record.
    Close {
        goal: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// A goal and where its steps come from: a method, its own list, or one step for
/// each card.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalPlan {
    pub name: String,
    /// What the person wants. Without it the titles of the cards stand in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Cards of the folder's design map.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<String>,
    /// A skill that brings its steps. Each card then goes through all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<GoalStep>,
    /// Folders the work stays within. None sets no limit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<String>,
    /// When to stop before everything is proved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalStep {
    pub id: String,
    pub task: String,
    /// The card that this step works on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    /// Lines that end in `(test)`, `(check)`, `(file)` or `(receipt)`.
    pub done_when: Vec<String>,
    /// Skills whose pages go with the step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
}

impl From<GoalStep> for psys_harness::Step {
    fn from(of: GoalStep) -> Self {
        let mut step = Self::new(&of.id, &of.task);
        step.card = of.card;
        step.needs = of.needs;
        step.skills = of.skills;
        (of.done_when.iter()).fold(step, |step, line| step.done_when(line))
    }
}

impl GoalAction {
    /// Whether it adds to the conversation.
    pub fn adds(&self) -> bool {
        !matches!(self, Self::Status)
    }

    fn valid(&self) -> bool {
        let token = |s: &str| {
            !s.is_empty() && !s.contains(char::is_whitespace) && !s.contains(char::is_control)
        };
        let name = |name: &str| {
            let plain = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
            !name.is_empty() && name.chars().count() <= 64 && name.chars().all(plain)
        };
        match self {
            Self::Status => true,
            Self::Open(plan) => name(&plan.name) && plan.cards.iter().all(|card| token(card)),
            Self::Skip { goal, step, reason } => {
                name(goal) && token(step) && !reason.trim().is_empty()
            }
            Self::Begin { goal, step }
            | Self::Done { goal, step, .. }
            | Self::Again { goal, step } => name(goal) && token(step),
            Self::Accept { goal } | Self::Close { goal, .. } => name(goal),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillView {
    pub name: String,
    pub about: String,
    /// From the project folder, not from this release.
    pub project: bool,
}

/// A folder among the project's skills that holds no valid one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftOut {
    /// Relative to the working folder.
    pub folder: String,
    pub why: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionOrigin {
    #[default]
    Direct,
    Copy,
    Quote,
    Relay,
}

impl CorrectionOrigin {
    fn is_direct(&self) -> bool {
        *self == Self::Direct
    }
}

impl From<CorrectionOrigin> for psys_behavior::adaptation::Origin {
    fn from(origin: CorrectionOrigin) -> Self {
        match origin {
            CorrectionOrigin::Direct => Self::Direct,
            CorrectionOrigin::Copy => Self::Copy,
            CorrectionOrigin::Quote => Self::Quote,
            CorrectionOrigin::Relay => Self::Relay,
        }
    }
}

impl Request {
    pub fn id(&self) -> u64 {
        match self {
            Self::Prompt { id, .. }
            | Self::Words { id, .. }
            | Self::TakeBack { id, .. }
            | Self::Decision { id, .. }
            | Self::Stop { id, .. }
            | Self::Status { id }
            | Self::Debug { id }
            | Self::Models { id }
            | Self::History { id }
            | Self::Forget { id, .. }
            | Self::Shorten { id, .. }
            | Self::Compact { id, .. }
            | Self::Close { id }
            | Self::SetMode { id, .. }
            | Self::PersonInput { id }
            | Self::Skills { id }
            | Self::UseSkill { id, .. }
            | Self::Map { id, .. }
            | Self::Goal { id, .. }
            | Self::SetCase { id, .. }
            | Self::Correct { id, .. }
            | Self::DecideRule { id, .. }
            | Self::Rules { id }
            | Self::Spaces { id }
            | Self::Undecided { id, .. }
            | Self::Decide { id, .. }
            | Self::Contacts { id, .. }
            | Self::Promise { id, .. }
            | Self::CheckIn { id, .. }
            | Self::Offer { id, .. }
            | Self::Replay { id, .. }
            | Self::ChangeModel { id, .. } => *id,
            Self::Due { .. } => 0,
        }
    }

    /// Name who wrote the words of this request, if it has any.
    #[must_use]
    pub fn from_speaker(mut self, by: Option<Speaker>) -> Self {
        if let Self::Prompt { speaker, .. }
        | Self::Words { speaker, .. }
        | Self::UseSkill {
            text: Some(_),
            speaker,
            ..
        } = &mut self
        {
            *speaker = by.map(Box::new);
        }
        self
    }

    /// Include both the JSON envelope and the final newline in the limit.
    pub fn fits_line(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|line| (line.len() as u64) < MAX_LINE)
    }

    fn valid(&self) -> bool {
        let token = |s: &str| {
            !s.is_empty() && !s.contains(char::is_whitespace) && !s.contains(char::is_control)
        };
        let says = |text: &str, files: &[std::path::PathBuf]| {
            !(text.trim().is_empty() && files.is_empty()) && files.iter().all(|f| f.is_absolute())
        };
        self.id() != 0
            && match self {
                Self::Prompt { text, files, .. } => says(text, files),
                // It never comes over the wire.
                Self::Due { .. } => false,
                Self::Words {
                    run, text, files, ..
                } => token(run) && says(text, files),
                Self::TakeBack { message, .. } => token(message),
                Self::Forget { seq, .. } => *seq != 0,
                Self::ChangeModel {
                    model,
                    effort,
                    provider,
                    ..
                } => {
                    (model.is_some() || (effort.is_some() && provider.is_none()))
                        && [model, effort, provider]
                            .into_iter()
                            .flatten()
                            .all(|word| token(word))
                }
                Self::UseSkill { skill, text, .. } => {
                    token(skill) && text.as_ref().is_none_or(|text| !text.trim().is_empty())
                }
                Self::Goal { action, .. } => action.valid(),
                Self::Map { action, .. } => match action {
                    MapAction::Status | MapAction::Check => true,
                    MapAction::Brief { card } => token(card),
                    MapAction::Record { entry, .. } => !entry.trim().is_empty(),
                },
                Self::Decision {
                    run,
                    permission,
                    allow,
                    refusal_reason,
                    ..
                } => token(run) && token(permission) && (!allow || refusal_reason.is_none()),
                Self::Stop { run, .. } => token(run),
                Self::SetCase {
                    task,
                    case,
                    recipient,
                    ..
                } => {
                    !task.trim().is_empty()
                        && !case.trim().is_empty()
                        && recipient.as_ref().is_none_or(|r| !r.trim().is_empty())
                }
                Self::Correct { seq, change, .. } => *seq != 0 && !change.trim().is_empty(),
                Self::DecideRule {
                    rule, recipient, ..
                } => token(rule) && recipient.as_ref().is_none_or(|r| !r.trim().is_empty()),
                Self::Promise { promise, text, .. } => token(promise) && !text.trim().is_empty(),
                Self::CheckIn { text, activity, .. } => {
                    !text.trim().is_empty()
                        && activity.as_ref().is_none_or(|a| !a.trim().is_empty())
                }
                Self::Offer { path, before, .. } => {
                    !path.trim().is_empty() && !before.trim().is_empty()
                }
                Self::Undecided { seq, text, .. } => match (seq, text) {
                    (None, None) => true,
                    (Some(seq), Some(text)) => *seq != 0 && !text.trim().is_empty(),
                    _ => false,
                },
                Self::Decide { decision, .. } => token(decision),
                Self::Rules { .. }
                | Self::Spaces { .. }
                | Self::SetMode { .. }
                | Self::PersonInput { .. }
                | Self::Skills { .. }
                | Self::Contacts { .. }
                | Self::Status { .. }
                | Self::Debug { .. }
                | Self::Models { .. }
                | Self::History { .. }
                | Self::Shorten { .. }
                | Self::Compact { .. }
                | Self::Close { .. }
                | Self::Replay { .. } => true,
            }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "QuestionReason", rename_all = "snake_case")]
enum QuestionJson {
    Permission,
    Unknown,
    RetryPermission,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Outcome", rename_all = "snake_case")]
enum OutcomeJson {
    Done,
    Failed,
    Blocked,
    Cut,
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Role", rename_all = "snake_case")]
enum RoleJson {
    User,
    Assistant,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibleMessage {
    /// Only user arrivals can be selected for withdrawal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(with = "RoleJson")]
    pub role: Role,
    pub text: String,
}

/// The child session behind a delegated model call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegated {
    /// The child, whose journal the event's `seq` and `run` refer to.
    pub session: String,
    pub parent: String,
}

/// The tokens of this session's own calls so far. Delegated sessions keep their own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tally {
    /// The last `usage` these totals include. Add only later ones.
    pub through: u64,
    /// The size of the conversation as the latest call left it.
    pub context: u64,
    pub plain: u64,
    pub read: u64,
    pub written: u64,
    pub output: u64,
    /// Absent before the first call whose price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
}

/// What the calls cost, or would cost at list prices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    /// Billionths of a US dollar.
    pub nanos: u64,
    /// Some of it is a list price, because the provider named no charge.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
    /// A call of a model without a known price is missing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

impl Tally {
    /// What one call cost, and whether the provider said so.
    fn charge(&mut self, call: Option<(u64, bool)>) {
        let spoken = self.context > 0;
        match call {
            Some((nanos, reported)) => {
                let cost = self.cost.get_or_insert_with(|| Cost {
                    partial: spoken,
                    ..Cost::default()
                });
                cost.nanos = cost.nanos.saturating_add(nanos);
                cost.estimated |= !reported;
            }
            None => {
                if let Some(cost) = &mut self.cost {
                    cost.partial = true;
                }
            }
        }
    }

    /// Add one `usage`. Refused calls and those of delegated sessions change nothing.
    pub fn add(&mut self, event: &Event) {
        let Event::Usage {
            delegated: None,
            seq,
            request,
            rejected: false,
            plain,
            read,
            written,
            output,
            model,
            used,
            cost_usd,
            ..
        } = event
        else {
            return;
        };
        if *seq <= self.through {
            return;
        }
        self.through = *seq;
        let mut call = 0;
        for (total, part) in [
            (&mut self.plain, plain),
            (&mut self.read, read),
            (&mut self.written, written),
            (&mut self.output, output),
        ] {
            let part = part.unwrap_or_default();
            *total = total.saturating_add(part);
            call += part;
        }
        if call > 0 || cost_usd.is_some() {
            let tokens = [plain, read, written, output].map(|part| part.unwrap_or_default());
            let reported = cost_usd.as_deref().and_then(crate::prices::charged);
            let price = reported.map(|nanos| (nanos, true)).or_else(|| {
                // The one that answered counts, even if nobody knows its price.
                let nanos = crate::prices::estimate(used.as_ref().unwrap_or(model), tokens)?;
                Some((nanos, false))
            });
            self.charge(price);
        }
        // A provider that reports nothing says nothing about the size either.
        // Neither does a summary made beside the conversation.
        if call > 0 && *request != psys_types::Receipt::BESIDE {
            self.context = call;
        }
    }
}

/// How a route knows its models.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// The provider or its official client lists them for this account.
    Listed,
    /// Published names. This account may not have every one.
    Known,
    /// There is no list. Only configured names are here.
    Unlisted,
}

/// One model of a route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelView {
    pub id: String,
    /// The tokens the model can hold, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// Effort levels not known to be refused. `default` always works.
    pub efforts: Vec<String>,
}

/// Whether a route can answer, as far as earlier requests and files tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteState {
    #[default]
    Ready,
    /// Every account has reached its limit.
    LimitReached,
    SignInNeeded,
    /// The provider's official client is not installed.
    NoClient,
}

/// The connection that a gateway's address and key describe.
pub const GATEWAY: &str = "gateway";

/// The name of a route's `provider` for a person to read.
#[must_use]
pub fn provider_title(provider: &str) -> &str {
    if provider == GATEWAY {
        return "Model gateway";
    }
    match psys_model::Provider::parse(provider) {
        Some(known) => crate::subscription::title(known),
        None => crate::cloud::title_of(provider).unwrap_or(provider),
    }
}

/// One way to reach models. Only the active one answers this conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoute {
    pub name: String,
    /// Names this route in `change_model`. Absent where the session cannot
    /// move to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Public account labels, where they say more than the name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<String>,
    pub active: bool,
    #[serde(default, skip_serializing_if = "is_ready")]
    pub state: RouteState,
    /// When a reached limit ends, in milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_ms: Option<u64>,
    pub source: ModelSource,
    /// The setting that starts a new session on a route that is not active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
    pub models: Vec<ModelView>,
}

fn is_ready(state: &RouteState) -> bool {
    *state == RouteState::Ready
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Running,
    Idle,
    /// Work is left and the engine will ask again.
    Waiting,
    /// It starts no more work in this process.
    Stopped,
}

/// The latest model call an engine paid for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineCall {
    pub model: String,
    pub step: String,
    pub ended_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

/// Memory extraction, comparison and recall.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoiraiView {
    pub state: EngineState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The model that extracts memories.
    pub model: String,
    /// Steps finished since this process opened.
    pub done: u64,
    /// Finished turns of this session that it has not caught up with yet.
    pub pending: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<EngineCall>,
}

/// Corrections and initiative. A part that is switched off is absent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PieriaView {
    /// Judgments or steps in a row that brought nothing. Absent for a single one, which
    /// is ordinary, and once one succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failures: Option<u32>,
    /// Why the last of them failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The model that judges, or the background model where no judge is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Rules that apply to the current case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<u64>,
    /// Rules that wait for the person's decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<u64>,
    /// Messages that the engine has read since this process opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<u64>,
    /// Standing corrections it took from what the person said, without a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noticed: Option<u64>,
    /// Messages that no judge has read yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiative: Option<ContactPreference>,
    /// The latest call of the judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<EngineCall>,
}

/// The world the agent lives in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClothoView {
    pub state: EngineState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub model: String,
    /// Steps finished since this process opened.
    pub done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<EngineCall>,
    /// The folder that is followed, if one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// How many spaces watch or talk now.
    #[serde(default)]
    pub active: u64,
    /// What one of the spaces found or came to last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Ready {
        version: u32,
        session: String,
        resumed: bool,
    },
    /// What the conversation is called now, only with `rpc --interactive`. The first
    /// words of the person stand in until a background model has worded it. Empty
    /// once the message behind it was withdrawn and no other is left.
    SessionTitle {
        title: String,
    },
    Accepted {
        id: u64,
        run: String,
        message: String,
    },
    /// The next model request carries this message, which arrived during the run.
    Placed {
        seq: u64,
        run: String,
        message: String,
    },
    TakenBack {
        id: u64,
    },
    PrivacyNotice {
        id: u64,
        scope: String,
    },
    ForgetQuestion {
        id: u64,
        matches: Vec<u64>,
        proposed: Option<u64>,
    },
    ForgetCancelled {
        id: u64,
    },
    Forgotten {
        id: u64,
        seq: u64,
        #[serde(default)]
        scope: String,
    },
    Replayed {
        id: u64,
    },
    ModelChanged {
        id: u64,
        #[serde(default)]
        model: String,
        /// Absent while the model decides.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// The subscription that answers now. Absent for a gateway.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// The tokens the model can hold, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<u64>,
    },
    /// The next message starts with a summary of the earlier ones.
    CompactPlanned {
        id: u64,
    },
    Text {
        run: String,
        text: String,
    },
    /// What the model said beside the tools it called. It is no part of the
    /// answer.
    Progress {
        seq: u64,
        run: String,
        text: String,
    },
    ToolStarted {
        seq: u64,
        run: String,
        call: String,
        tool: String,
        /// Its file, command or task in a few words, without credentials.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
        /// This call only looks, by its arguments. Its tool can also act.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        looks: bool,
        /// The tool of an external server that `call_tool` calls here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        called: Option<String>,
        /// For `work_list`, the whole list it proposes, with the evidence. It
        /// stands once the tool ends as done.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        list: Option<Vec<WorkPart>>,
    },
    /// A look at a command that still runs. It is not stored.
    ToolProgress {
        run: String,
        call: String,
        /// The last lines it printed, at most two and short.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lines: Vec<String>,
        /// Whole seconds without output, once that is worth telling.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quiet: Option<u64>,
    },
    ToolEnded {
        seq: u64,
        run: String,
        call: String,
        tool: String,
        #[serde(with = "OutcomeJson")]
        outcome: Outcome,
    },
    /// A command goes on in the background, also after its turn. `TaskEnded`
    /// names it again. It is not stored.
    TaskStarted {
        /// What the model calls it.
        task: String,
    },
    /// A command in the background has ended, also between runs. It is not
    /// stored.
    TaskEnded {
        /// What the model calls it.
        task: String,
        #[serde(with = "OutcomeJson")]
        outcome: Outcome,
    },
    /// The `delegate` call `call` started a worker. It follows `tool_started`.
    ChildStarted {
        seq: u64,
        run: String,
        call: String,
        name: String,
        /// The start of its task, on one line.
        task: String,
        /// Its model, if that is not the conversation's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The worker began to use a tool, or returned to thinking without one.
    ChildActivity {
        run: String,
        call: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    /// The worker is gone. It precedes `tool_ended`.
    ChildEnded {
        seq: u64,
        run: String,
        call: String,
        name: String,
        /// The worker's own session. Several calls can continue the same one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(with = "OutcomeJson")]
        outcome: Outcome,
    },
    Permission {
        seq: u64,
        #[serde(with = "QuestionJson")]
        reason: QuestionReason,
        /// Journal sequence of the act's first proposal, across all revisions.
        proposed: u64,
        run: String,
        act: u64,
        revision: u64,
        permission: String,
        call: String,
        tool: String,
        arguments: String,
        /// Core's judgment, never the model's. Missing means irreversible.
        #[serde(default)]
        reversible: bool,
    },
    PermissionClosed {
        seq: u64,
        run: String,
        act: u64,
        revision: u64,
        permission: String,
    },
    Decision {
        id: u64,
        taken: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal_reason: Option<String>,
    },
    Retrying {
        run: String,
        after_ms: u64,
        reason: String,
    },
    Status {
        id: u64,
        run: Option<String>,
        /// The settings of the next request, in the answer to `status`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Absent while the model decides.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// The subscription that answers now. Absent for a gateway.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// The tokens the model can hold, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tally: Option<Tally>,
    },
    /// The active route comes first. A model of another route with a
    /// `provider` can be chosen too.
    Models {
        id: u64,
        routes: Vec<ModelRoute>,
    },
    /// An engine that does not run here is absent.
    Debug {
        id: u64,
        /// One line about engines that keep failing. Absent while none does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        advisory: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moirai: Option<Box<MoiraiView>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pieria: Option<Box<PieriaView>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cradle: Option<Box<ClothoView>>,
    },
    History {
        id: u64,
        messages: Vec<VisibleMessage>,
        /// The model's list of the work, as it stands now.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        list: Vec<WorkPart>,
    },
    Shortened {
        seq: u64,
        reason: String,
    },
    /// Something in this run deserves a second look. It only tells. The run
    /// goes on or ends as it would have, and it is not stored.
    Advice {
        run: String,
        text: String,
        /// The effort it suggests for messages like the one of this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    StillRunning {
        id: u64,
        run: String,
        calls: Vec<String>,
    },
    Closed {
        id: u64,
    },
    Usage {
        /// Absent for the calls of this session.
        #[serde(flatten)]
        delegated: Option<Box<Delegated>>,
        seq: u64,
        run: String,
        request: u64,
        attempt: u64,
        #[serde(default)]
        rejected: bool,
        model: String,
        used: Option<String>,
        format: String,
        account: Option<String>,
        #[serde(rename = "sent_ms")]
        sent: u64,
        #[serde(rename = "first_ms")]
        first_piece: Option<u64>,
        #[serde(rename = "ended_ms")]
        ended: u64,
        front_length: u64,
        #[serde(rename = "front")]
        fingerprint: String,
        reset: Option<String>,
        plain: Option<u64>,
        read: Option<u64>,
        written: Option<u64>,
        output: Option<u64>,
        miss: Option<String>,
        /// What the provider charged in US dollars, as a decimal number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<String>,
    },
    /// An answer the run gave before it read the message `before`. It precedes
    /// `done`, which carries only the last answer.
    Answered {
        run: String,
        before: String,
        text: String,
    },
    Done {
        seq: u64,
        run: String,
        answer: String,
    },
    Stopped {
        seq: u64,
        run: String,
    },
    Error {
        id: Option<u64>,
        run: Option<String>,
        code: String,
        cause: String,
    },
    /// The mode after a change, or at the opening of a session that plans.
    Mode {
        id: u64,
        mode: WorkMode,
    },
    /// No page or window takes more input from the agent for now.
    PersonInput {
        id: u64,
    },
    Skills {
        id: u64,
        skills: Vec<SkillView>,
        /// How many project folders hold no valid skill.
        skipped: u64,
        /// Those folders, each with the reason.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        left_out: Vec<LeftOut>,
    },
    /// The model has the skill from its next answer on.
    SkillAdded {
        id: u64,
        skill: String,
        /// From the project folder. It may replace a bundled skill.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        project: bool,
    },
    /// The answer to `map`. `ok` is false when the folder has no valid map or
    /// the request was refused. The text says why.
    Map {
        id: u64,
        ok: bool,
        text: String,
    },
    /// The answer to `goal`. `ok` is false when nothing was recorded. The text
    /// says why.
    Goal {
        id: u64,
        ok: bool,
        text: String,
    },
    /// The current case and every correction that still stands.
    Rules {
        id: u64,
        task: String,
        case: String,
        recipient: String,
        rules: Vec<RuleView>,
    },
    Contacts {
        id: u64,
        preference: ContactPreference,
        /// Check-ins still waiting for a suitable moment.
        waiting: u64,
        /// Promises whose reports are not in the room yet.
        promised: u64,
        reports: Vec<ReportView>,
    },
    CheckIn {
        agent: String,
        text: String,
    },
    /// What the product declares, the folder that is followed and what was opened by talking.
    Spaces {
        id: u64,
        spaces: Vec<SpaceView>,
    },
    /// Every open decision of this folder.
    Undecided {
        id: u64,
        decisions: Vec<DecisionView>,
    },
    /// An open decision is due for review. Answer with `decide`.
    DecisionQuestion {
        decision: String,
        text: String,
        options: Vec<String>,
    },
    /// A waiting check-in that will never be sent, and why. The text is absent
    /// if the person has excluded some of it since.
    CheckInDropped {
        agent: String,
        reason: String,
        text: Option<String>,
    },
    /// The agent promised something for a clear time, and it is booked.
    PromiseBooked {
        promise: String,
        agent: String,
        due_ms: u64,
        text: String,
        arrives: Arrives,
    },
    /// Work that the agent promised is due, and a turn for it starts. Its run
    /// follows in `accepted` with the ID 0, because no request asked for it.
    PromiseStarted {
        promise: String,
        agent: String,
        due_ms: u64,
        text: String,
    },
    /// A promised report. Core counts it as delivered once this line is written.
    Report {
        promise: String,
        agent: String,
        due_ms: u64,
        text: String,
        /// Always true. Psyche has no mute of its own, so silence belongs to the
        /// device or the messenger. Older clients still read it.
        notify: bool,
    },
    /// Show it once and discard it. Core keeps no copy.
    Offer {
        id: u64,
        agent: String,
        path: String,
        original: String,
        draft: String,
    },
    /// A check-in or draft that was not presented, and why.
    Held {
        id: u64,
        reason: String,
    },
}

/// Exact text lost and restored by an edit, including an inverse edit.
/// Use the worker's parser on the recorded arguments. Never read the client's
/// working tree or assume an arbitrary write can be undone.
pub fn file_edit_preview(tool: &str, arguments: &str) -> Option<String> {
    use psys_tools::catalog::{Action, parse};
    use serde_json::Value::String as Quoted;
    use std::fmt::Write as _;

    if tool != "edit" {
        return None;
    }
    let Action::Edit { path, edits } = parse(tool, arguments).ok()? else {
        return None;
    };
    let mut preview = format!("File: {}", Quoted(path));
    for edit in edits {
        write!(
            preview,
            "\nLose: {}\nReplace with: {}",
            Quoted(edit.old_text),
            Quoted(edit.new_text)
        )
        .unwrap();
    }
    Some(preview)
}

/// Use the proposal's sequence, even when the question was reissued or revised.
/// A missing proposal cannot be interpreted as a new act.
pub fn permission(
    session: &psys_session_journal::Session<impl psys_session_journal::Store>,
    item: &Item,
) -> io::Result<Event> {
    let Entry::Question {
        why,
        id,
        call_id,
        call,
    } = &item.event
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a question",
        ));
    };
    let proposed = session
        .proposed(item.run, call.act.id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing proposal"))?;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "unavailable permission request");
    let items = session.items().map_err(|_| invalid())?;
    let earlier = &items[..items.partition_point(|i| i.seq < item.seq)];
    let reason = QuestionReason::for_question(earlier, item.run, *why, call);
    Ok(Event::Permission {
        seq: item.seq,
        proposed,
        reason,
        run: item.run.0.to_string(),
        act: call.act.id,
        revision: call.act.rev,
        permission: id.0.to_string(),
        call: call_id.clone(),
        tool: call.tool.clone(),
        arguments: call.args.clone(),
        reversible: crate::hands::reversible(call, reason),
    })
}

/// Project a recorded receipt without recalculating the model's cache verdict.
pub fn usage(item: &Item) -> Option<Event> {
    let Entry::Used(receipt) = &item.event else {
        return None;
    };
    Some(Event::Usage {
        delegated: None,
        seq: item.seq,
        run: item.run.0.to_string(),
        request: receipt.request,
        attempt: receipt.attempt,
        rejected: receipt.rejected,
        model: receipt.model.clone(),
        used: receipt.actual_model.clone(),
        format: receipt.format.name().into(),
        account: receipt.account.clone(),
        sent: receipt.sent_ms,
        first_piece: receipt.first_piece_ms,
        ended: receipt.ended_ms,
        front_length: receipt.front_len as u64,
        fingerprint: base16ct::lower::encode_string(&receipt.front),
        reset: receipt.reset.map(|reason| {
            match reason {
                Reset::Shortened => "shortened",
                Reset::ModelChanged => "model_changed",
                Reset::Withdrawn => "withdrawn",
            }
            .into()
        }),
        plain: receipt.plain,
        read: receipt.read,
        written: receipt.written,
        output: receipt.output,
        miss: receipt.miss_reason.clone(),
        cost_usd: receipt.cost_usd.clone(),
    })
}

impl Event {
    /// For a client that did not ask for an interactive session. One from before
    /// costs were told refuses a line with a field it does not know, and a window
    /// that stays open during an update is such a client.
    #[must_use]
    pub(crate) fn without_cost(mut self) -> Self {
        match &mut self {
            Self::Usage { cost_usd, .. } => *cost_usd = None,
            Self::Status {
                tally: Some(tally), ..
            } => tally.cost = None,
            _ => {}
        }
        self
    }

    pub fn send(&self, output: &mut impl Write) -> io::Result<()> {
        serde_json::to_writer(&mut *output, self).map_err(io::Error::other)?;
        output.write_all(b"\n")?;
        output.flush()
    }
}

/// A rejected line is recoverable. A transport failure ends the stream.
pub fn receive(input: &mut impl BufRead) -> io::Result<Option<Result<Request, Box<Event>>>> {
    let mut line = Vec::new();
    if input.take(MAX_LINE).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    let invalid = |id, cause: &str| {
        Box::new(Event::Error {
            id,
            run: None,
            code: "invalid".into(),
            cause: cause.into(),
        })
    };
    if !line.ends_with(b"\n") {
        input.skip_until(b'\n')?;
        return Ok(Some(Err(invalid(None, "Oversized or incomplete request."))));
    }
    Ok(Some(match serde_json::from_slice::<Request>(&line) {
        Ok(request) if request.valid() => Ok(request),
        Ok(request) => Err(invalid(Some(request.id()), "Invalid request fields.")),
        Err(_) => Err(invalid(None, "Expected a JSON request.")),
    }))
}
