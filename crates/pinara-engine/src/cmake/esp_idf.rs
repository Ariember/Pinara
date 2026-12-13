use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{collections::BTreeMap, sync::Arc};

mod installations;
pub use installations::{EspIdfInstallations, EspIdfProbe};

use pinara_core::{
    BuildArtifact, CmakeConfigurePreset, CmakePresetCatalog, CmakePresetConditionStatus,
    CmakePresetOrigin, EspFlasherArgsSpec, FilePathKey, ProcessRequest, TaskId, WorkspaceEpoch,
    WorkspaceId, parse_esp_flasher_args_json, sha256_hex, strip_windows_verbatim_prefix,
};

/// The IDF export script selects a matching SDK and Python virtual environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EspIdf {
    python: PathBuf,
    script: PathBuf,
    pub label: String,
    installation_id: Option<String>,
    pub environment: Arc<BTreeMap<String, String>>,
}

impl EspIdf {
    pub fn new(
        python: PathBuf,
        script: PathBuf,
        label: impl Into<String>,
        installation_id: Option<String>,
        environment: Arc<BTreeMap<String, String>>,
    ) -> Self {
        Self {
            python,
            script,
            label: label.into(),
            installation_id,
            environment,
        }
    }

    pub fn from_environment() -> Option<Self> {
        let sdk = PathBuf::from(std::env::var_os("IDF_PATH")?);
        let env = PathBuf::from(std::env::var_os("IDF_PYTHON_ENV_PATH")?);
        if !sdk.is_absolute() || !env.is_absolute() {
            return None;
        }
        Some(Self {
            python: env.join(if cfg!(windows) {
                "Scripts/python.exe"
            } else {
                "bin/python"
            }),
            script: sdk.join("tools/idf.py"),
            label: std::env::var("ESP_IDF_VERSION")
                .map(|v| format!("ESP-IDF {v}"))
                .unwrap_or_else(|_| "ESP-IDF".into()),
            installation_id: None,
            environment: Default::default(),
        })
    }

    pub fn python(&self) -> &Path {
        &self.python
    }

    pub fn script(&self) -> &Path {
        &self.script
    }

    pub fn installation_id(&self) -> Option<&str> {
        self.installation_id.as_deref()
    }

    pub fn build_dir(&self, root: &Path) -> PathBuf {
        let dir = root.join("build");
        match &self.installation_id {
            Some(id) => dir.join(format!("pinara-{id}")),
            None => dir,
        }
    }

    pub fn apply_environment(&self, request: &mut pinara_core::ProcessRequest) {
        request
            .environment_overrides
            .extend(self.environment.iter().map(|(k, v)| (k.into(), v.into())));
    }

    pub fn args(&self, build_dir: &Path, actions: &[&str]) -> Vec<OsString> {
        let mut args = vec![
            self.script.clone().into_os_string(),
            "-B".into(),
            build_dir.into(),
        ];
        args.extend(actions.iter().map(OsString::from));
        args
    }
}

/// Match compiler paths against the activated SDK or idf_tools.py's local installation.
/// A compiler name in a workspace database alone must never authorize execution.
pub(crate) fn editor_query_drivers<'a>(
    sdk: Option<&EspIdf>,
    compilers: impl Iterator<Item = &'a Path>,
) -> Vec<PathBuf> {
    let env = |key: &str| {
        sdk.and_then(|s| s.environment.get(key).map(OsString::from))
            .or_else(|| std::env::var_os(key))
    };
    let tools = env("IDF_TOOLS_PATH")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".espressif")))
        .map(|root| root.join("tools"));
    let mut bins = Vec::new();
    if sdk.is_some()
        && let Some(path) = env("PATH")
    {
        bins.extend(std::env::split_paths(&path).filter(|p| p.is_absolute()));
    }
    let mut drivers = Vec::new();
    for (family, targets) in [
        (
            "xtensa-esp-elf",
            &[
                "xtensa-esp",
                "xtensa-esp32",
                "xtensa-esp32s2",
                "xtensa-esp32s3",
            ][..],
        ),
        ("riscv32-esp-elf", &["riscv32-esp"][..]),
    ] {
        if let Some(root) = &tools
            && let Ok(versions) = std::fs::read_dir(root.join(family))
        {
            bins.extend(
                versions
                    .flatten()
                    .map(|v| v.path().join(family).join("bin")),
            );
        }
        for bin in bins
            .iter()
            .filter(|p| p.ends_with(Path::new(family).join("bin")))
        {
            for target in targets {
                for compiler in ["gcc", "g++"] {
                    let path = bin.join(format!(
                        "{target}-elf-{compiler}{}",
                        std::env::consts::EXE_SUFFIX
                    ));
                    if pinara_core::validate_query_driver_path(&path).is_ok() {
                        drivers.push(path);
                    }
                }
            }
        }
    }
    let used: std::collections::HashSet<_> = compilers.collect();
    drivers.sort();
    drivers.dedup();
    drivers.retain(|path| used.contains(path.as_path()) && path.is_file());
    drivers
}

