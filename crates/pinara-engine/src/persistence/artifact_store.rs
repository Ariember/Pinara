use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pinara_core::{
    BUILD_ARTIFACT_SCHEMA_VERSION, BoundFlashImage, BuildArtifact, BuildTargetIdentity,
    DEFAULT_IGNORED_DIRS, DEFAULT_TOP_SYMBOLS_LIMIT, DiagnosticsSummary, DocumentId,
    ElfAnalyzeOptions, ElfDebugInfo, ElfSymbolKind, FilePathKey, FirmwareMemoryUsage,
    FlashImageFormat, MemoryLayoutSpec, PinaraError, SourceStateSummary, SymbolSourceLocation,
    analyze_elf_memory_usage, compute_memory_delta, decode_document_auto,
    find_c_symbol_definition_line_with_kind, inspect_elf_debug_sections, inspect_elf_load_segments,
    normalize_lexical_path, sha256_hex, validate_flash_image_bytes,
};

use crate::process::CancelToken;
use crate::watcher::is_firmware_source;

use super::write_atomic;

/// Default number of build records kept; pinned records are kept beyond this limit.
pub const DEFAULT_MAX_ARTIFACT_RECORDS: usize = 32;

/// Hard post-open byte ceiling when reading an ELF/AXF artifact or snapshot (`128 MiB`).
pub const MAX_ARTIFACT_ELF_BYTES: u64 = 128 * 1024 * 1024;
/// Hard post-open byte ceiling when reading a bound programming image (`.bin`/`.hex`/`.elf`, `64 MiB`).
pub const MAX_FLASH_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARTIFACT_RECORD_BYTES: u64 = 4 * 1024 * 1024;
const BOUNDED_READ_CHUNK_BYTES: usize = 64 * 1024;

fn check_capture_budget(
    cancel: Option<&CancelToken>,
    deadline: Option<Instant>,
) -> Result<(), PinaraError> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.io.artifact_capture_cancelled").to_string(),
        ));
    }
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return Err(PinaraError::TimedOut(
            pinara_core::tr!("engine.io.artifact_capture_timed_out").to_string(),
        ));
    }
    Ok(())
}

