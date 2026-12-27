// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

#[path = "children/files.rs"]
mod files;
#[path = "children/index.rs"]
mod index;
#[cfg(target_os = "linux")]
#[path = "children/shell.rs"]
mod shell;