pub(crate) async fn detect(source: &Path) -> bool {
    let Ok(cmake) = tokio::fs::read_to_string(source.join("CMakeLists.txt")).await else {
        return false;
    };
    // Recognize the standard top-level import, including a multiline argument.
    // Match a command at the start of a line so a message mentioning IDF is ignored.
    let lines: Vec<_> = cmake
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .collect();
    lines.iter().enumerate().any(|(index, line)| {
        let Some(command) = line.get(..7) else {
            return false;
        };
        if !command.eq_ignore_ascii_case("include") {
            return false;
        }
        let Some(arg) = line[7..].trim_start().strip_prefix('(') else {
            return false;
        };
        let mut argument = String::new();
        for part in std::iter::once(arg).chain(lines[index + 1..].iter().copied()) {
            if let Some((end, _)) = part.split_once(')') {
                argument.push_str(end.trim());
                return matches!(
                    argument.as_str(),
                    "$ENV{IDF_PATH}/tools/cmake/project.cmake"
                        | "\"$ENV{IDF_PATH}/tools/cmake/project.cmake\""
                );
            }
            argument.push_str(part.trim());
        }
        false
    })
}

/// IDF owns the default build directory. Represent it in the existing File API
/// workflow without creating a CMakePresets.json in the user's project.
pub(super) fn catalog(source: &Path, sdk: Option<&EspIdf>) -> CmakePresetCatalog {
    let mut catalog = CmakePresetCatalog::empty(source);
    catalog.configure_presets.push(CmakeConfigurePreset {
        name: "ESP-IDF".into(),
        display_name: None,
        description: None,
        hidden: false,
        origin: CmakePresetOrigin::EspIdf,
        source_file: source.join("CMakeLists.txt"),
        inherits_chain: Vec::new(),
        generator: None,
        binary_dir_raw: None,
        binary_dir: Some(sdk.map_or_else(|| source.join("build"), |sdk| sdk.build_dir(source))),
        toolchain_file_raw: None,
        toolchain_file: None,
        cache_variables: Default::default(),
        environment: Default::default(),
        condition_status: CmakePresetConditionStatus::AlwaysEnabled,
        issues: Vec::new(),
    });
    catalog
}

/// Single verified binary image entry in an [`EspFlashManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EspFlashFileEntry {
    pub offset: String,
    pub relative_path: PathBuf,
    pub build_file_path: PathBuf,
    pub snapshot_file_path: PathBuf,
    pub byte_len: u64,
    pub sha256: String,
}

/// Pinned, SHA-256-verified ESP-IDF flash manifest bound to a single top-bar workflow build run (`W2-01` / Item 5).
///
/// Binds the exact `EspIdf` SDK, `build_dir`, verified ELF `BuildArtifact`, `flasher_args.json`
/// (and optional `flash_args`), and every flash partition image so flashing consumes the verified
/// build output via `esptool` directly without invoking `idf.py flash` (which could re-run Ninja).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EspFlashManifest {
    pub sdk: EspIdf,
    pub build_dir: PathBuf,
    pub artifact_id: String,
    pub elf_sha256: String,
    pub flasher_args_path: PathBuf,
    pub flasher_args_sha256: String,
    pub flash_args_path: Option<PathBuf>,
    pub flash_args_sha256: Option<String>,
    pub spec: EspFlasherArgsSpec,
    pub snapshot_dir: PathBuf,
    pub entries: Vec<EspFlashFileEntry>,
}

