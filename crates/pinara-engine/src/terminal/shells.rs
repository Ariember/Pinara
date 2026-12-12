//! Host shell discovery for the integrated terminal (aligned with Winc `shells.rs`).
//!
//! Runs off the UI thread to scan `PATH`, well-known Windows system paths, Git for Windows
//! registry entries, MSYS2 installations, and WSL distributions (via registry without spawning
//! `wsl.exe`).

use std::path::{Path, PathBuf};

use pinara_core::{ShellChoice, build_windows_shells, quote_shell_word};

/// Async wrapper that detects installed shells on a blocking worker thread.
pub async fn detect_installed_shells_async() -> Vec<ShellChoice> {
    tokio::task::spawn_blocking(detect_installed_shells)
        .await
        .unwrap_or_default()
}

/// Detects shells installed on the local machine in priority order (PowerShell first on Windows).
#[cfg(windows)]
pub fn detect_installed_shells() -> Vec<ShellChoice> {
    let path_os = std::env::var_os("PATH").unwrap_or_default();
    let path_dirs: Vec<PathBuf> = std::env::split_paths(&path_os).collect();
    let path_strings: Vec<String> = path_dirs
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect();

    let in_path = |exe: &str| path_dirs.iter().any(|dir| dir.join(exe).is_file());
    let var = |key: &str| std::env::var(key).ok();
    let exists = |p: &str| Path::new(p).is_file();

    let has_pwsh = in_path("pwsh.exe") || find_pwsh_fallback(&var, &exists).is_some();
    let has_powershell =
        in_path("powershell.exe") || find_windows_powershell_fallback(&var, &exists).is_some();
    let has_cmd = in_path("cmd.exe") || find_cmd_fallback(&var, &exists).is_some();

    let git_bash = detect_git_bash(&path_strings, &var, git_for_windows_installs(), &exists);
    let msys2 = detect_msys2_shells(&var, &exists);
    let wsl_distros = read_wsl_distributions();

    build_windows_shells(
        has_pwsh,
        has_powershell,
        has_cmd,
        git_bash.as_deref(),
        msys2,
        &wsl_distros,
    )
}

#[cfg(not(windows))]
pub fn detect_installed_shells() -> Vec<ShellChoice> {
    let mut shells = Vec::new();
    for (name, path) in [
        ("zsh", "/bin/zsh"),
        ("bash", "/bin/bash"),
        ("fish", "/usr/bin/fish"),
        ("sh", "/bin/sh"),
    ] {
        if Path::new(path).is_file() {
            shells.push(ShellChoice::new(name, path));
        }
    }
    shells
}

/// Resolves a shell executable name (e.g. `powershell.exe`, `pwsh.exe`, `cmd.exe`) to a full path
/// when available in `PATH` or well-known Windows system locations.
pub fn resolve_shell_executable(program: &str) -> String {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return trimmed.to_string();
    }
    let as_path = Path::new(trimmed);
    if as_path.is_absolute() && as_path.is_file() {
        return trimmed.to_string();
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(trimmed);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
            #[cfg(windows)]
            if as_path.extension().is_none() {
                let candidate_exe = dir.join(format!("{trimmed}.exe"));
                if candidate_exe.is_file() {
                    return candidate_exe.to_string_lossy().into_owned();
                }
            }
        }
    }

    #[cfg(windows)]
    {
        let var = |key: &str| std::env::var(key).ok();
        let exists = |p: &str| Path::new(p).is_file();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "pwsh" || lower == "pwsh.exe" {
            if let Some(found) = find_pwsh_fallback(&var, &exists) {
                return found;
            }
        } else if lower == "powershell" || lower == "powershell.exe" {
            if let Some(found) = find_windows_powershell_fallback(&var, &exists) {
                return found;
            }
        } else if (lower == "cmd" || lower == "cmd.exe")
            && let Some(found) = find_cmd_fallback(&var, &exists)
        {
            return found;
        }
    }

    trimmed.to_string()
}

