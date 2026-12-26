use crate::{Definition, Invalid};
use psyche_outlets::{
    BoxFuture, Owner,
    model::Instructions,
    outlets::{Cx, Heard, HeardIn, Instructing, Note, OpeningIn, Outlet, Plug, PlugError},
};

/// A product's stable instructions, scoped to one owner across sessions.
pub struct Behavior {
    owner: Owner,
    fixed: String,
}

impl Behavior {
    /// Bind the product's display names to the host's opaque owner identifiers.
    ///
    /// # Errors
    /// Returns the field or tool that prevented compilation.
    pub fn new(owner: Owner, definition: Definition<'_>, tools: &[&str]) -> Result<Self, Invalid> {
        let fixed = definition.compile(tools)?;
        if fixed.chars().count() > Instructing::MAX_CHARS {
            return Err(Invalid::Oversize);
        }
        Ok(Self { owner, fixed })
    }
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
            Ok(Instructions {
                fixed: self.fixed.clone(),
                session: String::new(),
            })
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
