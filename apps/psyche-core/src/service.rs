// SPDX-License-Identifier: AGPL-3.0-only
//! Starts and stops the database and says when it and the core are ready.
use psys::{
    cli::Exit,
    database::{self, Database, MANAGED},
    product,
    program::Failure,
};
use psys_ledger_pg::PostgresSeat;
use std::io::{self, Write};

pub const COMMANDS: [&str; 4] = ["start", "stop", "status", "migrate"];

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Failed, error.to_string())
}

fn say(line: &str) -> Result<(), Failure> {
    // A person or a script may act on the line, so it must not wait in a buffer.
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    Ok(out.flush()?)
}

pub fn setting() -> Result<String, Failure> {
    let text = match database::chosen()? {
        Some(text) => text,
        None if database::files_asked()? => {
            let cause = "PSYCHE_SEAT_STORAGE=file keeps everything in files, so there is no database. Unset it to use one";
            return Err(Failure::new(Exit::Config, cause));
        }
        None => return Err(database::missing()?),
    };
    text.into_string()
        .map_err(|_| Failure::new(Exit::Config, database::INVALID))
}

pub fn execute(args: &[String]) -> Result<Exit, Failure> {
    let [command] = args else {
        return Err(Failure::new(Exit::Usage, "unexpected extra argument"));
    };
    if command == "status" && database::chosen()?.is_none() && !database::bound()? {
        say("no database: conversations and memory stay in files")?;
        if !database::files_asked()? {
            say("Psyche works as it is, and nothing has to be started.")?;
            say(&format!("To use PostgreSQL, {}", database::WAYS))?;
        }
        return Ok(Exit::Success);
    }
    let setting = setting()?;
    let managed = setting == MANAGED;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    match command.as_str() {
        "stop" if managed => {
            let stopped = database::server()?.stop().map_err(failed)?;
            say(if stopped {
                "database stopped"
            } else {
                "database was not running"
            })?;
        }
        "stop" => say("external database left running")?,
        "status" if managed => {
            let server = database::server()?;
            if !server.installed() {
                return Err(database::missing()?);
            }
            if !server.ready().map_err(failed)? {
                say("database stopped")?;
                return Ok(Exit::Failed);
            }
            say("database ready")?;
        }
        "status" => {
            runtime.block_on(reach(&setting))?;
            say("external database ready")?;
        }
        "start" => {
            if managed {
                database::server()?
                    .start()
                    .map_err(|error| database::unavailable(&error))?;
                say("database ready")?;
            } else {
                runtime.block_on(reach(&setting))?;
                say("external database ready")?;
            }
            runtime.block_on(migrate(&setting))?;
            say("core ready")?;
        }
        _ => {
            runtime.block_on(migrate(&setting))?;
            say("core ready")?;
        }
    }
    Ok(Exit::Success)
}

async fn reach(setting: &str) -> Result<(), Failure> {
    let database = Database::open(setting).await?;
    crate::maintenance::connect(Database::config(database.address())?)
        .await
        .map(drop)
        .map_err(failed)
}

async fn migrate(setting: &str) -> Result<(), Failure> {
    let database = Database::open(setting).await?;
    let config = Database::config(database.address())?;
    PostgresSeat::migrate(config.clone())
        .await
        .map_err(|error| failed(error.0))?;
    let mut db = crate::maintenance::connect(config).await.map_err(failed)?;
    product::migrate(&mut db).await
}