#[cfg(windows)]
fn find_pwsh_fallback(
    var: &impl Fn(&str) -> Option<String>,
    exists: &impl Fn(&str) -> bool,
) -> Option<String> {
    let candidates = [
        var("ProgramW6432").map(|b| format!(r"{b}\PowerShell\7\pwsh.exe")),
        var("ProgramFiles").map(|b| format!(r"{b}\PowerShell\7\pwsh.exe")),
        var("ProgramFiles").map(|b| format!(r"{b}\PowerShell\7-preview\pwsh.exe")),
        var("LocalAppData").map(|b| format!(r"{b}\Microsoft\WindowsApps\pwsh.exe")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|candidate| exists(candidate))
}

#[cfg(windows)]
fn find_windows_powershell_fallback(
    var: &impl Fn(&str) -> Option<String>,
    exists: &impl Fn(&str) -> bool,
) -> Option<String> {
    let root = var("SystemRoot").unwrap_or_else(|| r"C:\Windows".to_string());
    let candidate = format!(
        r"{}\System32\WindowsPowerShell\v1.0\powershell.exe",
        root.trim_end_matches('\\')
    );
    exists(&candidate).then_some(candidate)
}

#[cfg(windows)]
fn find_cmd_fallback(
    var: &impl Fn(&str) -> Option<String>,
    exists: &impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(comspec) = var("ComSpec")
        && exists(&comspec)
    {
        return Some(comspec);
    }
    let root = var("SystemRoot").unwrap_or_else(|| r"C:\Windows".to_string());
    let candidate = format!(r"{}\System32\cmd.exe", root.trim_end_matches('\\'));
    exists(&candidate).then_some(candidate)
}

#[cfg(windows)]
const GIT_DIRS: [(&str, &str); 5] = [
    ("ProgramW6432", "Git"),
    ("ProgramFiles", "Git"),
    ("ProgramFiles(x86)", "Git"),
    ("LocalAppData", r"Programs\Git"),
    ("UserProfile", r"scoop\apps\git\current"),
];

#[cfg(windows)]
fn detect_git_bash(
    path_dirs: &[String],
    var: &impl Fn(&str) -> Option<String>,
    registry_installs: Vec<String>,
    exists: &impl Fn(&str) -> bool,
) -> Option<String> {
    let on_path = path_dirs.iter().filter_map(|dir| {
        let dir = dir.trim_end_matches('\\');
        let (parent, name) = dir.rsplit_once('\\')?;
        let has_git = name.eq_ignore_ascii_case("cmd") && exists(&format!(r"{dir}\git.exe"));
        has_git.then(|| parent.to_owned())
    });
    let defaults = GIT_DIRS
        .into_iter()
        .filter_map(|(key, rel)| Some(format!(r"{}\{rel}", var(key)?.trim_end_matches('\\'))));
    on_path
        .chain(registry_installs)
        .chain(defaults)
        .map(|root| format!(r"{root}\bin\bash.exe"))
        .find(|bash| exists(bash))
}

#[cfg(windows)]
const MSYS2_DIRS: [(&str, &str); 3] = [
    ("SystemDrive", "msys64"),
    ("SystemDrive", r"tools\msys64"),
    ("UserProfile", r"scoop\apps\msys2\current"),
];

#[cfg(windows)]
const MSYS2_SHELLS: [(&str, &str); 3] = [
    ("MSYS2", "bash"),
    ("MSYS2 zsh", "zsh"),
    ("MSYS2 fish", "fish"),
];

#[cfg(windows)]
fn detect_msys2_shells(
    var: &impl Fn(&str) -> Option<String>,
    exists: &impl Fn(&str) -> bool,
) -> Vec<ShellChoice> {
    let Some(root) = MSYS2_DIRS
        .into_iter()
        .filter_map(|(key, rel)| Some(format!(r"{}\{rel}", var(key)?.trim_end_matches('\\'))))
        .find(|root| exists(&format!(r"{root}\usr\bin\env.exe")))
    else {
        return Vec::new();
    };
    let env_exe = quote_shell_word(&format!(r"{root}\usr\bin\env.exe"));
    MSYS2_SHELLS
        .into_iter()
        .filter(|(_, prog)| exists(&format!(r"{root}\usr\bin\{prog}.exe")))
        .map(|(name, prog)| {
            ShellChoice::new(
                name,
                format!("{env_exe} MSYSTEM=UCRT64 CHERE_INVOKING=1 /usr/bin/{prog} --login -i"),
            )
        })
        .collect()
}

#[cfg(windows)]
fn wide_null(text: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn git_for_windows_installs() -> Vec<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_SZ,
        RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };

    let read_reg_string =
        |root: HKEY, key: &str, name: &str, view: REG_ROUTINE_FLAGS| -> Option<String> {
            let key_w = wide_null(key);
            let name_w = wide_null(name);
            let mut buf = vec![0u16; 4096];
            let mut bytes = (buf.len() * 2) as u32;
            let status = unsafe {
                RegGetValueW(
                    root,
                    key_w.as_ptr(),
                    name_w.as_ptr(),
                    RRF_RT_REG_SZ | view,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if status != ERROR_SUCCESS {
                return None;
            }
            let len = (bytes as usize / 2).saturating_sub(1);
            let value = String::from_utf16(&buf[..len]).ok()?;
            let trimmed = value.trim_end_matches('\\');
            (!trimmed.is_empty() && Path::new(&value).is_absolute()).then(|| trimmed.to_string())
        };

    let mut results = Vec::new();
    for (root, view) in [
        (HKEY_CURRENT_USER, 0),
        (HKEY_LOCAL_MACHINE, RRF_SUBKEY_WOW6464KEY),
        (HKEY_LOCAL_MACHINE, RRF_SUBKEY_WOW6432KEY),
    ] {
        if let Some(dir) = read_reg_string(root, r"Software\GitForWindows", "InstallPath", view)
            && !results
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&dir))
        {
            results.push(dir);
        }
    }
    results
}

