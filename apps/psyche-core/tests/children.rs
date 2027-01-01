// SPDX-License-Identifier: AGPL-3.0-only
mod support;

#[path = "children/files.rs"]
mod files;
#[path = "children/index.rs"]
mod index;
#[path = "children/resume.rs"]
mod resume;
#[path = "children/routes.rs"]
mod routes;
#[cfg(target_os = "linux")]
#[path = "children/shell.rs"]
mod shell;
