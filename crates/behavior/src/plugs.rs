use crate::{Conduct, Definition, Invalid};
use psyche_outlets::{
    BoxFuture, Owner,
    model::{Instructions, Tool},
    outlets::{Cx, Heard, HeardIn, Instructing, Note, OpeningIn, Outlet, Plug, PlugError},
};

/// A product's stable instructions for one owner, optionally bound to a single session.
pub struct Behavior {
    owner: Owner,
    session_name: Option<String>,
    instructions: Instructions,
}

impl Behavior {
    /// Use the same fixed instructions for every session of this owner.
    ///
    /// # Errors
    /// Returns the field or tool that prevented compilation.
    pub fn new(owner: Owner, definition: Definition<'_>, tools: &[&str]) -> Result<Self, Invalid> {
        Self::with_specialist(owner, definition, tools, "")
    }

    /// Freeze a host-selected specialist procedure with the owner's instructions.
    ///
    /// # Errors
    /// Rejects invalid definitions, unavailable tools or oversized instructions.
    pub fn with_specialist(
        owner: Owner,
        definition: Definition<'_>,
        tools: &[&str],
        specialist: &str,
    ) -> Result<Self, Invalid> {
        Self::with_conduct(owner, definition, Conduct::Work, tools, specialist)
    }

    /// The same, with the common rules the product's agent asks for.
    ///
    /// # Errors
    /// Rejects invalid definitions, unavailable tools or oversized instructions.
    pub fn with_conduct(
        owner: Owner,
        definition: Definition<'_>,
        conduct: Conduct,
        tools: &[&str],
        specialist: &str,
    ) -> Result<Self, Invalid> {
        Ok(Self {
            owner,
            session_name: None,
            instructions: freeze(definition, conduct, tools, specialist, "")?,
        })
    }

    /// Bind the compiled role and the exact `instructions` text to this owner
    /// and session. Denials apply to the host's inventory before checking
    /// required tools. The remaining tools are sorted by name. The host
    /// still decides permissions.
    ///
    /// # Errors
    /// An invalid definition, unavailable tool or oversized combined answer
    /// leaves the inventory unchanged.
    pub fn for_session(
        owner: Owner,
        session: &str,
        definition: Definition<'_>,
        tools: &mut Vec<Tool>,
        denied: &[&str],
        instructions: &str,
    ) -> Result<Self, Invalid> {
        let allowed = |tool: &Tool| !denied.contains(&tool.name.as_str());
        let names: Vec<_> = tools
            .iter()
            .filter(|tool| allowed(tool))
            .map(|tool| tool.name.as_str())
            .collect();
        let instructions = freeze(definition, Conduct::Work, &names, "", instructions)?;
        tools.retain(allowed);
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            owner,
            session_name: Some(session.to_owned()),
            instructions,
        })
    }
}

fn freeze(
    definition: Definition<'_>,
    conduct: Conduct,
    tools: &[&str],
    specialist: &str,
    session: &str,
) -> Result<Instructions, Invalid> {
    let fixed = definition.compile_as(conduct, tools, specialist)?;
    let mut combined = fixed.chars().chain(session.chars());
    if combined.nth(Instructing::MAX_CHARS).is_some() {
        return Err(Invalid::Oversize);
    }
    Ok(Instructions {
        fixed,
        session: session.to_owned(),
    })
}

fn check(owner: &Owner, actual: &Owner, cx: &Cx) -> Result<(), PlugError> {
    if owner != actual {
        return Err(PlugError("select the definition for this owner".into()));
    }
    if cx.cancel.is_cancelled() {
        return Err(PlugError("cancelled".into()));
    }
    if cx.now >= cx.deadline {
        return Err(PlugError("deadline reached".into()));
    }
    Ok(())
}

impl Plug<Instructing> for Behavior {
    fn name(&self) -> &'static str {
        "behavior"
    }

    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async move {
            check(&self.owner, &input.owner, cx)?;
            if let Some(session) = &self.session_name
                && session != &input.session
            {
                return Err(PlugError("select the definition for this session".into()));
            }
            Ok(self.instructions.clone())
        })
    }
}

/// Product notes for new words only. The host records each answer after those words.
pub struct Context<F> {
    owner: Owner,
    notes: F,
}

impl<F> Context<F>
where
    F: Fn(&HeardIn, &Cx) -> Result<Vec<Note>, PlugError> + Send + Sync,
{
    /// Supply a fast snapshot function for the current date, news or mood.
    pub fn new(owner: Owner, notes: F) -> Self {
        Self { owner, notes }
    }
}

impl<F> Plug<Heard> for Context<F>
where
    F: Fn(&HeardIn, &Cx) -> Result<Vec<Note>, PlugError> + Send + Sync,
{
    fn name(&self) -> &'static str {
        "behavior.context"
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            check(&self.owner, &input.owner, cx)?;
            let notes = (self.notes)(input, cx)?;
            check(&self.owner, &input.owner, cx)?;
            let mut remaining = Heard::MAX_CHARS;
            for note in &notes {
                remaining = remaining
                    .checked_sub(note.text.chars().take(remaining + 1).count())
                    .ok_or_else(|| {
                        PlugError(format!("shorten notes to {} characters", Heard::MAX_CHARS))
                    })?;
            }
            Ok(notes)
        })
    }
}
