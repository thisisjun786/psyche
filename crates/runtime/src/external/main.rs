// SPDX-License-Identifier: AGPL-3.0-only
fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    if let Some(status) = psyche_runtime::external::supervisor_entry() {
        return status;
    }
    std::process::ExitCode::FAILURE
}
