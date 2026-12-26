//! Fetching files with the tools that come with Windows.

use std::{os::windows::process::CommandExt, path::Path, process::Command};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// A program from the Windows folder itself, never one found on the PATH.
pub fn tool(name: &str) -> Result<Command> {
    let windows = std::env::var_os("SystemRoot").context("could not find the Windows folder")?;
    let mut command = Command::new(Path::new(&windows).join("System32").join(name));
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

/// Runs a command and returns what it printed.
pub fn run(command: &mut Command, failure: &'static str) -> Result<Vec<u8>> {
    let output = command.output().context(failure)?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        bail!("{failure} ({})", reason.trim());
    }
    Ok(output.stdout)
}

/// Curl, limited to encrypted connections. Part of Windows since 2018.
fn curl(url: &str, seconds: &str) -> Result<Command> {
    let mut command = tool("curl.exe")?;
    command
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "15", "--max-filesize", "100000000"])
        .args(["--max-time", seconds, "--url", url]);
    Ok(command)
}

pub fn to_file(url: &str, path: &Path) -> Result<()> {
    run(curl(url, "300")?.arg("--output").arg(path), "the download failed")?;
    Ok(())
}

pub fn to_memory(url: &str) -> Result<Vec<u8>> {
    run(&mut curl(url, "30")?, "the request failed")
}
