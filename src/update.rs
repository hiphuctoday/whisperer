//! Finding, checking and starting new versions from GitHub Releases.

use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    ptr::null,
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use windows_sys::Win32::{
    Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash},
    Storage::FileSystem::FILE_SHARE_READ,
};

use crate::download;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES: &str = "https://github.com/hiphuctoday/whisperer/releases/latest";
const LATEST: &str = "https://api.github.com/repos/hiphuctoday/whisperer/releases/latest";
const DOWNLOADS: &str = "https://github.com/hiphuctoday/whisperer/releases/download/";

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Unknown,
    Checking,
    UpToDate,
    /// Not shown as an alarm, since being offline is no problem.
    CheckFailed(String),
    Available(Update),
    Downloading(Update),
    /// The installer is running and waits for the app to close.
    Closing,
    Failed(Update, String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

pub fn check() -> State {
    let found = download::to_memory(LATEST).and_then(|json| newer(&json, CURRENT));
    match found {
        Ok(Some(update)) => State::Available(update),
        Ok(None) => State::UpToDate,
        Err(e) => State::CheckFailed(format!("{e:#}")),
    }
}

/// Reads GitHub's answer. Returns the release if it is newer than `current`.
fn newer(json: &[u8], current: &str) -> Result<Option<Update>> {
    let release: Release = serde_json::from_slice(json).context("unexpected answer from GitHub")?;
    let version = release.tag_name.trim_start_matches('v');
    let latest = parse(version).context("the latest release has an unknown version")?;
    if latest <= parse(current).context("this app has an unknown version")? {
        return Ok(None);
    }
    let name = format!("Whisperer-Setup-{version}.exe");
    let asset = release.assets.into_iter().find(|a| a.name == name);
    let asset = asset.context("the latest release has no installer yet")?;
    if !asset.browser_download_url.starts_with(DOWNLOADS) {
        bail!("the installer is in an unexpected place");
    }
    let sha256 = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:"));
    let sha256 = sha256.context("the installer has no checksum")?.to_lowercase();
    Ok(Some(Update { version: version.into(), url: asset.browser_download_url, sha256 }))
}

fn parse(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
    parts?.try_into().ok()
}

/// False for a copy that was built or moved by hand. The installer would
/// update the installed copy instead of that one.
pub fn is_installed() -> bool {
    let program = std::env::current_exe().ok();
    program.is_some_and(|program| program.with_file_name("unins000.exe").is_file())
}

fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("update")
}

/// Removes the installer of an earlier update.
pub fn clean_up(data_dir: &Path) {
    let _ = fs::remove_dir_all(folder(data_dir));
}

/// Downloads the installer and starts it. The app has to close afterwards;
/// the installer then replaces it and opens the new version.
pub fn start(update: &Update, data_dir: &Path) -> Result<()> {
    let setup = fetch(update, &folder(data_dir))?;
    // Kept open, so nothing can replace the file between check and start.
    let _guard = verify(&setup, &update.sha256)?;
    Command::new(&setup)
        .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CURRENTUSER", "/RELAUNCH=1"])
        .spawn()
        .context("could not start the installer")?;
    Ok(())
}

fn fetch(update: &Update, folder: &Path) -> Result<PathBuf> {
    fs::create_dir_all(folder).context("could not create a folder for the download")?;
    let setup = folder.join("Whisperer-Setup.exe");
    download::to_file(&update.url, &setup)?;
    Ok(setup)
}

/// While the returned file is open, nobody can modify or replace it.
fn verify(path: &Path, sha256: &str) -> Result<File> {
    let mut file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if hash(&bytes)? != sha256 {
        bail!("the download is damaged, so it was not started");
    }
    Ok(file)
}

fn hash(bytes: &[u8]) -> Result<String> {
    let mut digest = [0u8; 32];
    let length = bytes.len().try_into().context("the file is too large")?;
    // SAFETY: both buffers are valid for the lengths given, and no key is used.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            bytes.as_ptr(),
            length,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status != 0 {
        bail!("Windows could not compute the checksum");
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_dir;

    fn answer(tag: &str, name: &str, url: &str, digest: &str) -> Vec<u8> {
        format!(
            r#"{{"tag_name":"{tag}","body":"x","assets":[
                {{"name":"other.txt","browser_download_url":"https://example.com","digest":null}},
                {{"name":"{name}","browser_download_url":"{url}","digest":{digest}}}]}}"#
        )
        .into_bytes()
    }

    #[test]
    fn finds_only_newer_versions() {
        let url = format!("{DOWNLOADS}v0.10.0/Whisperer-Setup-0.10.0.exe");
        let json = answer("v0.10.0", "Whisperer-Setup-0.10.0.exe", &url, r#""sha256:AB""#);
        let update = newer(&json, "0.9.3").unwrap().unwrap();
        assert_eq!((update.version.as_str(), update.sha256.as_str()), ("0.10.0", "ab"));
        assert_eq!(newer(&json, "0.10.0").unwrap(), None);
        assert_eq!(newer(&json, "1.0.0").unwrap(), None);
    }

    #[test]
    fn refuses_releases_it_cannot_trust() {
        let name = "Whisperer-Setup-2.0.0.exe";
        let url = format!("{DOWNLOADS}v2.0.0/{name}");
        let sum = r#""sha256:ab""#;
        for json in [
            answer("v2.0.0", name, "https://example.com/setup.exe", sum),
            answer("v2.0.0", name, &url, "null"),
            answer("v2.0.0", "unrelated.exe", &url, sum),
            answer("nightly", name, &url, sum),
            b"<html>".to_vec(),
        ] {
            assert!(newer(&json, "1.0.0").is_err());
        }
    }

    #[test]
    fn checksum_must_match() {
        let dir = temp_dir("checksum");
        let path = dir.join("file");
        fs::write(&path, "abc").unwrap();
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let guard = verify(&path, sum).unwrap();
        assert!(fs::write(&path, "abd").is_err(), "the checked file must be locked");
        drop(guard);
        fs::write(&path, "abd").unwrap();
        assert!(verify(&path, sum).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Never starts the installer.
    #[test]
    #[ignore = "downloads the latest release from the internet"]
    fn latest_release_can_be_downloaded() {
        let dir = temp_dir("update");
        let update = newer(&download::to_memory(LATEST).unwrap(), "0.0.1").unwrap().unwrap();
        let setup = fetch(&update, &dir).unwrap();
        verify(&setup, &update.sha256).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