/// Opens `path` as a regular file and reads at most `max_bytes` in `64 KiB` chunks while checking
/// `cancel` and `deadline` on every chunk (enforcing the byte cap *after* `File::open` against
/// concurrent growth or inaccurate metadata).
pub fn read_file_bounded_sync(
    path: &Path,
    max_bytes: u64,
    cancel: Option<&CancelToken>,
    deadline: Option<Instant>,
) -> Result<Vec<u8>, PinaraError> {
    check_capture_budget(cancel, deadline)?;
    let mut file = std::fs::File::open(path).map_err(|source| PinaraError::FileIo {
        path: path.to_path_buf(),
        source,
    })?;
    let meta = file.metadata().map_err(|source| PinaraError::FileIo {
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.io.artifact_not_regular_file",
            path = path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(PinaraError::InvalidState(pinara_core::tr!(
            "engine.io.artifact_file_too_large",
            path = path.display(),
            limit = max_bytes
        )));
    }
    let init_cap = usize::try_from(meta.len().min(max_bytes)).unwrap_or(0);
    let mut buf = Vec::with_capacity(init_cap);
    let mut chunk = [0u8; BOUNDED_READ_CHUNK_BYTES];
    loop {
        check_capture_budget(cancel, deadline)?;
        let n = file
            .read(&mut chunk)
            .map_err(|source| PinaraError::FileIo {
                path: path.to_path_buf(),
                source,
            })?;
        if n == 0 {
            break;
        }
        if (buf.len() as u64).saturating_add(n as u64) > max_bytes {
            return Err(PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.artifact_file_too_large",
                path = path.display(),
                limit = max_bytes
            )));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// Optional programming image (`.bin`/`.hex`/`.elf`) to snapshot and bind alongside the symbol `.elf`/`.axf`.
#[derive(Debug, Clone)]
pub struct ProgramImageInput {
    pub format: FlashImageFormat,
    pub original_image_path: PathBuf,
    pub base_address: Option<u64>,
    /// True when this programming image was freshly generated/updated during the current build run.
    /// When `false`, `ArtifactStore` refuses to bind it unless a prior verified record for the exact
    /// same target, configuration, and toolchain already pairs `elf_sha256` with `image_sha256`.
    pub updated_this_run: bool,
}

/// Alias keeping A2/D2-02 build pipeline callers unified on `ProgramImageInput`.
pub type FlashImageCaptureInput = ProgramImageInput;

/// Everything about a successful build except what the store derives from the ELF bytes.
#[derive(Debug, Clone)]
pub struct ArtifactCaptureInput {
    pub artifact_id: String,
    pub workspace_root: PathBuf,
    pub target_identity: Option<BuildTargetIdentity>,
    pub target_id: Option<String>,
    pub target_name: Option<String>,
    pub configure_preset: String,
    pub build_configuration: Option<String>,
    pub toolchain_fingerprint: String,
    pub configuration_digest: String,
    pub build_directory: PathBuf,
    pub original_elf_path: PathBuf,
    pub build_started_at_ms: u64,
    pub build_finished_at_ms: u64,
    pub source_state: SourceStateSummary,
    pub diagnostics: DiagnosticsSummary,
    pub memory_layout: MemoryLayoutSpec,
    pub raw_build_output: Option<String>,
    pub flash_image: Option<ProgramImageInput>,
}

/// Content-addressed ELF snapshot cache plus JSON build records:
/// `<root>/elf/<sha256>.elf` and `<root>/records/<artifact_id>.json`.
/// Records and snapshot files are deleted independently; several records may share one snapshot.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root_dir: PathBuf,
    max_records: usize,
    // shortcut: pins are in-process only; a second Pinara instance sharing the cache can prune
    // our unpinned-by-it snapshots. Upgrade to lock files when multi-instance is supported.
    pins: Arc<Mutex<HashMap<String, usize>>>,
}

/// Keeps one or more snapshots (symbol ELF + optional bound flash image, by hash) out of retention
/// cleanup while alive (queued task, flash, debug).
#[derive(Debug)]
pub struct ArtifactPin {
    hashes: Vec<String>,
    pins: Arc<Mutex<HashMap<String, usize>>>,
}

impl ArtifactPin {
    pub fn sha256(&self) -> &str {
        self.hashes.first().map(String::as_str).unwrap_or_default()
    }

    pub fn pinned_hashes(&self) -> &[String] {
        &self.hashes
    }
}

impl Drop for ArtifactPin {
    fn drop(&mut self) {
        let mut pins = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        for hash in &self.hashes {
            if let Some(count) = pins.get_mut(hash) {
                *count -= 1;
                if *count == 0 {
                    pins.remove(hash);
                }
            }
        }
    }
}

impl ArtifactStore {
    pub fn new(root_dir: PathBuf) -> Self {
        Self {
            root_dir,
            max_records: DEFAULT_MAX_ARTIFACT_RECORDS,
            pins: Arc::default(),
        }
    }

    /// Application cache dir: `PINARA_CACHE_DIR` override, else `%LOCALAPPDATA%\Pinara\cache\artifacts`.
    pub fn default_platform_store() -> Self {
        if let Some(override_dir) = std::env::var_os("PINARA_CACHE_DIR")
            && !override_dir.is_empty()
        {
            return Self::new(PathBuf::from(override_dir).join("artifacts"));
        }
        let base = dirs::cache_dir().unwrap_or_else(|| std::env::temp_dir().join("pinara-cache"));
        Self::new(base.join("Pinara").join("cache").join("artifacts"))
    }

    pub fn with_max_records(mut self, max_records: usize) -> Self {
        self.max_records = max_records.max(1);
        self
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    fn elf_dir(&self) -> PathBuf {
        self.root_dir.join("elf")
    }

    fn records_dir(&self) -> PathBuf {
        self.root_dir.join("records")
    }

    pub fn pin(&self, sha256: &str) -> ArtifactPin {
        self.pin_hashes([sha256.to_string()])
    }

    /// Pins both the symbol ELF snapshot and any separate bound programming image snapshot.
    pub fn pin_artifact(&self, artifact: &BuildArtifact) -> ArtifactPin {
        let mut hashes = vec![artifact.elf_sha256.clone()];
        if let Some(bound) = &artifact.program_image
            && !bound
                .image_sha256
                .eq_ignore_ascii_case(&artifact.elf_sha256)
        {
            hashes.push(bound.image_sha256.clone());
        }
        self.pin_hashes(hashes)
    }

    fn pin_hashes(&self, iter: impl IntoIterator<Item = String>) -> ArtifactPin {
        let mut pins = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        let mut hashes = Vec::new();
        for hash in iter {
            if !hashes
                .iter()
                .any(|h: &String| h.eq_ignore_ascii_case(&hash))
            {
                *pins.entry(hash.clone()).or_insert(0) += 1;
                hashes.push(hash);
            }
        }
        ArtifactPin {
            hashes,
            pins: Arc::clone(&self.pins),
        }
    }

    fn pinned_hashes(&self) -> HashSet<String> {
        let pins = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        pins.keys().cloned().collect()
    }

    /// Reads the ELF once, hashes it, snapshots it by content hash, writes the record, prunes.
    /// Blocking: call from `spawn_blocking`, never from the UI thread.
    pub fn capture_sync(&self, input: ArtifactCaptureInput) -> Result<BuildArtifact, PinaraError> {
        self.capture_with_budget_sync(input, &CancelToken::new(), None)
    }

    /// Captures the symbol ELF/AXF together with an optional separate programming image (`.bin`/`.hex`/`.elf`).
    pub fn capture_with_program_image_sync(
        &self,
        mut input: ArtifactCaptureInput,
        program_image_input: Option<ProgramImageInput>,
    ) -> Result<BuildArtifact, PinaraError> {
        input.flash_image = program_image_input.or(input.flash_image);
        self.capture_sync(input)
    }

    /// Bounded, cancellable, deadline-enforced artifact capture (`B-03` / `A2-01` / `D2-02`).
    ///
    /// Never writes a snapshot or JSON record if cancelled, timed out, over byte limit, or attempting
    /// to reuse an un-updated derived programming image without an existing paired record.
    pub fn capture_with_budget_sync(
        &self,
        input: ArtifactCaptureInput,
        cancel: &CancelToken,
        deadline: Option<Instant>,
    ) -> Result<BuildArtifact, PinaraError> {
        let bytes = read_file_bounded_sync(
            &input.original_elf_path,
            MAX_ARTIFACT_ELF_BYTES,
            Some(cancel),
            deadline,
        )?;
        let elf_sha256 = sha256_hex(&bytes);
        let elf_dir = self.elf_dir();
        let snapshot_elf_path = elf_dir.join(format!("{elf_sha256}.elf"));

        let staged_flash_image = if let Some(img_input) = input.flash_image {
            let img_bytes = read_file_bounded_sync(
                &img_input.original_image_path,
                MAX_FLASH_IMAGE_BYTES,
                Some(cancel),
                deadline,
            )?;
            validate_flash_image_bytes(img_input.format, img_input.base_address, &img_bytes)
                .map_err(PinaraError::InvalidState)?;
            let image_sha256 = sha256_hex(&img_bytes);
            let ext = img_input.format.snapshot_extension();
            let snapshot_image_path = elf_dir.join(format!("{image_sha256}.{ext}"));
            let bound = BoundFlashImage {
                format: img_input.format,
                base_address: img_input.base_address,
                original_image_path: img_input.original_image_path,
                snapshot_image_path,
                image_sha256,
                image_byte_len: img_bytes.len() as u64,
            };
            Some((bound, img_bytes, img_input.updated_this_run))
        } else {
            None
        };

        let existing_records = self.list_records_cancellable_sync(Some(cancel), deadline)?;

        let mut artifact = BuildArtifact {
            schema_version: BUILD_ARTIFACT_SCHEMA_VERSION,
            artifact_id: input.artifact_id,
            workspace_root: input.workspace_root.clone(),
            target_identity: input.target_identity,
            target_id: input.target_id,
            target_name: input.target_name,
            configure_preset: input.configure_preset,
            build_configuration: input.build_configuration,
            toolchain_fingerprint: input.toolchain_fingerprint,
            build_directory: input.build_directory.clone(),
            original_elf_path: input.original_elf_path,
            snapshot_elf_path: snapshot_elf_path.clone(),
            elf_sha256: elf_sha256.clone(),
            elf_byte_len: bytes.len() as u64,
            build_started_at_ms: input.build_started_at_ms,
            build_finished_at_ms: input.build_finished_at_ms,
            source_state: input.source_state,
            configuration_digest: input.configuration_digest,
            debug_info: ElfDebugInfo::default(),
            diagnostics: input.diagnostics,
            load_segments: inspect_elf_load_segments(&bytes),
            program_image: staged_flash_image.as_ref().map(|(b, _, _)| b.clone()),
            memory_usage: None,
        };

        // Guard against binding a stale derived/signed programming image on incremental retry:
        // when the image was NOT regenerated during this run, an existing verified record for the exact
        // same target/configuration/toolchain MUST already pair `elf_sha256` with `image_sha256`.
        if let Some((ref bound, _, updated_this_run)) = staged_flash_image
            && !updated_this_run
        {
            let has_prior_verified_pair = existing_records.iter().any(|r| {
                r.artifact_id != artifact.artifact_id
                    && r.matches_target_of(&artifact)
                    && r.elf_sha256 == artifact.elf_sha256
                    && r.program_image.as_ref().is_some_and(|prev_img| {
                        prev_img.image_sha256 == bound.image_sha256
                            && prev_img.format == bound.format
                            && prev_img.base_address == bound.base_address
                    })
            });
            if !has_prior_verified_pair {
                return Err(PinaraError::InvalidState(pinara_core::tr!(
                    "engine.io.bound_flash_image_unpaired_stale",
                    path = bound.original_image_path.display()
                )));
            }
        }

        check_capture_budget(Some(cancel), deadline)?;
        artifact.debug_info = inspect_elf_debug_sections(&bytes);
        check_capture_budget(Some(cancel), deadline)?;

        let mut memory_usage = analyze_elf_memory_usage(
            &bytes,
            &ElfAnalyzeOptions {
                layout: input.memory_layout,
                workspace_root: Some(input.workspace_root.clone()),
                build_directory: Some(input.build_directory.clone()),
                build_output: input.raw_build_output,
                top_symbols_limit: DEFAULT_TOP_SYMBOLS_LIMIT,
            },
        );
        if let Some(mem) = memory_usage.as_mut() {
            resolve_memory_symbol_sources_sync(
                mem,
                &input.workspace_root,
                &input.build_directory,
                Some(cancel),
                deadline,
            )?;
        }
        artifact.memory_usage = memory_usage;

        // Compute Flash/RAM delta against the newest prior record of the exact same target/configuration/toolchain (`A2-01`),
        // and preserve `armlink` `Program Size` across no-op incremental `UV4 -b` runs with identical `.axf` hash.
        if let Some(prev) = existing_records
            .iter()
            .find(|r| r.artifact_id != artifact.artifact_id && r.matches_target_of(&artifact))
            && let (Some(prev_mem), Some(cur_mem)) =
                (prev.memory_usage.as_ref(), artifact.memory_usage.as_mut())
        {
            if cur_mem.armlink_program_size.is_none() && prev.elf_sha256 == artifact.elf_sha256 {
                cur_mem.armlink_program_size = prev_mem.armlink_program_size;
            }
            cur_mem.delta = Some(compute_memory_delta(&prev.artifact_id, prev_mem, cur_mem));
        }

        // Check cancel & deadline before touching snapshot or record files on disk.
        check_capture_budget(Some(cancel), deadline)?;

        // Reuse an existing identical snapshot (it may be open by a debug session); rewrite if missing/corrupt.
        let existing_ok = read_file_bounded_sync(
            &snapshot_elf_path,
            MAX_ARTIFACT_ELF_BYTES,
            Some(cancel),
            deadline,
        )
        .map(|cur| cur.len() == bytes.len() && sha256_hex(&cur) == elf_sha256)
        .unwrap_or(false);
        if !existing_ok {
            write_atomic(&elf_dir, &snapshot_elf_path, &bytes)?;
        }

        if let Some((ref bound, ref img_bytes, _)) = staged_flash_image {
            let img_existing_ok = read_file_bounded_sync(
                &bound.snapshot_image_path,
                MAX_FLASH_IMAGE_BYTES,
                Some(cancel),
                deadline,
            )
            .map(|cur| cur.len() == img_bytes.len() && sha256_hex(&cur) == bound.image_sha256)
            .unwrap_or(false);
            if !img_existing_ok {
                write_atomic(&elf_dir, &bound.snapshot_image_path, img_bytes)?;
            }
        }

        // Final gate immediately before committing the record so a late cancel never creates a baseline record.
        if let Err(err) = check_capture_budget(Some(cancel), deadline) {
            let _ = self.prune_sync();
            return Err(err);
        }

        self.save_record_sync(&artifact)?;
        // Retention failure must not fail an otherwise good build; next capture retries.
        if let Err(err) = self.prune_sync() {
            tracing::warn!("artifact retention cleanup failed: {err}");
        }
        Ok(artifact)
    }

    pub fn save_record_sync(&self, artifact: &BuildArtifact) -> Result<(), PinaraError> {
        let payload = serde_json::to_vec_pretty(artifact).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.artifact_serialize_failed",
                err = err
            ))
        })?;
        let dir = self.records_dir();
        let path = dir.join(format!("{}.json", artifact.artifact_id));
        write_atomic(&dir, &path, &payload)
    }

    /// All readable records, newest first. Corrupt or foreign files are skipped, never deleted.
    pub fn list_records_sync(&self) -> Vec<BuildArtifact> {
        self.list_records_cancellable_sync(None, None)
            .unwrap_or_default()
    }

    fn list_records_cancellable_sync(
        &self,
        cancel: Option<&CancelToken>,
        deadline: Option<Instant>,
    ) -> Result<Vec<BuildArtifact>, PinaraError> {
        self.scan_records_sync(cancel, deadline, false)
    }

    fn scan_records_sync(
        &self,
        cancel: Option<&CancelToken>,
        deadline: Option<Instant>,
        strict: bool,
    ) -> Result<Vec<BuildArtifact>, PinaraError> {
        check_capture_budget(cancel, deadline)?;
        let dir = self.records_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) if !strict => return Ok(Vec::new()),
            Err(source) => return Err(PinaraError::FileIo { path: dir, source }),
        };
        let mut records = Vec::new();
        for entry in entries {
            check_capture_budget(cancel, deadline)?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) if strict => {
                    return Err(PinaraError::FileIo { path: dir, source });
                }
                Err(_) => continue,
            };
            let path = entry.path();
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let bytes =
                match read_file_bounded_sync(&path, MAX_ARTIFACT_RECORD_BYTES, cancel, deadline) {
                    Ok(bytes) => bytes,
                    Err(err) if strict => return Err(err),
                    Err(_) => {
                        check_capture_budget(cancel, deadline)?;
                        continue;
                    }
                };
            match serde_json::from_slice::<BuildArtifact>(&bytes) {
                Ok(rec) if rec.schema_version == BUILD_ARTIFACT_SCHEMA_VERSION => records.push(rec),
                result if strict => {
                    let message = match result {
                        Err(err) => err.to_string(),
                        Ok(_) => "unsupported artifact record schema".to_string(),
                    };
                    return Err(PinaraError::FileIo {
                        path,
                        source: std::io::Error::new(std::io::ErrorKind::InvalidData, message),
                    });
                }
                _ => {}
            }
        }
        records.sort_by(|a, b| {
            b.build_finished_at_ms
                .cmp(&a.build_finished_at_ms)
                .then_with(|| b.artifact_id.cmp(&a.artifact_id))
        });
        Ok(records)
    }

    /// Re-hashes the symbol ELF snapshot (and any separate bound flash image snapshot) before use;
    /// errors if missing, oversize, modified, or malformed.
    pub fn verify_snapshot_sync(&self, artifact: &BuildArtifact) -> Result<(), PinaraError> {
        let bytes = read_file_bounded_sync(
            &artifact.snapshot_elf_path,
            MAX_ARTIFACT_ELF_BYTES,
            None,
            None,
        )?;
        let actual = sha256_hex(&bytes);
        if bytes.len() as u64 != artifact.elf_byte_len || actual != artifact.elf_sha256 {
            return Err(PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.artifact_hash_mismatch",
                path = artifact.snapshot_elf_path.display(),
                expected = artifact.elf_sha256,
                actual = actual
            )));
        }
        if let Some(bound) = &artifact.program_image {
            bound.validate_meta().map_err(PinaraError::InvalidState)?;
            let img_bytes = read_file_bounded_sync(
                &bound.snapshot_image_path,
                MAX_FLASH_IMAGE_BYTES,
                None,
                None,
            )?;
            let img_actual = sha256_hex(&img_bytes);
            if img_bytes.len() as u64 != bound.image_byte_len
                || !img_actual.eq_ignore_ascii_case(&bound.image_sha256)
            {
                return Err(PinaraError::InvalidState(pinara_core::tr!(
                    "engine.io.program_image_hash_mismatch",
                    path = bound.snapshot_image_path.display(),
                    expected = bound.image_sha256,
                    actual = img_actual
                )));
            }
            validate_flash_image_bytes(bound.format, bound.base_address, &img_bytes)
                .map_err(PinaraError::InvalidState)?;
        }
        Ok(())
    }

    /// Keeps the newest `max_records` records plus any pinned ones, then deletes snapshot files
    /// no kept record or pin references. An incomplete record scan prevents all deletion.
    pub fn prune_sync(&self) -> Result<(), PinaraError> {
        let pinned = self.pinned_hashes();
        let records = self.scan_records_sync(None, None, true)?;
        let mut referenced = pinned.clone();
        for (idx, record) in records.iter().enumerate() {
            let record_is_pinned = pinned.contains(&record.elf_sha256)
                || record
                    .program_image
                    .as_ref()
                    .is_some_and(|img| pinned.contains(&img.image_sha256));
            if idx < self.max_records || record_is_pinned {
                referenced.insert(record.elf_sha256.clone());
                if let Some(img) = &record.program_image {
                    referenced.insert(img.image_sha256.clone());
                }
            } else {
                remove_if_exists(
                    &self
                        .records_dir()
                        .join(format!("{}.json", record.artifact_id)),
                )?;
            }
        }
        let Ok(entries) = std::fs::read_dir(self.elf_dir()) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_snapshot = path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| matches!(x, "elf" | "bin" | "hex"));
            let hash = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if is_snapshot && !referenced.contains(hash) {
                remove_if_exists(&path)?;
            }
        }
        Ok(())
    }
}