/// Reads installed WSL distributions from the current user's Lxss registry key without invoking
/// `wsl.exe` (which can pop up an install prompt when WSL is not installed).
#[cfg(windows)]
fn read_wsl_distributions() -> Vec<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
        RegOpenKeyExW,
    };

    const KEY_NAME_LEN: usize = 256;
    const VAL_LEN: usize = 256;

    let lxss = wide_null(r"Software\Microsoft\Windows\CurrentVersion\Lxss");
    let value_name = wide_null("DistributionName");
    let default_name = wide_null("DefaultDistribution");
    let mut key: HKEY = std::ptr::null_mut();

    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, lxss.as_ptr(), 0, KEY_READ, &mut key) }
        != ERROR_SUCCESS
    {
        return Vec::new();
    }

    let read_val = |subkey: *const u16, val: &[u16]| -> Option<String> {
        let mut buf = [0u16; VAL_LEN];
        let mut bytes = (VAL_LEN * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                key,
                subkey,
                val.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = (bytes as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..len]))
    };

    let default_guid = read_val(std::ptr::null(), &default_name);
    let mut distros = Vec::new();

    for index in 0.. {
        let mut sub_name = [0u16; KEY_NAME_LEN];
        let mut sub_len = KEY_NAME_LEN as u32;
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                sub_name.as_mut_ptr(),
                &mut sub_len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            break;
        }
        let Some(distro) = read_val(sub_name.as_ptr(), &value_name) else {
            continue;
        };
        if distro.starts_with("docker-desktop") {
            continue;
        }
        let guid = String::from_utf16_lossy(&sub_name[..sub_len as usize]);
        if default_guid.as_deref() == Some(guid.as_str()) {
            distros.insert(0, distro);
        } else {
            distros.push(distro);
        }
    }

    unsafe { RegCloseKey(key) };
    distros
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn detect_installed_shells_finds_powershell_and_cmd_on_windows() {
        let shells = detect_installed_shells();
        assert!(
            shells
                .iter()
                .any(|s| s.command.eq_ignore_ascii_case("powershell.exe")
                    || s.command.eq_ignore_ascii_case("pwsh.exe")),
            "expected PowerShell in detected shells, got {shells:?}"
        );
        assert!(
            shells
                .iter()
                .any(|s| s.command.eq_ignore_ascii_case("cmd.exe")),
            "expected cmd.exe in detected shells, got {shells:?}"
        );
    }
}