impl EspFlashManifest {
    pub async fn capture(
        sdk: EspIdf,
        build_dir: PathBuf,
        artifact: &BuildArtifact,
        snapshot_root: &Path,
    ) -> Result<Self, String> {
        let clean_build = strip_windows_verbatim_prefix(&build_dir);
        let clean_art_build = strip_windows_verbatim_prefix(&artifact.build_directory);
        if FilePathKey::from_path(&clean_build) != FilePathKey::from_path(&clean_art_build) {
            return Err(pinara_core::tr!(
                "engine.cmake.esp_directory_mismatch",
                actual = clean_art_build.display(),
                expected = clean_build.display()
            ));
        }

        let proj_desc_path = clean_build.join("project_description.json");
        if let Ok(desc_bytes) = tokio::fs::read(&proj_desc_path).await
            && let Ok(desc_json) = serde_json::from_slice::<serde_json::Value>(&desc_bytes)
            && let Some(app_elf) = desc_json.get("app_elf").and_then(|v| v.as_str())
            && !app_elf.trim().is_empty()
        {
            let expected_elf = clean_build.join(app_elf);
            let clean_orig_elf = strip_windows_verbatim_prefix(&artifact.original_elf_path);
            if FilePathKey::from_path(&expected_elf) != FilePathKey::from_path(&clean_orig_elf) {
                return Err(pinara_core::tr!(
                    "engine.cmake.esp_elf_mismatch",
                    expected = expected_elf.display(),
                    actual = clean_orig_elf.display()
                ));
            }
        }

        let flasher_args_path = clean_build.join("flasher_args.json");
        let flasher_bytes = tokio::fs::read(&flasher_args_path).await.map_err(|e| {
            pinara_core::tr!(
                "engine.cmake.esp_unreadable",
                path = flasher_args_path.display(),
                error = e
            )
        })?;
        let flasher_args_sha256 = sha256_hex(&flasher_bytes);
        let spec = parse_esp_flasher_args_json(&flasher_bytes)?;

        let candidate_flash_args = clean_build.join("flash_args");
        let (flash_args_path, flash_args_sha256) =
            match tokio::fs::read(&candidate_flash_args).await {
                Ok(bytes) => (Some(candidate_flash_args), Some(sha256_hex(&bytes))),
                Err(_) => (None, None),
            };

        let snapshot_dir = strip_windows_verbatim_prefix(snapshot_root).join(format!(
            "esp-manifest-{}-{}",
            artifact.artifact_id,
            crate::persistence::current_unix_ms()
        ));
        tokio::fs::create_dir_all(&snapshot_dir)
            .await
            .map_err(|e| pinara_core::tr!("engine.cmake.esp_snapshot_directory", error = e))?;

        let mut entries = Vec::with_capacity(spec.flash_files.len());
        for (idx, (offset, rel_path)) in spec.flash_files.iter().enumerate() {
            let build_file_path = clean_build.join(rel_path);
            let bytes = tokio::fs::read(&build_file_path).await.map_err(|e| {
                pinara_core::tr!(
                    "engine.cmake.esp_read_image",
                    path = build_file_path.display(),
                    offset = offset,
                    error = e
                )
            })?;
            if bytes.is_empty() {
                return Err(pinara_core::tr!(
                    "engine.cmake.esp_empty_image",
                    path = build_file_path.display(),
                    offset = offset
                ));
            }
            let sha256 = sha256_hex(&bytes);
            let file_name = rel_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("part_{idx}.bin"));
            let snapshot_file_path = snapshot_dir.join(format!("{idx:02}_{file_name}"));
            tokio::fs::write(&snapshot_file_path, &bytes)
                .await
                .map_err(|e| {
                    pinara_core::tr!(
                        "engine.cmake.esp_snapshot_image",
                        path = rel_path.display(),
                        error = e
                    )
                })?;

            entries.push(EspFlashFileEntry {
                offset: offset.clone(),
                relative_path: rel_path.clone(),
                build_file_path,
                snapshot_file_path,
                byte_len: bytes.len() as u64,
                sha256,
            });
        }