fn remove_if_exists(path: &Path) -> Result<(), PinaraError> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(PinaraError::FileIo {
            path: path.to_path_buf(),
            source: err,
        }),
        _ => Ok(()),
    }
}

const MAX_SYMBOL_SCAN_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SYMBOL_SCAN_FILES: usize = 512;
const MAX_SYMBOL_SCAN_DEPTH: usize = 16;

fn resolve_memory_symbol_sources_sync(
    mem: &mut FirmwareMemoryUsage,
    workspace_root: &Path,
    build_directory: &Path,
    cancel: Option<&CancelToken>,
    deadline: Option<Instant>,
) -> Result<(), PinaraError> {
    check_capture_budget(cancel, deadline)?;
    mem.resolve_symbol_paths(Some(workspace_root), Some(build_directory), |p| p.is_file());
    let mut source_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
    for sym in &mut mem.top_symbols {
        check_capture_budget(cancel, deadline)?;
        let Some(loc) = sym.source.as_mut() else {
            continue;
        };
        if !loc.path_exists || loc.line.is_some() {
            continue;
        }
        let text_opt = if let Some(cached) = source_cache.get(&loc.file) {
            cached.as_deref()
        } else {
            let loaded = read_source_text_bounded(&loc.file, cancel, deadline)?;
            source_cache
                .entry(loc.file.clone())
                .or_insert(loaded)
                .as_deref()
        };
        if let Some(text) = text_opt {
            loc.line = find_c_symbol_definition_line_with_kind(text, &sym.name, Some(sym.kind));
        }
    }
    Ok(())
}

