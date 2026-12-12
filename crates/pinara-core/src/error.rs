use std::fmt;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum PinaraError {
    FileIo {
        path: PathBuf,
        source: std::io::Error,
    },

    InvalidUtf8 {
        path: PathBuf,
        message: String,
    },

    DecodeFailed {
        path: PathBuf,
        encoding: String,
        message: String,
    },

    LossyEncoding {
        encoding: String,
        offending_char: char,
        line: usize,
        column: usize,
    },

    MixedLineEndingsRequiresChoice,

    ExternalFileModified {
        path: PathBuf,
    },

    PathAlreadyOpenInAnotherTab {
        path: PathBuf,
        existing_doc_id: u64,
    },

    UnsupportedSchemaVersion {
        kind: String,
        found: u32,
        supported: u32,
    },

    ConfigCorrupted {
        path: PathBuf,
        message: String,
    },

    CmakePreset {
        path: PathBuf,
        message: String,
    },

    CmakeFileApi {
        path: PathBuf,
        message: String,
    },

    BuildDirBusy {
        build_dir: PathBuf,
        active_task_id: u64,
        active_operation: String,
    },

    BuildDirIncompatible {
        build_dir: PathBuf,
        reason: String,
    },

    BuildFailed {
        stage: String,
        message: String,
    },

    DeviceBusy {
        probe_label: String,
        active_task_id: u64,
        active_operation: String,
    },

    FlashFailed {
        kind: String,
        message: String,
    },

    FileWatch {
        message: String,
    },

    ProcessSpawn {
        executable: String,
        message: String,
    },

    ProcessJobObject {
        message: String,
    },

    Lsp(#[from] crate::lsp::LspError),

    FormatFailed(String),

    GitFailed(String),

    Cancelled(String),

    TimedOut(String),

    InvalidState(String),
}

impl fmt::Display for PinaraError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileIo { path, source } => f.write_str(&crate::tr!(
                "core.error.file_io",
                path = path.display(),
                source = source
            )),
            Self::InvalidUtf8 { path, message } => f.write_str(&crate::tr!(
                "core.error.invalid_utf8",
                path = path.display(),
                message = message
            )),
            Self::DecodeFailed {
                path,
                encoding,
                message,
            } => f.write_str(&crate::tr!(
                "core.error.decode_failed",
                encoding = encoding,
                path = path.display(),
                message = message
            )),
            Self::LossyEncoding {
                encoding,
                offending_char,
                line,
                column,
            } => f.write_str(&crate::tr!(
                "core.error.lossy_encoding",
                encoding = encoding,
                offending_char = offending_char,
                line = line,
                column = column
            )),
            Self::MixedLineEndingsRequiresChoice => {
                f.write_str(crate::tr!("core.error.mixed_line_endings_requires_choice"))
            }
            Self::ExternalFileModified { path } => f.write_str(&crate::tr!(
                "core.error.external_file_modified",
                path = path.display()
            )),
            Self::PathAlreadyOpenInAnotherTab { path, .. } => f.write_str(&crate::tr!(
                "core.error.path_already_open_in_another_tab",
                path = path.display()
            )),
            Self::UnsupportedSchemaVersion {
                kind,
                found,
                supported,
            } => f.write_str(&crate::tr!(
                "core.error.unsupported_schema_version",
                kind = kind,
                found = found,
                supported = supported
            )),
            Self::ConfigCorrupted { path, message } => f.write_str(&crate::tr!(
                "core.error.config_corrupted",
                path = path.display(),
                message = message
            )),
            Self::CmakePreset { path, message } => f.write_str(&crate::tr!(
                "core.error.cmake_preset",
                path = path.display(),
                message = message
            )),
            Self::CmakeFileApi { path, message } => f.write_str(&crate::tr!(
                "core.error.cmake_file_api",
                path = path.display(),
                message = message
            )),
            Self::BuildDirBusy {
                build_dir,
                active_task_id,
                active_operation,
            } => f.write_str(&crate::tr!(
                "core.error.build_dir_busy",
                active_task_id = active_task_id,
                active_operation = active_operation,
                build_dir = build_dir.display()
            )),
            Self::BuildDirIncompatible { build_dir, reason } => f.write_str(&crate::tr!(
                "core.error.build_dir_incompatible",
                build_dir = build_dir.display(),
                reason = reason
            )),
            Self::BuildFailed { stage, message } => f.write_str(&crate::tr!(
                "core.error.build_failed",
                stage = stage,
                message = message
            )),
            Self::DeviceBusy {
                probe_label,
                active_task_id,
                active_operation,
            } => f.write_str(&crate::tr!(
                "core.error.device_busy",
                active_task_id = active_task_id,
                active_operation = active_operation,
                probe_label = probe_label
            )),
            Self::FlashFailed { kind, message } => f.write_str(&crate::tr!(
                "core.error.flash_failed",
                kind = kind,
                message = message
            )),
            Self::FileWatch { message } => {
                f.write_str(&crate::tr!("core.error.file_watch", message = message))
            }
            Self::ProcessSpawn {
                executable,
                message,
            } => f.write_str(&crate::tr!(
                "core.error.process_spawn",
                executable = executable,
                message = message
            )),
            Self::ProcessJobObject { message } => f.write_str(&crate::tr!(
                "core.error.process_job_object",
                message = message
            )),
            Self::Lsp(err) => f.write_str(&crate::tr!("core.error.lsp", error = err)),
            Self::FormatFailed(message) => {
                f.write_str(&crate::tr!("core.error.format_failed", message = message))
            }
            Self::GitFailed(message) => {
                f.write_str(&crate::tr!("core.error.git_failed", message = message))
            }
            Self::Cancelled(message) => {
                f.write_str(&crate::tr!("core.error.cancelled", message = message))
            }
            Self::TimedOut(message) => {
                f.write_str(&crate::tr!("core.error.timed_out", message = message))
            }
            Self::InvalidState(message) => {
                f.write_str(&crate::tr!("core.error.invalid_state", message = message))
            }
        }
    }
}
