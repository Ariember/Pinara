//! The Windows installer and portable distribution share the same release ZIP.
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pinara_core::{ProcessRequest, TaskId};
use semver::Version;
use serde::Deserialize;

use crate::process::{CancelToken, ProcessRunner};

const REPO: &str = env!("CARGO_PKG_REPOSITORY");
const TARGET: &str = "x86_64-pc-windows-msvc";
const MAX_ZIP_BYTES: u64 = 256 * 1024 * 1024;

// The installer owns this file. ZIP updates never replace it or the shortcuts.
pub fn installed_by_setup() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.with_file_name("Uninstall-Pinara.exe").is_file())
}

#[derive(Debug, PartialEq)]
pub enum Update {
    NoRelease,
    Current,
    Available(Package),
    Installed(String),
}

#[derive(Debug, PartialEq)]
pub struct Package {
    version: Version,
    name: String,
    digest: String,
}

impl Package {
    pub fn version(&self) -> String {
        self.version.to_string()
    }
}

#[derive(Debug, PartialEq)]
pub enum UpdateError {
    Check,
    MissingPackage,
    NotPortable,
    Download,
    Verify,
    Install,
    Rollback,
    Cancelled,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

fn select_release(current: &Version, bytes: &[u8]) -> Result<Update, UpdateError> {
    let releases: Vec<Release> = serde_json::from_slice(bytes).map_err(|_| UpdateError::Check)?;
    let latest = releases
        .into_iter()
        .filter_map(|release| {
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            if release.draft
                || (current.pre.is_empty() && (release.prerelease || !version.pre.is_empty()))
            {
                return None;
            }
            Some((version, release.assets))
        })
        .max_by(|(a, _), (b, _)| a.cmp_precedence(b));
    let Some((version, assets)) = latest else {
        return Ok(Update::NoRelease);
    };
    if !version.cmp_precedence(current).is_gt() {
        return Ok(Update::Current);
    }

    // Construct download URLs ourselves. Only accept the exact clean CI package name.
    let prefix = format!("pinara-{version}-");
    let mut packages = assets.into_iter().filter_map(|asset| {
        let name = asset.name.strip_suffix(".zip")?;
        let commit = name
            .strip_prefix(&prefix)?
            .strip_suffix("-windows-x64-portable")?;
        let digest = asset.digest.as_ref()?.strip_prefix("sha256:")?;
        if !hex(commit, 12) || !hex(digest, 64) || !(1..=MAX_ZIP_BYTES).contains(&asset.size) {
            return None;
        }
        Some(Package {
            version: version.clone(),
            name: name.into(),
            digest: digest.into(),
        })
    });
    match (packages.next(), packages.next()) {
        (Some(package), None) => Ok(Update::Available(package)),
        _ => Err(UpdateError::MissingPackage),
    }
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn system_dir() -> Result<PathBuf, UpdateError> {
    if !cfg!(all(windows, target_arch = "x86_64", target_env = "msvc")) {
        return Err(UpdateError::NotPortable);
    }
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32"))
        .ok_or(UpdateError::Check)
}

async fn run(
    request: ProcessRequest,
    cancel: &CancelToken,
    failure: UpdateError,
) -> Result<Vec<u8>, UpdateError> {
    let result = ProcessRunner::new()
        .run(request, cancel.clone(), None)
        .await;
    if cancel.is_cancelled() {
        return Err(UpdateError::Cancelled);
    }
    if !result.is_success() || result.stdout_truncated {
        tracing::warn!("Pinara update {failure:?}: {:?}", result.status);
        return Err(failure);
    }
    Ok(result.stdout)
}

fn curl(system: &Path, dir: &Path, url: &str) -> ProcessRequest {
    let mut request = ProcessRequest::new(TaskId(0), system.join("curl.exe"), dir).args([
        "--disable",
        "--fail",
        "--silent",
        "--location",
        "--proto",
        "=https",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "10",
        "--user-agent",
        concat!("Pinara/", env!("CARGO_PKG_VERSION")),
        url,
    ]);
    crate::network::proxy().configure_process(&mut request);
    request
}

pub async fn check(cancel: &CancelToken) -> Result<Update, UpdateError> {
    let system = system_dir()?;
    let repo = REPO
        .strip_prefix("https://github.com/")
        .ok_or(UpdateError::Check)?;
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=100");
    let request = curl(&system, &system, &url).timeout(Some(Duration::from_secs(20)));
    let bytes = run(request, cancel, UpdateError::Check).await?;
    select_release(
        &Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo version"),
        &bytes,
    )
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    target: String,
    package_name: String,
    git_dirty: bool,
}

fn portable(root: &Path, version: &str, name: Option<&str>) -> bool {
    let Ok(bytes) = fs::read(root.join("VERSION.json")) else {
        return false;
    };
    let Ok(meta) = serde_json::from_slice::<Manifest>(&bytes) else {
        return false;
    };
    !meta.git_dirty
        && meta.version == version
        && meta.target == TARGET
        && name.is_none_or(|n| meta.package_name == n)
        && FILES.iter().all(|file| root.join(file).is_file())
        && package_directories_match(root).unwrap_or(false)
}

// These two directories move as units. Refuse a mixed installation, e.g. a
// project saved under source/. Never use paths from SHA256SUMS for filesystem I/O.
fn package_directories_match(root: &Path) -> std::io::Result<bool> {
    let sums = fs::read_to_string(root.join("SHA256SUMS.txt"))?;
    let mut listed: std::collections::HashSet<_> = sums
        .lines()
        .filter_map(|line| line.split_once(" *"))
        .filter(|(hash, path)| {
            hex(hash, 64) && DIRS.iter().any(|dir| path.starts_with(&format!("{dir}/")))
        })
        .map(|(_, path)| Path::new(path))
        .collect();
    let mut pending: Vec<_> = DIRS.iter().map(PathBuf::from).collect();
    while let Some(dir) = pending.pop() {
        let path = root.join(&dir);
        if !listed.iter().any(|entry| entry.starts_with(&dir)) || !path.symlink_metadata()?.is_dir()
        {
            return Ok(false);
        }
        for child in fs::read_dir(path)? {
            let child = child?;
            let relative = dir.join(child.file_name());
            let kind = child.file_type()?;
            if kind.is_dir() {
                pending.push(relative);
            } else if !kind.is_file() || !listed.remove(relative.as_path()) {
                return Ok(false);
            }
        }
    }
    Ok(listed.is_empty())
}

const FILES: &[&str] = &[
    "LICENSE",
    "THIRD_PARTY_NOTICES.md",
    "PORTABLE_NOTES.md",
    "SHA256SUMS.txt",
    "VERSION.json",
    "pinara.exe",
];
const DIRS: &[&str] = &["licenses", "source"];

// Move the executable last. Once this short commit starts, finish or roll back even
// if the window closes. Never enumerate or replace unrelated files in the app directory.
fn replace(root: &Path, staged: &Path, current: &str) -> Result<(), UpdateError> {
    let backup = root.join(format!(".pinara-backup-{current}"));
    fs::create_dir(&backup).map_err(|_| UpdateError::Install)?;
    let mut moved = Vec::new();
    for item in DIRS.iter().chain(FILES) {
        let live = root.join(item);
        for (from, to) in [(live.clone(), backup.join(item)), (staged.join(item), live)] {
            if let Err(err) = fs::rename(&from, &to) {
                tracing::warn!("Pinara update failed to move {item}: {err}");
                let mut failed = false;
                for (src, dst) in moved.into_iter().rev() {
                    failed |= fs::rename(dst, src).is_err();
                }
                if failed {
                    return Err(UpdateError::Rollback);
                }
                let _ = fs::remove_dir(backup);
                return Err(UpdateError::Install);
            }
            moved.push((from, to));
        }
    }
    Ok(())
}

pub async fn install(package: Package, cancel: &CancelToken) -> Result<Update, UpdateError> {
    let system = system_dir()?;
    let exe = std::env::current_exe().map_err(|_| UpdateError::NotPortable)?;
    let root = exe.parent().ok_or(UpdateError::NotPortable)?;
    let current = env!("CARGO_PKG_VERSION");
    if exe.file_name() != Some("pinara.exe".as_ref()) || !portable(root, current, None) {
        return Err(UpdateError::NotPortable);
    }
    let temp = tempfile::Builder::new()
        .prefix(".pinara-update-")
        .tempdir_in(root)
        .map_err(|_| UpdateError::Install)?;
    let url = format!(
        "{REPO}/releases/download/v{}/{}.zip",
        package.version, package.name
    );
    let mut download = curl(&system, temp.path(), &url).timeout(Some(Duration::from_secs(180)));
    download.args.extend([
        "--max-filesize".into(),
        MAX_ZIP_BYTES.to_string().into(),
        "--output".into(),
        "update.zip".into(),
    ]);
    run(download, cancel, UpdateError::Download).await?;

    let mut extract = ProcessRequest::new(
        TaskId(0),
        system.join("WindowsPowerShell/v1.0/powershell.exe"),
        temp.path(),
    )
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        include_str!("update/extract.ps1"),
    ])
    .timeout(Some(Duration::from_secs(90)));
    extract
        .environment_overrides
        .insert("PINARA_SHA256".into(), package.digest.into());
    run(extract, cancel, UpdateError::Verify).await?;

    let staged = temp.path().join("unpacked").join(&package.name);
    let version = package.version.to_string();
    if !portable(&staged, &version, Some(&package.name)) {
        return Err(UpdateError::Verify);
    }
    if cancel.is_cancelled() {
        return Err(UpdateError::Cancelled);
    }
    if !portable(root, current, None) {
        return Err(UpdateError::NotPortable);
    }
    replace(root, &staged, current)?;
    Ok(Update::Installed(version))
}

#[cfg(test)]
mod tests;
