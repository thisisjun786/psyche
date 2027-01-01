// SPDX-License-Identifier: AGPL-3.0-only
//! The options and names of a command that has its own help.
use crate::{cli::Exit, program::Failure};

pub const USAGE: &str = "unknown or incomplete command; add --help to see them all";

pub fn usage(cause: impl Into<String>) -> Failure {
    Failure::new(Exit::Usage, cause)
}

/// Options and names of one command line. Each command takes what it knows and
/// refuses the rest.
pub struct Words {
    options: Vec<(String, Option<String>)>,
    pub names: Vec<String>,
    pub program: Vec<String>,
}

impl Words {
    pub fn parse(args: &[String], flags: &[&str]) -> Result<Self, Failure> {
        let mut words = Self {
            options: Vec::new(),
            names: Vec::new(),
            program: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                words.program = args.cloned().collect();
                break;
            }
            if !arg.starts_with("--") {
                words.names.push(arg.clone());
            } else if flags.contains(&arg.as_str()) {
                words.options.push((arg.clone(), None));
            } else {
                let value = args.next().filter(|value| !value.starts_with("--"));
                let value = value.ok_or_else(|| usage(format!("{arg} needs a value")))?;
                words.options.push((arg.clone(), Some(value.clone())));
            }
        }
        Ok(words)
    }

    pub fn flag(&mut self, name: &str) -> bool {
        let before = self.options.len();
        self.options.retain(|(option, _)| option != name);
        self.options.len() < before
    }

    pub fn all(&mut self, name: &str) -> Vec<String> {
        let (found, rest) = std::mem::take(&mut self.options)
            .into_iter()
            .partition::<Vec<_>, _>(|(option, _)| option == name);
        self.options = rest;
        found.into_iter().filter_map(|(_, value)| value).collect()
    }

    pub fn one(&mut self, name: &str) -> Result<Option<String>, Failure> {
        let mut values = self.all(name);
        if values.len() > 1 {
            return Err(usage(format!("give {name} once")));
        }
        Ok(values.pop())
    }

    pub fn number(&mut self, name: &str, usual: u64) -> Result<u64, Failure> {
        self.up_to(100_000, name, usual)
    }

    pub fn up_to(&mut self, most: u64, name: &str, usual: u64) -> Result<u64, Failure> {
        Ok(self.within(most, name)?.unwrap_or(usual))
    }

    /// A limit that holds only if somebody sets it.
    pub fn cap(&mut self, name: &str) -> Result<Option<u64>, Failure> {
        self.within(u64::MAX, name)
    }

    fn within(&mut self, most: u64, name: &str) -> Result<Option<u64>, Failure> {
        let Some(value) = self.one(name)? else {
            return Ok(None);
        };
        let number = value.parse().ok().filter(|n| (1..=most).contains(n));
        let number = number.ok_or_else(|| usage(format!("{name} needs a positive number")))?;
        Ok(Some(number))
    }

    /// Nothing may be left over.
    pub fn done(self) -> Result<(), Failure> {
        match (self.options.first(), self.names.is_empty()) {
            (Some((option, _)), _) => Err(usage(format!("unexpected {option}"))),
            (None, true) if self.program.is_empty() => Ok(()),
            _ => Err(usage(USAGE)),
        }
    }

    pub fn name(&mut self) -> Result<String, Failure> {
        if self.names.is_empty() {
            return Err(usage(USAGE));
        }
        Ok(self.names.remove(0))
    }
}
