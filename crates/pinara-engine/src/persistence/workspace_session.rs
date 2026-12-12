use std::path::{Path, PathBuf};

use pinara_core::PinaraError;

/// The last successfully opened folder, stored independently of preferences and trust decisions.
#[derive(Clone)]
pub struct WorkspaceSessionStore {
    state_dir: PathBuf,
}

impl WorkspaceSessionStore {
    pub fn new(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }

    pub fn default_platform_store() -> Self {
        Self::new(super::platform_state_dir())
    }

    fn path(&self) -> PathBuf {
        self.state_dir.join("last-workspace.json")
    }

    pub fn load(&self) -> Result<Option<PathBuf>, PinaraError> {
        let path = self.path();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(PinaraError::FileIo { path, source }),
        };
        let folder: PathBuf =
            serde_json::from_slice(&bytes).map_err(|err| PinaraError::ConfigCorrupted {
                path: path.clone(),
                message: err.to_string(),
            })?;
        if !folder.is_absolute() {
            return Err(PinaraError::ConfigCorrupted {
                path,
                message: pinara_core::tr!("engine.io.workspace_path_must_be_absolute").into(),
            });
        }
        match folder.metadata() {
            Ok(metadata) => Ok(metadata.is_dir().then_some(folder)),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(source) => Err(PinaraError::FileIo {
                path: folder,
                source,
            }),
        }
    }

    pub fn save(&self, folder: &Path) -> Result<(), PinaraError> {
        let bytes = serde_json::to_vec(folder).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.workspace_path_serialize_failed",
                err = err
            ))
        })?;
        super::write_atomic(&self.state_dir, &self.path(), &bytes)
    }
}
