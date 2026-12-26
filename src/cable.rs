//! Installing VB-CABLE, the virtual microphone made by VB-Audio.
//!
//! Its licence does not let us ship it for free, so this fetches the official
//! package from VB-Audio and opens their own installer for the user.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, HWND},
    Security::{Cryptography::*, WinTrust::*},
    Storage::FileSystem::FILE_SHARE_READ,
    System::{
        Registry::{HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW},
        Threading::{CREATE_NO_WINDOW, INFINITE, WaitForSingleObject},
    },
    UI::{
        Input::KeyboardAndMouse::GetActiveWindow,
        Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

pub const WEBSITE: &str = "https://vb-audio.com/Cable/";
pub const LICENSING: &str = "https://vb-audio.com/Services/licensing.htm";
const PACKAGE: &str = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip";
const SETUP: &str = "VBCABLE_Setup_x64.exe";
/// Vincent Burel, who runs VB-Audio, as named in the installer's signature.
const SIGNER: &str = "BUREL VINCENT Entrepreneur individuel";
const SERVICE: &str = r"SYSTEM\CurrentControlSet\Services\VBAudioVACMME";

#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    Downloading,
    /// VB-Audio's installer is open, or Windows is asking for permission.
    Installing,
    Installed,
    /// The installer was closed without installing anything.
    NotInstalled,
    Failed(String),
}

/// A window handle that may be handed to another thread.
#[derive(Clone, Copy)]
pub struct Window(isize);

/// The app's window, when called from its own thread.
pub fn active_window() -> Window {
    // SAFETY: has no preconditions.
    Window(unsafe { GetActiveWindow() } as isize)
}

/// True once the driver is installed, even if it needs a restart to work.
pub fn is_driver_installed() -> bool {
    let mut key = null_mut();
    // SAFETY: the name is null-terminated and the key is closed when opened.
    unsafe {
        let name = wide(SERVICE);
        let result = RegOpenKeyExW(HKEY_LOCAL_MACHINE, name.as_ptr(), 0, KEY_READ, &mut key);
        if result == 0 {
            RegCloseKey(key);
        }
        result == 0
    }
}

/// Runs the whole installation. Blocks until the installer is closed.
pub fn install(data_dir: &Path, window: Window, report: impl Fn(Progress)) {
    report(Progress::Downloading);
    let folder = data_dir.join("vb-cable-setup");
    let result = (|| {
        let setup = fetch(&folder)?;
        // Kept open, so nothing can replace the file between check and start.
        let _guard = verify(&setup)?;
        report(Progress::Installing);
        run_as_admin(&setup, &folder, window)
    })();
    let _ = fs::remove_dir_all(&folder);
    report(match result {
        Ok(()) if is_driver_installed() => Progress::Installed,
        Ok(()) => Progress::NotInstalled,
        Err(e) => Progress::Failed(format!("{e:#}")),
    });
}

/// Downloads and unpacks the package. Returns the path of the installer.
fn fetch(folder: &Path) -> Result<PathBuf> {
    if folder.exists() {
        fs::remove_dir_all(folder).context("could not clear an earlier download")?;
    }
    fs::create_dir_all(folder).context("could not create a folder for the download")?;
    let package = folder.join("package.zip");
    // Both tools have been part of Windows since 2018.
    tool("curl.exe")?
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "15", "--max-time", "180", "--max-filesize", "50000000"])
        .arg("--output")
        .arg(&package)
        .arg(PACKAGE)
        .run("the download failed")?;
    tool("tar.exe")?
        .arg("-xf")
        .arg(&package)
        .arg("-C")
        .arg(folder)
        .run("the download could not be unpacked")?;
    let setup = folder.join(SETUP);
    if !setup.is_file() {
        bail!("the download does not contain the installer");
    }
    Ok(setup)
}

