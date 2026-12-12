use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pinara_core::{FilePathKey, ProcessRequest, TaskId, tr};
use serde::Deserialize;

use super::EspIdf;
use crate::process::{CancelToken, ProcessRunner};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    python: PathBuf,
    activation_script: PathBuf,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EspIdfInstallations {
    pub idf_installed: Vec<Installation>,
    idf_selected_id: Option<String>,
}

impl EspIdfInstallations {
    pub async fn discover() -> Result<Self, String> {
        let mut dirs = Vec::new();
        if let Some(root) = std::env::var_os("IDF_TOOLS_PATH")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            dirs.extend([root.clone(), root.join("tools")]);
        }
        if cfg!(windows) {
            let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
            dirs.push(PathBuf::from(format!("{drive}/Espressif/tools")));
        }
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".espressif/tools"));
        }
        for dir in dirs {
            let path = dir.join("eim_idf.json");
            match tokio::fs::read(&path).await {
                Ok(data) => {
                    return serde_json::from_slice(&data)
                        .map_err(|e| format!("{}: {e}", path.display()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Ok(Self::default())
    }

    pub async fn resolve(
        &self,
        selection: Option<&str>,
        cancel: CancelToken,
    ) -> Result<EspIdf, String> {
        if selection.is_none()
            && let Some(mut sdk) = EspIdf::from_environment()
        {
            if let Some(entry) = self.idf_installed.iter().find(|e| {
                FilePathKey::from_path(&e.path.join("tools/idf.py"))
                    == FilePathKey::from_path(&sdk.script)
            }) {
                sdk.label = format!("ESP-IDF {}", entry.name);
            }
            return Ok(sdk);
        }
        let id = selection
            .or(self.idf_selected_id.as_deref())
            .ok_or(tr!("workbench.build.esp_env_missing"))?;
        let entry = self
            .idf_installed
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| tr!("settings.tools.esp_missing_installation", id = id))?;
        entry.activate(cancel).await
    }
}

impl Installation {
    async fn activate(&self, cancel: CancelToken) -> Result<EspIdf, String> {
        if self.id.is_empty()
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            || !self.path.is_absolute()
            || !self.python.is_absolute()
            || !self.activation_script.is_absolute()
        {
            return Err(tr!(
                "settings.tools.esp_invalid_installation",
                name = &self.name
            ));
        }
        let probe_cwd = crate::tools::isolated_tool_probe_working_dir();
        let powershell = PathBuf::from(
            std::env::var_os("SystemRoot").ok_or(tr!("settings.tools.esp_windows_profile"))?,
        )
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut request = ProcessRequest::new(TaskId(0), powershell, &probe_cwd)
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command",
                "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); $ErrorActionPreference = 'Stop'; & $env:PINARA_EIM_PROFILE -e"])
            .timeout(Some(Duration::from_secs(15)));
        request.environment_overrides.insert(
            "PINARA_EIM_PROFILE".into(),
            self.activation_script.as_os_str().into(),
        );
        let result = ProcessRunner::new()
            .run(request, cancel.clone(), None)
            .await;
        if !result.is_success() {
            return Err(tr!(
                "settings.tools.esp_activation_failed",
                name = &self.name,
                detail = format!("{:?} {}", result.status, result.stderr_lossy().trim())
            ));
        }
        let output = result.stdout_lossy();
        let mut env: BTreeMap<String, String> = output
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter(|(k, _)| {
                !k.is_empty()
                    && k.bytes()
                        .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
                    && *k != "SYSTEM_PATH"
            })
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        let valid_root = env.get("IDF_PATH").is_some_and(|p| {
            FilePathKey::from_path(Path::new(p)) == FilePathKey::from_path(&self.path)
        });
        if !valid_root
            || !env.contains_key("IDF_PYTHON_ENV_PATH")
            || env.get("PATH").is_none_or(String::is_empty)
        {
            return Err(tr!(
                "settings.tools.esp_invalid_installation",
                name = &self.name
            ));
        }
        let path = env.get_mut("PATH").unwrap();
        if let Some(inherited) = std::env::var_os("PATH") {
            path.push(';');
            path.push_str(&inherited.to_string_lossy());
        }
        let sdk = EspIdf {
            python: self.python.clone(),
            script: self.path.join("tools/idf.py"),
            label: format!("ESP-IDF {}", self.name),
            installation_id: Some(self.id.clone()),
            environment: env.into(),
        };
        // A Windows venv launcher can exist even after its base Python has been removed.
        let mut check = ProcessRequest::new(TaskId(0), sdk.python(), &probe_cwd)
            .args(["--version"])
            .timeout(Some(Duration::from_secs(5)));
        sdk.apply_environment(&mut check);
        let result = ProcessRunner::new().run(check, cancel, None).await;
        if !result.is_success() {
            return Err(tr!(
                "settings.tools.esp_activation_failed",
                name = &self.name,
                detail = format!("{:?} {}", result.status, result.stderr_lossy().trim())
            ));
        }
        Ok(sdk)
    }
}

#[derive(Default)]
pub struct EspIdfProbe {
    pub catalog: EspIdfInstallations,
    pub sdk: Option<EspIdf>,
    pub error: Option<String>,
}

impl EspIdfProbe {
    pub async fn run(selection: Option<&str>, cancel: CancelToken) -> Self {
        match EspIdfInstallations::discover().await {
            Ok(catalog) => match catalog.resolve(selection, cancel).await {
                Ok(sdk) => Self {
                    catalog,
                    sdk: Some(sdk),
                    error: None,
                },
                Err(error) => Self {
                    catalog,
                    sdk: None,
                    error: Some(error),
                },
            },
            Err(error) => Self {
                sdk: selection.is_none().then(EspIdf::from_environment).flatten(),
                error: Some(error),
                ..Default::default()
            },
        }
    }
}