/// Blocking worker helper locating a firmware symbol's source file and 1-based **definition** line
/// when DWARF line tables were stripped (`-g0`) or omitted `DW_AT_decl_line`.
///
/// Never silently falls back to line 1 or to expression references; returns `None` if no confirmable
/// definition can be found within the bounded workspace scan.
pub fn locate_firmware_symbol_source_sync(
    symbol_name: &str,
    hint: Option<&SymbolSourceLocation>,
    workspace_root: Option<&Path>,
    build_directory: Option<&Path>,
    cancel: &CancelToken,
) -> Option<(PathBuf, u32)> {
    locate_firmware_symbol_source_with_kind_sync(
        symbol_name,
        None,
        hint,
        workspace_root,
        build_directory,
        cancel,
        None,
    )
}

pub fn locate_firmware_symbol_source_with_kind_sync(
    symbol_name: &str,
    symbol_kind: Option<ElfSymbolKind>,
    hint: Option<&SymbolSourceLocation>,
    workspace_root: Option<&Path>,
    build_directory: Option<&Path>,
    cancel: &CancelToken,
    deadline: Option<Instant>,
) -> Option<(PathBuf, u32)> {
    let clean_sym = symbol_name.split('.').next().unwrap_or(symbol_name).trim();
    if clean_sym.is_empty() || check_capture_budget(Some(cancel), deadline).is_err() {
        return None;
    }

    let mut scanned_files: HashSet<FilePathKey> = HashSet::new();

    if let Some(loc) = hint {
        let mut candidates = vec![loc.file.clone()];
        if !loc.file.is_absolute() {
            if let Some(bd) = build_directory {
                candidates.push(normalize_lexical_path(&bd.join(&loc.file)));
            }
            if let Some(ws) = workspace_root {
                candidates.push(normalize_lexical_path(&ws.join(&loc.file)));
            }
        }
        for cand in candidates {
            if check_capture_budget(Some(cancel), deadline).is_err() {
                return None;
            }
            if cand.is_file() {
                if let Some(line) = loc.line.filter(|&l| l > 0) {
                    return Some((cand, line));
                }
                scanned_files.insert(FilePathKey::from_path(&cand));
                if let Ok(Some(text)) = read_source_text_bounded(&cand, Some(cancel), deadline)
                    && let Some(line) =
                        find_c_symbol_definition_line_with_kind(&text, clean_sym, symbol_kind)
                {
                    return Some((cand, line));
                }
                // No confirmable definition in hint file: continue bounded workspace search instead of returning line 1.
            }
        }
    }

    let ws = workspace_root?;
    let build_key = build_directory.map(FilePathKey::from_path);
    let hint_file_name = hint
        .and_then(|h| h.file.file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase());

    let mut source_files = Vec::new();
    collect_firmware_sources_bounded(
        ws,
        build_key.as_ref(),
        cancel,
        deadline,
        0,
        &mut source_files,
    );
    if check_capture_budget(Some(cancel), deadline).is_err() {
        return None;
    }

    source_files.sort_by_key(|p| {
        let base_lower = p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let matches_hint = hint_file_name.as_deref() == Some(base_lower.as_str());
        let is_header = matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("h" | "hpp" | "hh" | "hxx")
        );
        (!matches_hint, is_header)
    });

    for file in source_files {
        if check_capture_budget(Some(cancel), deadline).is_err() {
            return None;
        }
        if !scanned_files.insert(FilePathKey::from_path(&file)) {
            continue;
        }
        if let Ok(Some(text)) = read_source_text_bounded(&file, Some(cancel), deadline)
            && let Some(line) =
                find_c_symbol_definition_line_with_kind(&text, clean_sym, symbol_kind)
        {
            return Some((file, line));
        }
    }
    None
}