/// A program from the Windows folder itself, never one found on the PATH.
fn tool(name: &str) -> Result<Command> {
    let windows = std::env::var_os("SystemRoot").context("could not find the Windows folder")?;
    let mut command = Command::new(Path::new(&windows).join("System32").join(name));
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

trait Run {
    fn run(&mut self, failure: &'static str) -> Result<()>;
}

impl Run for Command {
    fn run(&mut self, failure: &'static str) -> Result<()> {
        let output = self.output().context(failure)?;
        if !output.status.success() {
            let reason = String::from_utf8_lossy(&output.stderr);
            bail!("{failure} ({})", reason.trim());
        }
        Ok(())
    }
}

/// Checks that the file is unchanged since VB-Audio signed it. While the
/// returned file is open, nobody can modify or replace it.
fn verify(path: &Path) -> Result<File> {
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)?;
    match signer(path, &file).as_deref() {
        Some(SIGNER) => Ok(file),
        _ => bail!("the installer is not signed by VB-Audio, so it was not started"),
    }
}

/// The name in the file's signature, if Windows trusts it.
fn signer(path: &Path, file: &File) -> Option<String> {
    let path = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        hFile: file.as_raw_handle(),
        pgKnownSubject: null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: every pointer refers to a local that outlives the calls, and the
    // state created by the first call is released by the last.
    unsafe {
        let data_ptr = (&raw mut data).cast();
        let trusted = WinVerifyTrust(null_mut(), &mut action, data_ptr) == 0;
        let name = if trusted { signer_name(data.hWVTStateData) } else { None };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast());
        name
    }
}

/// # Safety
/// `state` must come from a successful `WinVerifyTrust` that is not closed yet.
unsafe fn signer_name(state: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        let certificate = WTHelperGetProvCertFromChain(signer, 0);
        if certificate.is_null() {
            return None;
        }
        let mut name = [0u16; 256];
        let length = CertGetNameStringW(
            (*certificate).pCert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            std::ptr::null(),
            name.as_mut_ptr(),
            name.len() as u32,
        );
        // The length includes the terminating null.
        Some(String::from_utf16_lossy(&name[..(length as usize).saturating_sub(1)]))
    }
}

/// Starts the installer, after Windows asks for permission, and waits for it.
fn run_as_admin(setup: &Path, folder: &Path, window: Window) -> Result<()> {
    let (verb, file, directory) = (wide("runas"), wide(setup), wide(folder));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: window.0 as HWND,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpDirectory: directory.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, and the process handle is ours.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 {
            if GetLastError() == ERROR_CANCELLED {
                bail!("Windows needs your permission to install a driver, and it was declined");
            }
            return Err(std::io::Error::last_os_error()).context("could not start the installer");
        }
        if !info.hProcess.is_null() {
            WaitForSingleObject(info.hProcess, INFINITE);
            CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_dir;

    #[test]
    fn rejects_unsigned_files() {
        // The test program itself is unsigned.
        let unsigned = std::env::current_exe().unwrap();
        assert_eq!(signer(&unsigned, &File::open(&unsigned).unwrap()), None);
        assert!(verify(&unsigned).is_err());
    }

    /// Never starts the installer: `cargo test -- --ignored official`
    #[test]
    #[ignore = "downloads VB-CABLE from the internet"]
    fn official_package_is_accepted_and_a_changed_one_is_not() {
        let dir = temp_dir("cable");
        let setup = fetch(&dir.join("setup")).unwrap();
        let guard = verify(&setup).unwrap();
        assert!(fs::write(&setup, "swapped").is_err(), "the checked file must be locked");
        drop(guard);

        let mut bytes = fs::read(&setup).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        fs::write(&setup, bytes).unwrap();
        assert!(verify(&setup).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Trusted by Windows, but not from VB-Audio.
    #[test]
    fn rejects_a_trusted_file_from_someone_else() {
        let Some(root) = std::env::var_os("ProgramFiles(x86)") else { return };
        let edge = Path::new(&root).join(r"Microsoft\Edge\Application\msedge.exe");
        let Ok(file) = File::open(&edge) else { return }; // Edge is not installed
        assert_eq!(signer(&edge, &file).as_deref(), Some("Microsoft Corporation"));
        assert!(verify(&edge).is_err());
    }
}
