// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Act, Done, ElementId, Error, Lease, Look, Surface, Target};
use psys_outlets::BoxFuture;
use std::{fmt, ops::Range};

/// What a sign-in form asks for.
#[derive(Clone, Eq, PartialEq)]
pub struct Credential {
    pub account: String,
    pub secret: String,
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Credential({})", self.account)
    }
}

/// The vault of the product. Psyche asks it and keeps nothing.
pub trait CredentialSource: Send + Sync {
    /// What is kept for `place`: the address of a page, or the identifier of
    /// an app. This may wait for the person. `None` when nothing is kept.
    fn credential<'a>(&'a self, place: &'a str)
    -> BoxFuture<'a, Result<Option<Credential>, Error>>;
}

/// The fields of a sign-in form. An agent can name them itself, or
/// [`find`](Self::find) takes them from a look.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignInForm {
    /// Missing where a page asks for the account first and the secret later, or
    /// has filled it in and locked it.
    pub account: Option<ElementId>,
    pub secret: ElementId,
    /// Without it the form is sent with Enter.
    pub send: Option<ElementId>,
}

impl SignInForm {
    /// Takes the only secret field, which has the state `protected`, the text
    /// field right before it, and the first button after it that can be pressed.
    /// All of them are in the same window, dialog or page. A text field that is
    /// locked keeps its account, and only the secret is filled in.
    /// A form with two secret fields sets a new password and is no sign-in.
    ///
    /// Buttons beside the field, such as one that shows the password, can come
    /// first. Name `send` yourself where that matters.
    #[must_use]
    pub fn find(look: &Look) -> Option<Self> {
        let has = |at: usize, state: &str| look.elements[at].states.iter().any(|s| s == state);
        let mut secrets = (0..look.elements.len()).filter(|at| has(*at, "protected"));
        let (secret, None) = (secrets.next()?, secrets.next()) else {
            return None;
        };
        let role = |at: &usize, roles: &[&str]| roles.contains(&&*look.elements[*at].role);
        let id = |at: usize| look.elements[at].id.clone();
        let form = around(look, secret);
        Some(Self {
            account: (form.start..secret)
                .rev()
                .find(|at| role(at, &["textbox", "combobox", "searchbox"]))
                // A locked one already names the account. The field before it is for something else.
                .filter(|at| !has(*at, "disabled") && !has(*at, "readonly"))
                .map(id),
            secret: id(secret),
            send: (secret + 1..form.end)
                .find(|at| role(at, &["button"]) && !has(*at, "disabled"))
                .map(id),
        })
    }

    /// Fills in what `vault` keeps for `place` and sends the form. The secret
    /// goes from the vault to the screen, and no agent or model reads it.
    ///
    /// # Errors
    /// [`Error::Refused`] when nothing is kept. Otherwise the error of the vault
    /// or of the act that failed.
    pub async fn sign_in(
        &self,
        screen: &dyn Surface,
        lease: &Lease,
        vault: &dyn CredentialSource,
        place: &str,
    ) -> Result<Done, Error> {
        let kept = vault.credential(place).await?;
        let kept = kept.ok_or_else(|| Error::Refused(format!("no sign-in is kept for {place}")))?;
        let fill = |into: &ElementId, text: String| Act::Type {
            text,
            into: Some(into.clone()),
            replace: true,
        };
        let send = self.send.as_ref().map_or_else(
            || Act::Press {
                key: "Enter".into(),
                with: Vec::new(),
            },
            |send| Act::Click {
                at: Target::Element(send.clone()),
                button: crate::Button::Left,
                count: 1,
            },
        );
        let account = self.account.as_ref();
        let account = account.map(|into| fill(into, kept.account));
        let acts = account
            .into_iter()
            .chain([fill(&self.secret, kept.secret), send]);
        let mut done = Done::default();
        for (nth, act) in acts.enumerate() {
            done = screen.act(lease, &act).await.map_err(|error| match error {
                // The fields before this one are filled in already.
                Error::Yielded { why, begun } => Error::Yielded {
                    why,
                    begun: begun || nth > 0,
                },
                error => error,
            })?;
        }
        Ok(done)
    }
}

/// The elements of the innermost window, dialog or page around this one.
fn around(look: &Look, at: usize) -> Range<usize> {
    const HOLDERS: [&str; 6] = [
        "window",
        "dialog",
        "alertdialog",
        "document",
        "RootWebArea",
        "Iframe",
    ];
    let mut depth = look.elements[at].depth;
    for start in (0..at).rev() {
        let element = &look.elements[start];
        if element.depth >= depth {
            continue;
        }
        depth = element.depth;
        if HOLDERS.contains(&&*element.role) {
            let after = look.elements[at..].iter();
            let inside = after.take_while(|next| next.depth > depth).count();
            return start..at + inside;
        }
    }
    0..look.elements.len()
}
