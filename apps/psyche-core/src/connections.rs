// SPDX-License-Identifier: AGPL-3.0-only
//! What the person connected beside the conversations: accounts to read, a device to record, a
//! mail account to send from, a browser and the desktop. All of it stands in one optional file. Without the
//! file nothing here opens, runs or connects.
use crate::{cli::Exit, program::Failure};
use psys_channel_mail as mail;
use psys_connector_runner::Connector;
use psys_ingest::Account;
use psys_model::keychain::Entry;
use serde::Deserialize;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Names the file in place of `connections.json` in `PSYCHE_HOME`.
const SETTING: &str = "PSYCHE_CONNECTIONS";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Connections {
    pub ingest: Option<Ingest>,
    pub capture: Option<Capture>,
    pub mail: Option<Mail>,
    pub browser: Option<Browser>,
    pub desktop: Option<Desktop>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ingest {
    pub accounts: Vec<Source>,
    /// Whether the memory also learns from the messages.
    #[serde(default = "yes")]
    pub learn: bool,
}

/// An account that is read, from a folder of mail or by a program of the person.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    /// The kind of source, such as `discord`. A folder of mail is `maildir`.
    pub connector: Option<String>,
    pub account: String,
    pub maildir: Option<PathBuf>,
    pub program: Option<Program>,
    /// Rooms of which nothing is kept.
    #[serde(default)]
    pub leave_out: Vec<String>,
    #[serde(default = "minutes")]
    pub every_seconds: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {
    /// The name of this device in the store.
    #[serde(default = "device")]
    pub device: String,
    /// Records this device. Without it only the browser of the agent is kept.
    pub program: Option<Program>,
    #[serde(default = "minute")]
    pub every_seconds: u64,
    /// Whether what the agent saw in its browser is kept as well.
    #[serde(default = "yes")]
    pub browser: bool,
    /// Whether what the agent saw of the windows of this computer is kept as well.
    #[serde(default = "yes")]
    pub desktop: bool,
    /// Whether the memory also learns from it.
    #[serde(default = "yes")]
    pub learn: bool,
}

/// A connector program, as `psys-connector-runner` runs it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Program {
    pub path: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    /// Names of the variables that it sees. It sees no others.
    #[serde(default)]
    pub pass_env: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mail {
    pub from: String,
    pub smtp: Server,
    /// The Sent folder, over IMAP.
    pub sent: Option<Sent>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sent {
    pub server: Server,
    pub name: Option<String>,
    #[serde(default = "yes")]
    pub copy: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Server {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub security: Security,
    pub user: Option<String>,
    /// The entry of the system keychain that `psyche key set` made.
    pub password_key: Option<String>,
    /// Or the variable that holds the password.
    pub password_env: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Security {
    #[default]
    Tls,
    StartTls,
    Plain,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Browser {
    pub program: Option<PathBuf>,
    /// The folder that keeps the sign-ins. `browser` in `PSYCHE_HOME` if left out.
    pub profile: Option<PathBuf>,
    pub window: bool,
    pub args: Vec<String>,
    /// A browser that already runs, instead of one of its own.
    pub connect: Option<String>,
}

/// The app that may see and operate the windows of this computer. Psyche ships none.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Desktop {
    /// Started for the conversation. It speaks on its standard input and output.
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    /// Or where one that already runs listens, with permissions of its own.
    pub socket: Option<PathBuf>,
}

const fn yes() -> bool {
    true
}

const fn minute() -> u64 {
    60
}

const fn minutes() -> u64 {
    300
}

fn device() -> String {
    "computer".into()
}

fn config(cause: impl Into<String>) -> Failure {
    Failure::new(Exit::Config, cause)
}

impl Connections {
    /// # Errors
    /// The file that the setting names is missing, or a file cannot be understood.
    pub fn load() -> Result<Self, Failure> {
        let named = env::var_os(SETTING).filter(|path| !path.is_empty());
        let required = named.is_some();
        let file = match named {
            Some(path) => PathBuf::from(path),
            None => match crate::config::home() {
                Ok(home) => home.join("connections.json"),
                Err(_) => return Ok(Self::default()),
            },
        };
        match fs::read_to_string(&file) {
            Ok(text) => Self::read(&text, &file),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !required => Ok(Self::default()),
            Err(error) => Err(config(format!("{}: {error}", file.display()))),
        }
    }

    fn read(text: &str, file: &Path) -> Result<Self, Failure> {
        let wrong = |cause: String| config(format!("{}: {cause}", file.display()));
        let all: Self = serde_json::from_str(text).map_err(|error| wrong(error.to_string()))?;
        for source in all.ingest.iter().flat_map(|ingest| &ingest.accounts) {
            source.check().map_err(|cause| wrong(cause.into()))?;
        }
        let desktop = all.desktop.as_ref();
        desktop.map_or(Ok(()), |one| {
            one.check().map_err(|cause| wrong(cause.into()))
        })?;
        let recorder = all.capture.as_ref().and_then(|one| one.program.as_ref());
        recorder.map(Program::connector).transpose()?;
        Ok(all)
    }

    /// Whether a store of originals is asked for.
    pub const fn keeps(&self) -> bool {
        self.ingest.is_some() || self.capture.is_some()
    }
}

impl Desktop {
    fn check(&self) -> Result<(), &'static str> {
        match (&self.program, &self.socket) {
            (Some(path), None) | (None, Some(path)) if path.is_absolute() => Ok(()),
            (Some(_), None) | (None, Some(_)) => Err("name the desktop app by its full path"),
            _ => Err("desktop needs either a program or a socket"),
        }
    }

    /// # Errors
    /// The app does not start, nobody listens, or it speaks another version.
    pub async fn open(&self) -> Result<psys_surface_desktop::Desktop, psys_surface::Error> {
        use psys_surface_desktop::Desktop;
        match (&self.program, &self.socket) {
            (Some(program), _) => {
                let mut command = tokio::process::Command::new(program);
                command.args(&self.args);
                Desktop::launch(command).await
            }
            (None, Some(socket)) => {
                let stream = tokio::net::UnixStream::connect(socket).await;
                let stream = stream.map_err(|error| {
                    psys_surface::Error::Refused(format!(
                        "the desktop app does not answer: {error}"
                    ))
                })?;
                let (from, to) = stream.into_split();
                Desktop::over(from, to).await
            }
            (None, None) => Err(psys_surface::Error::Closed),
        }
    }
}

impl Source {
    fn check(&self) -> Result<(), &'static str> {
        match (&self.maildir, &self.program, &self.connector) {
            (Some(folder), None, _) if folder.is_absolute() => Ok(()),
            (Some(_), None, _) => Err("name a maildir by its full path"),
            (None, Some(program), Some(_)) => match program.path.is_absolute() {
                true => Ok(()),
                false => Err("name a program by its full path"),
            },
            (None, Some(_), None) => Err("name the connector of a program, such as discord"),
            _ => Err("an account needs either a maildir or a program"),
        }
    }

    pub fn account(&self) -> Account {
        let connector = self.connector.clone();
        Account {
            connector: connector.unwrap_or_else(|| "maildir".into()),
            id: self.account.clone(),
        }
    }

    pub fn every(&self) -> Duration {
        Duration::from_secs(self.every_seconds.max(1))
    }
}

impl Capture {
    pub fn every(&self) -> Duration {
        Duration::from_secs(self.every_seconds.max(1))
    }
}

impl Program {
    pub fn connector(&self) -> Result<Connector, Failure> {
        let connector = Connector::new(&self.path).map_err(|error| config(error.to_string()))?;
        Ok(connector.args(&self.args).pass_env(&self.pass_env))
    }
}

impl Server {
    fn open(&self) -> Result<mail::Server, Failure> {
        let password = match (&self.password_key, &self.password_env) {
            (Some(name), None) => {
                let key = Entry::parse(name).and_then(|entry| entry.key());
                Some(key.map_err(|error| config(format!("mail password {name}: {error}")))?)
            }
            (None, Some(name)) => {
                let value = env::var(name).ok().filter(|value| !value.is_empty());
                Some(value.ok_or_else(|| config(format!("{name} holds no mail password")))?)
            }
            (None, None) => None,
            (Some(_), Some(_)) => return Err(config("give one password_key or password_env")),
        };
        let login = match (&self.user, password) {
            (Some(user), Some(password)) => Some(mail::Login {
                user: user.clone(),
                password,
            }),
            (None, None) => None,
            _ => return Err(config("a mail server needs both a user and a password")),
        };
        Ok(mail::Server {
            host: self.host.clone(),
            port: self.port,
            security: match self.security {
                Security::Tls => mail::Security::Tls,
                Security::StartTls => mail::Security::StartTls,
                Security::Plain => mail::Security::Plain,
            },
            login,
        })
    }
}

impl Mail {
    /// # Errors
    /// A password is missing or an address is none.
    pub fn open(&self, name: &str) -> Result<mail::Mail, Failure> {
        let sent = self.sent.as_ref().map(|sent| {
            Ok::<_, Failure>(mail::SentFolder {
                server: sent.server.open()?,
                name: sent.name.clone(),
                copy: sent.copy,
            })
        });
        let settings = mail::Settings {
            name: name.into(),
            from: self.from.clone(),
            smtp: self.smtp.open()?,
            sent: sent.transpose()?,
        };
        mail::Mail::new(settings).map_err(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Connections, String> {
        Connections::read(text, Path::new("c.json")).map_err(|Failure(_, cause)| cause)
    }

    #[test]
    fn nothing_is_on_by_itself_and_each_part_stands_alone() {
        assert!(!read("{}").unwrap().keeps());
        let only = read(r#"{"browser":{}}"#).unwrap();
        assert!(!only.keeps() && only.browser.is_some() && only.mail.is_none());
        let all = read(
            r#"{"ingest":{"accounts":[
                {"account":"ann@x","maildir":"/mail"},
                {"connector":"discord","account":"ann","program":{"path":"/bin/d"},"leave_out":["spam"]}]},
              "capture":{}}"#,
        )
        .unwrap();
        let accounts = all.ingest.unwrap().accounts;
        assert_eq!(accounts[0].account().connector, "maildir");
        assert_eq!(accounts[1].account().connector, "discord");
        assert!(all.capture.unwrap().learn);
    }

    #[test]
    fn a_setting_that_cannot_work_is_named() {
        for (text, cause) in [
            (r#"{"inbox":{}}"#, "unknown field"),
            (
                r#"{"ingest":{"accounts":[{"account":"a"}]}}"#,
                "either a maildir or a program",
            ),
            (
                r#"{"ingest":{"accounts":[{"account":"a","maildir":"mail"}]}}"#,
                "full path",
            ),
            (
                r#"{"ingest":{"accounts":[{"account":"a","program":{"path":"/p"}}]}}"#,
                "name the connector",
            ),
            (
                r#"{"ingest":{"accounts":[{"account":"a","connector":"d","program":{"path":"p"}}]}}"#,
                "full path",
            ),
        ] {
            let error = read(text).unwrap_err();
            assert!(error.contains(cause), "{error}");
        }
    }

    #[test]
    fn a_password_never_stands_in_the_file() {
        let smtp = r#"{"host":"h","port":25,"user":"u"}"#;
        let all = read(&format!(
            r#"{{"mail":{{"from":"a@x.example","smtp":{smtp}}}}}"#
        ))
        .unwrap();
        let Err(Failure(_, cause)) = all.mail.unwrap().open("mail") else {
            panic!("a user needs a password")
        };
        assert!(cause.contains("password"), "{cause}");
        let smtp = r#"{"host":"h","port":25,"password":"x"}"#;
        assert!(read(&format!(r#"{{"mail":{{"from":"a","smtp":{smtp}}}}}"#)).is_err());
    }
}