        Ok(Self {
            sdk,
            build_dir: clean_build,
            artifact_id: artifact.artifact_id.clone(),
            elf_sha256: artifact.elf_sha256.clone(),
            flasher_args_path,
            flasher_args_sha256,
            flash_args_path,
            flash_args_sha256,
            spec,
            snapshot_dir,
            entries,
        })
    }

    /// Re-verifies that `flasher_args.json` (and `flash_args` if present), every flash image in
    /// `build_dir`, and every pinned snapshot image still match the exact SHA-256 digests captured
    /// when the workflow build finished.
    pub async fn verify_before_flash(&self) -> Result<(), String> {
        let live_flasher = tokio::fs::read(&self.flasher_args_path)
            .await
            .map_err(|e| {
                pinara_core::tr!(
                    "engine.cmake.esp_unreadable",
                    path = "flasher_args.json",
                    error = e
                )
            })?;
        if sha256_hex(&live_flasher) != self.flasher_args_sha256 {
            return Err(pinara_core::tr!(
                "engine.cmake.esp_modified",
                path = "flasher_args.json"
            ));
        }
        if let (Some(fa_path), Some(expected_sha)) =
            (&self.flash_args_path, &self.flash_args_sha256)
        {
            let live_fa = tokio::fs::read(fa_path).await.map_err(|e| {
                pinara_core::tr!(
                    "engine.cmake.esp_unreadable",
                    path = "flash_args",
                    error = e
                )
            })?;
            if &sha256_hex(&live_fa) != expected_sha {
                return Err(pinara_core::tr!(
                    "engine.cmake.esp_modified",
                    path = "flash_args"
                ));
            }
        }
        for entry in &self.entries {
            let build_bytes = tokio::fs::read(&entry.build_file_path).await.map_err(|e| {
                pinara_core::tr!(
                    "engine.cmake.esp_unreadable",
                    path = entry.relative_path.display(),
                    error = e
                )
            })?;
            if build_bytes.len() as u64 != entry.byte_len
                || sha256_hex(&build_bytes) != entry.sha256
            {
                return Err(pinara_core::tr!(
                    "engine.cmake.esp_modified",
                    path = entry.relative_path.display()
                ));
            }
            let snap_bytes = tokio::fs::read(&entry.snapshot_file_path)
                .await
                .map_err(|e| {
                    pinara_core::tr!(
                        "engine.cmake.esp_snapshot_missing",
                        path = entry.relative_path.display(),
                        error = e
                    )
                })?;
            if snap_bytes.len() as u64 != entry.byte_len || sha256_hex(&snap_bytes) != entry.sha256
            {
                return Err(pinara_core::tr!(
                    "engine.cmake.esp_snapshot_corrupt",
                    path = entry.relative_path.display()
                ));
            }
        }
        Ok(())
    }

    pub fn build_esptool_process_request(
        &self,
        task_id: TaskId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        workspace_root: PathBuf,
        port_name: &str,
        timeout: Option<std::time::Duration>,
    ) -> ProcessRequest {
        let baud = self
            .sdk
            .environment
            .get("ESPBAUD")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("460800");
        let mut args: Vec<OsString> = vec![
            "-u".into(),
            "-m".into(),
            "esptool".into(),
            "--chip".into(),
            self.spec.chip.clone().into(),
            "-p".into(),
            port_name.into(),
            "-b".into(),
            baud.into(),
            "--before".into(),
            self.spec.before.clone().into(),
            "--after".into(),
            self.spec.after.clone().into(),
        ];
        if !self.spec.stub {
            args.push("--no-stub".into());
        }
        args.push("write_flash".into());
        for flag in &self.spec.write_flash_args {
            args.push(flag.into());
        }
        for entry in &self.entries {
            args.push(entry.offset.clone().into());
            args.push(entry.snapshot_file_path.clone().into_os_string());
        }
        let mut req = ProcessRequest::new(task_id, self.sdk.python(), workspace_root)
            .args(args)
            .timeout(timeout);
        self.sdk.apply_environment(&mut req);
        req.workspace_id = workspace_id;
        req.workspace_epoch = workspace_epoch;
        req
    }
}
