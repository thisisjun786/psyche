// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Public pipe format. No outlet, execution or journal types cross this boundary.
pub use psyche_runtime::Reason as QuestionReason;
use psyche_types::{Delivery, Entry, Item, Reset};
pub use psyche_types::{How as Outcome, Role};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read, Write};

const MAX_LINE: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    },
    Words {
        id: u64,
        run: String,
        when: When,
        text: String,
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
    ChangeModel {
        id: u64,
        model: String,
    },
    Close {
        id: u64,
    },
    /// Plan first, or return to ordinary permissions. Only between runs.
    SetMode {
        id: u64,
        mode: WorkMode,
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
    },
    /// Read the folder's design map, or record a decision in it.
    Map {
        id: u64,
        action: MapAction,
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
    /// Show a temporary draft of one edit. Nothing is written or kept.
    Offer {
        id: u64,
        path: String,
        before: String,
        after: String,
    },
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

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillView {
    pub name: String,
    pub about: String,
    /// From the project folder, not from this release.
    pub project: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionKind {
    /// How a kind of work is done. The only kind that can reach others.
    Method,
    Greeting,
    Personal,
    Promise,
    Ambiguous,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleDecision {
    Approve,
    /// Hold a rule that conflicts with another until the person resolves it.
    Suspend,
    Resume,
    Withdraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleState {
    CaseOnly,
    Proposed,
    Approved,
    Conflict,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleView {
    pub rule: String,
    pub task: String,
    pub recipient: String,
    pub kind: CorrectionKind,
    pub change: String,
    /// Separate cases with an original correction that still stands.
    pub cases: u64,
    pub state: RuleState,
    /// Whether it applies to the current case.
    pub applies: bool,
    /// What a judge made of a proposed rule. It approves nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<RuleAdvice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAdvice {
    /// It seems to hold for other cases of the task too.
    Supported,
    /// It seems to contradict another correction. Ask which one applies.
    Conflict,
    /// It seems to fit only the cases it came from.
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionChoice {
    Confirm,
    KeepDeferred,
    Discard,
    /// Keep it open past the year after which an open decision lapses.
    Pin,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionView {
    pub decision: String,
    pub text: String,
    pub review_due_ms: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactPreference {
    #[default]
    Open,
    NotificationsOff,
    Quiet,
    Stopped,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportView {
    pub promise: String,
    pub agent: String,
    pub due_ms: u64,
    pub text: String,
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
            | Self::History { id }
            | Self::Forget { id, .. }
            | Self::Shorten { id, .. }
            | Self::Close { id }
            | Self::SetMode { id, .. }
            | Self::Skills { id }
            | Self::UseSkill { id, .. }
            | Self::Map { id, .. }
            | Self::SetCase { id, .. }
            | Self::Correct { id, .. }
            | Self::DecideRule { id, .. }
            | Self::Rules { id }
            | Self::Undecided { id, .. }
            | Self::Decide { id, .. }
            | Self::Contacts { id, .. }
            | Self::Promise { id, .. }
            | Self::CheckIn { id, .. }
            | Self::Offer { id, .. }
            | Self::Replay { id, .. }
            | Self::ChangeModel { id, .. } => *id,
        }
    }

    /// Include both the JSON envelope and the final newline in the limit.
    pub fn fits_line(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|line| (line.len() as u64) < MAX_LINE)
    }

    fn valid(&self) -> bool {
        let token = |s: &str| {
            !s.is_empty() && !s.contains(char::is_whitespace) && !s.contains(char::is_control)
        };
        self.id() != 0
            && match self {
                Self::Prompt { text, .. } => !text.trim().is_empty(),
                Self::Words { run, text, .. } => token(run) && !text.trim().is_empty(),
                Self::TakeBack { message, .. } => token(message),
                Self::Forget { seq, .. } => *seq != 0,
                Self::ChangeModel { model, .. } => token(model),
                Self::UseSkill { skill, text, .. } => {
                    token(skill) && text.as_ref().is_none_or(|text| !text.trim().is_empty())
                }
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
                | Self::SetMode { .. }
                | Self::Skills { .. }
                | Self::Contacts { .. }
                | Self::Status { .. }
                | Self::History { .. }
                | Self::Shorten { .. }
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

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Ready {
        version: u32,
        session: String,
        resumed: bool,
    },
    Accepted {
        id: u64,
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
    },
    Text {
        run: String,
        text: String,
    },
    ToolStarted {
        seq: u64,
        run: String,
        call: String,
        tool: String,
    },
    ToolEnded {
        seq: u64,
        run: String,
        call: String,
        tool: String,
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
    },
    History {
        id: u64,
        messages: Vec<VisibleMessage>,
    },
    Shortened {
        seq: u64,
        reason: String,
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
    Skills {
        id: u64,
        skills: Vec<SkillView>,
        /// Project folders that hold no valid skill.
        skipped: u64,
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
    /// A promised report, already kept in the room.
    Report {
        promise: String,
        agent: String,
        due_ms: u64,
        text: String,
        /// False while the person has notifications off or quiet hours.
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
    use psyche_tools::catalog::{Action, parse};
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
    session: &psyche_record::Session<impl psyche_record::Store>,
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
    let caller = session.caller_bytes().map_err(|_| invalid())?;
    if psyche_record::copies_private_context(earlier, caller, call_id, call) {
        return Err(invalid());
    }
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
    })
}

impl Event {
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
