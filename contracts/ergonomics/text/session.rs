use std::pin::Pin;
use std::task::{Context, Poll};

/// A token of the parser, not a credential.
pub struct Token<'a> {
    pub text: &'a str,
}

pub struct Login {
    pub user: String,
    pub password: String,
    secret: Option<String>,
}

impl Login {
    pub fn from_env() -> Option<Self> {
        let token = std::env::var("API_TOKEN").ok()?;
        let password = std::env::var("PASSWORD").unwrap_or_default();
        let secret = Some(token);
        let user = "test".to_owned();
        Some(Self {
            user,
            password,
            secret,
        })
    }

    pub fn has_secret(&self) -> bool {
        self.secret.is_some()
    }
}

pub struct Ready;

impl Future for Ready {
    type Output = &'static str;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        let pin = std::pin::pin!(async { 1234 });
        let _ = pin;
        Poll::Ready("token = next_token(); secret == expected")
    }
}
