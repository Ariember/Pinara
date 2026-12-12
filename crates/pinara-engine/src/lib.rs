pub mod cmake;
pub mod cubemx;
pub mod debug;
pub mod document_io;
pub mod flash;
pub mod format;
pub mod git;
pub mod install;
pub mod keil;
pub mod lsp;
pub mod makefile;
pub mod network;
pub mod packs;
pub mod persistence;
pub mod platform;
pub mod process;
pub mod project_inspect;
pub mod serial;
pub mod serial_recording;
pub mod ssh;
pub mod terminal;
pub mod tools;
pub mod update;
pub mod watcher;
pub mod workspace;

use std::sync::Arc;

use tokio::runtime::{Builder, Handle, Runtime};

use crate::cmake::BuildDirLockRegistry;
use crate::flash::DeviceLockRegistry;

/// Managed background runtime owned by Pinara so UI threads never run blocking I/O.
#[derive(Clone)]
pub struct EngineRuntime {
    runtime: Arc<Runtime>,
    build_dir_locks: BuildDirLockRegistry,
    device_locks: DeviceLockRegistry,
}

impl EngineRuntime {
    pub fn new() -> Result<Self, std::io::Error> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("pinara-engine")
            .enable_all()
            .build()?;
        Ok(Self {
            runtime: Arc::new(runtime),
            build_dir_locks: BuildDirLockRegistry::new(),
            device_locks: DeviceLockRegistry::new(),
        })
    }

    pub fn handle(&self) -> Handle {
        self.runtime.handle().clone()
    }

    pub fn build_dir_locks(&self) -> BuildDirLockRegistry {
        self.build_dir_locks.clone()
    }

    pub fn device_locks(&self) -> DeviceLockRegistry {
        self.device_locks.clone()
    }
}