fn collect_firmware_sources_bounded(
    dir: &Path,
    skip_build_key: Option<&FilePathKey>,
    cancel: &CancelToken,
    deadline: Option<Instant>,
    depth: usize,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_SYMBOL_SCAN_DEPTH
        || out.len() >= MAX_SYMBOL_SCAN_FILES
        || check_capture_budget(Some(cancel), deadline).is_err()
    {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SYMBOL_SCAN_FILES
            || check_capture_budget(Some(cancel), deadline).is_err()
        {
            break;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let dir_name = entry.file_name();
            let name_lossy = dir_name.to_string_lossy();
            if DEFAULT_IGNORED_DIRS
                .iter()
                .any(|ig| name_lossy.eq_ignore_ascii_case(ig))
                || name_lossy.eq_ignore_ascii_case("build")
            {
                continue;
            }
            if skip_build_key.is_some_and(|bk| &FilePathKey::from_path(&path) == bk) {
                continue;
            }
            collect_firmware_sources_bounded(
                &path,
                skip_build_key,
                cancel,
                deadline,
                depth + 1,
                out,
            );
        } else if ft.is_file() && is_firmware_source(&path) {
            out.push(path);
        }
    }
}

/// Enforces `MAX_SYMBOL_SCAN_BYTES` (2 MiB) *after* opening `path`; returns `Ok(None)` if empty or oversize
/// (so an oversize generated C array file does not abort the whole build capture, while cancel/timeout still propagate!).
fn read_source_text_bounded(
    path: &Path,
    cancel: Option<&CancelToken>,
    deadline: Option<Instant>,
) -> Result<Option<String>, PinaraError> {
    let raw = match read_file_bounded_sync(path, MAX_SYMBOL_SCAN_BYTES, cancel, deadline) {
        Ok(bytes) => bytes,
        Err(err @ (PinaraError::Cancelled(_) | PinaraError::TimedOut(_))) => return Err(err),
        Err(_) => return Ok(None),
    };
    if raw.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        match decode_document_auto(DocumentId(0), path.to_path_buf(), &raw) {
            Ok(doc) => doc.normalized_text,
            Err(_) => String::from_utf8_lossy(&raw).into_owned(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_dir(prefix: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "pinara-b03-{prefix}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn input(id: &str, elf: &Path, finished: u64) -> ArtifactCaptureInput {
        ArtifactCaptureInput {
            artifact_id: id.to_string(),
            workspace_root: PathBuf::from("ws"),
            target_identity: Some(BuildTargetIdentity::for_cmake("Debug", Some("app.elf"))),
            target_id: None,
            target_name: Some("app.elf".into()),
            configure_preset: "Debug".into(),
            build_configuration: Some("Debug".into()),
            toolchain_fingerprint: "tc".into(),
            configuration_digest: "cfg".into(),
            build_directory: PathBuf::from("build"),
            original_elf_path: elf.to_path_buf(),
            build_started_at_ms: finished - 1,
            build_finished_at_ms: finished,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: MemoryLayoutSpec::default(),
            raw_build_output: None,
            flash_image: None,
        }
    }

    #[test]
    fn snapshot_is_content_addressed_immutable_pinned_and_pruned() {
        let root = unique_dir("store");
        let src_dir = root.join("src 中文");
        std::fs::create_dir_all(&src_dir).unwrap();
        let elf = src_dir.join("app.elf");
        let store = ArtifactStore::new(root.join("cache")).with_max_records(2);

        std::fs::write(&elf, b"\x7fELF-v1").unwrap();
        let a1 = store.capture_sync(input("a1", &elf, 10)).unwrap();
        assert_eq!(a1.elf_sha256, sha256_hex(b"\x7fELF-v1"));
        assert!(
            a1.snapshot_elf_path
                .ends_with(format!("{}.elf", a1.elf_sha256))
        );
        let pin1 = store.pin(&a1.elf_sha256);

        // Same content: second record shares the snapshot.
        let a2 = store.capture_sync(input("a2", &elf, 20)).unwrap();
        assert_eq!(a2.snapshot_elf_path, a1.snapshot_elf_path);

        // Rebuilding overwrites the original ELF; the snapshot stays intact.
        std::fs::write(&elf, b"\x7fELF-v2").unwrap();
        let a3 = store.capture_sync(input("a3", &elf, 30)).unwrap();
        store.verify_snapshot_sync(&a1).unwrap();
        assert_ne!(a3.elf_sha256, a1.elf_sha256);

        std::fs::write(&elf, b"\x7fELF-v3").unwrap();
        let a4 = store.capture_sync(input("a4", &elf, 40)).unwrap();
        // Limit 2 keeps a4,a3; a1/a2 survive only because their hash is pinned.
        let ids: Vec<_> = store
            .list_records_sync()
            .into_iter()
            .map(|r| r.artifact_id)
            .collect();
        assert_eq!(ids, ["a4", "a3", "a2", "a1"]);
        assert!(a1.snapshot_elf_path.is_file());

        drop(pin1);
        store.prune_sync().unwrap();
        let ids: Vec<_> = store
            .list_records_sync()
            .into_iter()
            .map(|r| r.artifact_id)
            .collect();
        assert_eq!(ids, ["a4", "a3"]);
        assert!(!a1.snapshot_elf_path.exists());
        assert!(a4.snapshot_elf_path.is_file());

        // Tampered snapshot is detected before use and repaired on the next capture.
        std::fs::write(&a4.snapshot_elf_path, b"tampered").unwrap();
        assert!(store.verify_snapshot_sync(&a4).is_err());
        let a5 = store.capture_sync(input("a5", &elf, 50)).unwrap();
        store.verify_snapshot_sync(&a5).unwrap();

        // Corrupt record files are skipped, not deleted.
        let junk = store.records_dir().join("junk.json");
        std::fs::write(&junk, b"{").unwrap();
        assert_eq!(store.list_records_sync().len(), 2);
        assert!(junk.is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn prune_preserves_snapshots_when_record_is_locked() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = unique_dir("locked-record");
        std::fs::create_dir_all(&root).unwrap();
        let elf = root.join("app.elf");
        let store = ArtifactStore::new(root.join("cache")).with_max_records(2);
        std::fs::write(&elf, b"\x7fELF-locked").unwrap();
        let mut capture = input("locked", &elf, 10);
        let image = root.join("app.bin");
        std::fs::write(&image, [1, 2, 3, 4]).unwrap();
        capture.flash_image = Some(ProgramImageInput {
            format: FlashImageFormat::RawBin,
            original_image_path: image,
            base_address: Some(0x0800_0000),
            updated_this_run: true,
        });
        let locked = store.capture_sync(capture).unwrap();
        let record_path = store.records_dir().join("locked.json");
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&record_path)
            .unwrap();

        // A good build still succeeds while retention cannot read an older, unpinned record.
        std::fs::write(&elf, b"\x7fELF-new").unwrap();
        let newer = store.capture_sync(input("newer", &elf, 20)).unwrap();
        assert_eq!(store.list_records_sync().len(), 1);
        assert!(store.prune_sync().is_err());
        assert!(record_path.is_file());
        store.verify_snapshot_sync(&locked).unwrap();
        store.verify_snapshot_sync(&newer).unwrap();

        drop(handle);
        assert_eq!(store.list_records_sync().len(), 2);
        store.prune_sync().unwrap();
        store.verify_snapshot_sync(&locked).unwrap();
        // Once readable, normal retention can remove the old record and both bound snapshots.
        store.with_max_records(1).prune_sync().unwrap();
        assert!(!record_path.exists());
        assert!(!locked.snapshot_elf_path.exists());
        assert!(!locked.program_image.unwrap().snapshot_image_path.exists());
        assert!(newer.snapshot_elf_path.is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prune_preserves_snapshots_when_records_directory_cannot_be_scanned() {
        let root = unique_dir("unreadable-records");
        std::fs::create_dir_all(&root).unwrap();
        let elf = root.join("app.elf");
        std::fs::write(&elf, b"\x7fELF-directory").unwrap();
        let store = ArtifactStore::new(root.join("cache"));
        let artifact = store.capture_sync(input("a1", &elf, 10)).unwrap();
        let records = store.records_dir();
        let backup = root.join("records-backup");
        std::fs::rename(&records, &backup).unwrap();
        assert!(store.prune_sync().is_err());
        store.verify_snapshot_sync(&artifact).unwrap();
        std::fs::write(&records, b"not a directory").unwrap();
        assert!(store.prune_sync().is_err());
        store.verify_snapshot_sync(&artifact).unwrap();
        std::fs::remove_file(&records).unwrap();
        std::fs::rename(backup, records).unwrap();
        store.prune_sync().unwrap();
        store.verify_snapshot_sync(&artifact).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prune_preserves_records_and_snapshots_when_record_data_is_invalid() {
        let root = unique_dir("invalid-record");
        std::fs::create_dir_all(&root).unwrap();
        let elf = root.join("app.elf");
        let store = ArtifactStore::new(root.join("cache")).with_max_records(2);
        std::fs::write(&elf, b"\x7fELF-old").unwrap();
        let old = store.capture_sync(input("old", &elf, 10)).unwrap();
        std::fs::write(&elf, b"\x7fELF-new").unwrap();
        let new = store.capture_sync(input("new", &elf, 20)).unwrap();
        let store = store.with_max_records(1);
        let path = store.records_dir().join("new.json");
        let original = std::fs::read(&path).unwrap();
        let mut foreign = new.clone();
        foreign.schema_version = BUILD_ARTIFACT_SCHEMA_VERSION + 1;
        for invalid in [b"{".to_vec(), serde_json::to_vec(&foreign).unwrap()] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(store.list_records_sync().len(), 1);
            assert!(store.prune_sync().is_err());
            assert!(store.records_dir().join("old.json").is_file());
            assert!(path.is_file());
            store.verify_snapshot_sync(&old).unwrap();
            store.verify_snapshot_sync(&new).unwrap();
        }
        std::fs::write(path, original).unwrap();
        store.prune_sync().unwrap();
        assert!(!old.snapshot_elf_path.exists());
        store.verify_snapshot_sync(&new).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn enforces_cancel_deadline_post_open_byte_cap_paired_image_and_strict_symbol_jump() {
        let root = unique_dir("hardening");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let store = ArtifactStore::new(root.join("cache"));

        let elf_a = ws.join("app.elf");
        let img = ws.join("app.bin");
        std::fs::write(&elf_a, b"\x7fELF-A").unwrap();
        std::fs::write(&img, b"\x01\x02\x03\x04").unwrap();

        // 1. Pre-cancelled and expired-deadline captures must NOT commit any record to disk.
        let pre_cancelled = CancelToken::new();
        pre_cancelled.cancel();
        assert!(matches!(
            store.capture_with_budget_sync(input("cancelled-1", &elf_a, 10), &pre_cancelled, None),
            Err(PinaraError::Cancelled(_))
        ));
        let expired = Instant::now() - std::time::Duration::from_millis(1);
        assert!(matches!(
            store.capture_with_budget_sync(
                input("timedout-1", &elf_a, 11),
                &CancelToken::new(),
                Some(expired)
            ),
            Err(PinaraError::TimedOut(_))
        ));
        assert!(
            store.list_records_sync().is_empty(),
            "cancelled/timed-out capture must leave zero records"
        );

        // 2. Un-updated derived image (`updated_this_run = false`) without a prior paired record is rejected;
        //    after Build A records `(ELF_A, IMG_A)`, Build B (`ELF_B` with stale `IMG_A`, `updated_this_run = false`)
        //    is ALSO rejected, whereas a true no-op retry of `(ELF_A, IMG_A)` succeeds!
        let mut unpaid_first = input("unpaired-0", &elf_a, 15);
        unpaid_first.flash_image = Some(FlashImageCaptureInput {
            original_image_path: img.clone(),
            format: FlashImageFormat::RawBin,
            base_address: Some(0x0800_0000),
            updated_this_run: false,
        });
        assert!(store.capture_sync(unpaid_first).is_err());

        let mut build_a = input("build-a", &elf_a, 20);
        build_a.flash_image = Some(FlashImageCaptureInput {
            original_image_path: img.clone(),
            format: FlashImageFormat::RawBin,
            base_address: Some(0x0800_0000),
            updated_this_run: true,
        });
        let art_a = store.capture_sync(build_a).expect("Build A paired capture");

        // Build B links new ELF_B while IMG_A remains untouched (`updated_this_run = false` on retry): must fail!
        std::fs::write(&elf_a, b"\x7fELF-B-new").unwrap();
        let mut retry_b_stale = input("build-b-retry", &elf_a, 30);
        retry_b_stale.flash_image = Some(FlashImageCaptureInput {
            original_image_path: img.clone(),
            format: FlashImageFormat::RawBin,
            base_address: Some(0x0800_0000),
            updated_this_run: false,
        });
        assert!(
            store.capture_sync(retry_b_stale).is_err(),
            "must refuse binding new ELF_B with un-updated IMG_A"
        );
        assert_eq!(store.list_records_sync().len(), 1);
        assert_eq!(store.list_records_sync()[0].artifact_id, art_a.artifact_id);

        // Restoring ELF_A allows a true no-op incremental retry of `(ELF_A, IMG_A)` to reuse the verified pair.
        std::fs::write(&elf_a, b"\x7fELF-A").unwrap();
        let mut noop_a = input("build-a-noop", &elf_a, 40);
        noop_a.flash_image = Some(FlashImageCaptureInput {
            original_image_path: img.clone(),
            format: FlashImageFormat::RawBin,
            base_address: Some(0x0800_0000),
            updated_this_run: false,
        });
        assert!(store.capture_sync(noop_a).is_ok());

        // 3. Post-open byte limit enforcement (`read_file_bounded_sync`).
        assert!(read_file_bounded_sync(&elf_a, 3, None, None).is_err());

        // 4. Symbol jump: when hint file `main.c` exists but only references `g_value++`, never jump to
        //    the reference or line 1 — continue scanning workspace to find `state.c` line 3, or return `None`!
        let main_c = ws.join("main.c");
        let state_c = ws.join("state.c");
        std::fs::write(
            &main_c,
            "extern int g_value;\nvoid step(void) {\n    g_value++;\n}\n",
        )
        .unwrap();
        std::fs::write(&state_c, "/* state */\n\nvolatile int g_value = 9;\n").unwrap();
        let hint = SymbolSourceLocation {
            file: main_c.clone(),
            path_exists: true,
            line: None,
        };
        let found = locate_firmware_symbol_source_with_kind_sync(
            "g_value",
            Some(ElfSymbolKind::Object),
            Some(&hint),
            Some(&ws),
            None,
            &CancelToken::new(),
            None,
        );
        assert_eq!(found, Some((state_c, 3)));

        let missing = locate_firmware_symbol_source_with_kind_sync(
            "g_nonexistent_sym",
            Some(ElfSymbolKind::Object),
            Some(&hint),
            Some(&ws),
            None,
            &CancelToken::new(),
            None,
        );
        assert_eq!(missing, None, "must never silently fall back to line 1");

        let _ = std::fs::remove_dir_all(&root);
    }
}
