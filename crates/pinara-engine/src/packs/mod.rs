use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use pinara_core::{
    CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION, CmsisPackCatalogEntry, CmsisPackIndex,
    DiscoveredPackRoot, FilePathKey, PackDeviceSpec, PackId, PackRootSource, PinaraError,
    compare_pack_versions, resolve_device_from_pdsc_bytes, strip_windows_verbatim_prefix,
};

use crate::persistence::current_unix_ms;
use crate::process::CancelToken;

const PACK_INDEX_CACHE_FILENAME: &str = "cmsis_packs_index.json";

/// Options controlling read-only CMSIS-Pack root resolution and Level-1 catalog caching (`T2-02`).
#[derive(Debug, Clone)]
pub struct PackIndexOptions {
    /// Highest-priority user-configured Pack root directories (`tools.toml`).
    pub user_pack_roots: Vec<PathBuf>,
    /// Explicit override for `CMSIS_PACK_ROOT` (reads host env when `None` and `include_system_roots` is true).
    pub cmsis_pack_root_env: Option<PathBuf>,
    /// `RTEPATH` entries extracted from Keil `<MDK_ROOT>\TOOLS.INI`.
    pub keil_rte_paths: Vec<PathBuf>,
    /// Discovered Keil MDK root directory (for fallback `<MDK_ROOT>\ARM\PACK`).
    pub keil_mdk_root: Option<PathBuf>,
    /// Whether to include host `CMSIS_PACK_ROOT` and `%LOCALAPPDATA%\Arm\Packs`.
    pub include_system_roots: bool,
    /// Optional explicit cache directory (`None` uses `%LOCALAPPDATA%\Pinara\cache` / `PINARA_CACHE_DIR`).
    pub cache_dir: Option<PathBuf>,
}

impl Default for PackIndexOptions {
    fn default() -> Self {
        Self {
            user_pack_roots: Vec::new(),
            cmsis_pack_root_env: None,
            keil_rte_paths: Vec::new(),
            keil_mdk_root: None,
            include_system_roots: true,
            cache_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedPdscDescriptor {
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    byte_len: u64,
    bytes: Arc<Vec<u8>>,
}

/// Thread-safe in-memory cache of raw `.pdsc` bytes for fast repeated Level-2 chip queries.
/// Always validates live filesystem metadata (`modified`, `created`, `byte_len`) before returning
/// cached bytes so in-place descriptor updates or deletions invalidate immediately (`T2-02` P2-4).
#[derive(Debug, Clone, Default)]
pub struct CmsisPackMemoryCache {
    pdsc_bytes: Arc<Mutex<HashMap<FilePathKey, CachedPdscDescriptor>>>,
}

impl CmsisPackMemoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read_pdsc_cached(
        &self,
        entry: &CmsisPackCatalogEntry,
    ) -> Result<Arc<Vec<u8>>, PinaraError> {
        let path_key = FilePathKey::from_path(&entry.pdsc_path);
        let meta = match std::fs::metadata(&entry.pdsc_path) {
            Ok(m) if m.is_file() => m,
            Ok(_) => {
                self.pdsc_bytes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&path_key);
                return Err(PinaraError::FileIo {
                    path: entry.pdsc_path.clone(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "pdsc path is not a regular file",
                    ),
                });
            }
            Err(source) => {
                self.pdsc_bytes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&path_key);
                return Err(PinaraError::FileIo {
                    path: entry.pdsc_path.clone(),
                    source,
                });
            }
        };

        let live_modified = meta.modified().ok();
        let live_created = meta.created().ok();
        let live_len = meta.len();

        if live_modified.is_some()
            && let Some(hit) = self
                .pdsc_bytes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&path_key)
                .filter(|cached| {
                    cached.modified == live_modified
                        && cached.created == live_created
                        && cached.byte_len == live_len
                })
                .map(|cached| Arc::clone(&cached.bytes))
        {
            return Ok(hit);
        }

        let bytes = std::fs::read(&entry.pdsc_path).map_err(|source| PinaraError::FileIo {
            path: entry.pdsc_path.clone(),
            source,
        })?;
        // Refresh metadata post-read so the cached stamp reflects the exact read snapshot.
        let post_meta = std::fs::metadata(&entry.pdsc_path).ok();
        let stamp_modified = post_meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .or(live_modified);
        let stamp_created = post_meta
            .as_ref()
            .and_then(|m| m.created().ok())
            .or(live_created);
        let stamp_len = bytes.len() as u64;

        let arc = Arc::new(bytes);
        let mut guard = self.pdsc_bytes.lock().unwrap_or_else(|e| e.into_inner());
        // Bound in-memory `.pdsc` cache to 32 active descriptors so large DFPs never bloat RAM.
        if guard.len() >= 32 && !guard.contains_key(&path_key) {
            guard.clear();
        }
        guard.insert(
            path_key,
            CachedPdscDescriptor {
                modified: stamp_modified,
                created: stamp_created,
                byte_len: stamp_len,
                bytes: Arc::clone(&arc),
            },
        );
        Ok(arc)
    }
}

/// Resolves the platform cache directory used for `cmsis_packs_index.json`.
pub fn default_pack_cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PINARA_CACHE_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::cache_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| std::env::temp_dir().join("pinara-cache"))
        .join("Pinara")
        .join("cache")
}

/// Resolves candidate CMSIS-Pack root directories in exact §2.1 priority order:
/// 1. User-specified directories (`UserConfigured`)
/// 2. `CMSIS_PACK_ROOT` environment variable (`CmsisPackRootEnv`)
/// 3. Keil `TOOLS.INI` `RTEPATH` (`KeilToolsIniRtePath`)
/// 4. `%LOCALAPPDATA%\Arm\Packs` (`LocalAppDataArmPacks`)
/// 5. `<MDK_ROOT>\ARM\Packs` and `<MDK_ROOT>\ARM\PACK` (`KeilMdkArmPack`)
pub fn collect_pack_search_roots(options: &PackIndexOptions) -> Vec<(PathBuf, PackRootSource)> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    let mut push_root = |path: PathBuf, source: PackRootSource| {
        if path.as_os_str().is_empty() || !path.is_absolute() || !path.is_dir() {
            return;
        }
        let clean = strip_windows_verbatim_prefix(&path);
        if seen.insert(FilePathKey::from_path(&clean)) {
            roots.push((clean, source));
        }
    };

    for dir in &options.user_pack_roots {
        push_root(dir.clone(), PackRootSource::UserConfigured);
    }

    if let Some(env_override) = &options.cmsis_pack_root_env {
        push_root(env_override.clone(), PackRootSource::CmsisPackRootEnv);
    } else if options.include_system_roots
        && let Some(env_val) = std::env::var_os("CMSIS_PACK_ROOT").filter(|v| !v.is_empty())
    {
        push_root(PathBuf::from(env_val), PackRootSource::CmsisPackRootEnv);
    }

    for rte in &options.keil_rte_paths {
        push_root(rte.clone(), PackRootSource::KeilToolsIniRtePath);
    }

    if options.include_system_roots
        && let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(dirs::data_local_dir)
    {
        push_root(
            local_app_data.join("Arm").join("Packs"),
            PackRootSource::LocalAppDataArmPacks,
        );
    }

    if let Some(mdk_root) = &options.keil_mdk_root {
        push_root(
            mdk_root.join("ARM").join("Packs"),
            PackRootSource::KeilMdkArmPack,
        );
        push_root(
            mdk_root.join("ARM").join("PACK"),
            PackRootSource::KeilMdkArmPack,
        );
    }

    roots
}

/// Asynchronously builds or refreshes the Level-1 CMSIS-Pack index on a background blocking thread.
pub async fn discover_cmsis_pack_index(
    options: PackIndexOptions,
    cancel: CancelToken,
) -> CmsisPackIndex {
    tokio::task::spawn_blocking(move || discover_cmsis_pack_index_sync(&options, &cancel))
        .await
        .unwrap_or_default()
}

/// Synchronously builds or refreshes the Level-1 CMSIS-Pack `.pdsc` directory index
/// (`<Vendor>/<PackName>/<Version>/*.pdsc`), consulting and updating the lightweight JSON cache.
///
/// Strictly walks at most 3 shallow directory levels and never parses XML during Level-1 indexing.
pub fn discover_cmsis_pack_index_sync(
    options: &PackIndexOptions,
    cancel: &CancelToken,
) -> CmsisPackIndex {
    if cancel.is_cancelled() {
        return CmsisPackIndex::empty();
    }

    let ordered_roots = collect_pack_search_roots(options);
    let cache_target = if let Some(ref dir) = options.cache_dir {
        Some((dir.clone(), dir.join(PACK_INDEX_CACHE_FILENAME)))
    } else if options.include_system_roots {
        let dir = default_pack_cache_dir();
        let file = dir.join(PACK_INDEX_CACHE_FILENAME);
        Some((dir, file))
    } else {
        None
    };

    let previous_cache = cache_target
        .as_ref()
        .and_then(|(_, cache_path)| load_cached_index_sync(cache_path));
    let mut prev_by_pdsc: HashMap<FilePathKey, CmsisPackCatalogEntry> = HashMap::new();
    if let Some(prev) = &previous_cache {
        for entry in &prev.entries {
            prev_by_pdsc.insert(FilePathKey::from_path(&entry.pdsc_path), entry.clone());
        }
    }

    let mut discovered_roots = Vec::with_capacity(ordered_roots.len());
    let mut entries = Vec::new();
    let mut seen_pdsc = HashSet::new();

    for (root_path, source) in ordered_roots {
        if cancel.is_cancelled() {
            break;
        }
        let dir_mtime_unix_ms = metadata_mtime_ms(&root_path);
        let before_count = entries.len();

        // Support pointing directly at an unpacked single-pack folder containing `*.pdsc`
        scan_direct_pdsc_in_version_dir(
            &root_path,
            None,
            None,
            None,
            &prev_by_pdsc,
            &mut seen_pdsc,
            &mut entries,
        );

        // Standard 3-level CMSIS-Pack layout: `<root>/<Vendor>/<PackName>/<Version>/*.pdsc`
        if let Ok(vendors) = std::fs::read_dir(&root_path) {
            for vendor_entry in vendors.flatten() {
                if cancel.is_cancelled() {
                    break;
                }
                let vendor_path = vendor_entry.path();
                let vendor_name = vendor_entry.file_name().to_string_lossy().into_owned();
                if vendor_name.starts_with('.') || !vendor_path.is_dir() {
                    continue;
                }

                let Ok(packs) = std::fs::read_dir(&vendor_path) else {
                    continue;
                };
                for pack_entry in packs.flatten() {
                    let pack_path = pack_entry.path();
                    let pack_name = pack_entry.file_name().to_string_lossy().into_owned();
                    if pack_name.starts_with('.') || !pack_path.is_dir() {
                        continue;
                    }

                    let Ok(versions) = std::fs::read_dir(&pack_path) else {
                        continue;
                    };
                    for ver_entry in versions.flatten() {
                        let ver_path = ver_entry.path();
                        let ver_name = ver_entry.file_name().to_string_lossy().into_owned();
                        if ver_name.starts_with('.') || !ver_path.is_dir() {
                            continue;
                        }
                        scan_direct_pdsc_in_version_dir(
                            &ver_path,
                            Some(&vendor_name),
                            Some(&pack_name),
                            Some(&ver_name),
                            &prev_by_pdsc,
                            &mut seen_pdsc,
                            &mut entries,
                        );
                    }
                }
            }
        }

        let pack_count = entries.len().saturating_sub(before_count);
        discovered_roots.push(DiscoveredPackRoot {
            path: root_path,
            source,
            pack_count,
            dir_mtime_unix_ms,
        });
    }

    // Sort deterministically by vendor, pack name, then descending semantic version.
    entries.sort_by(|a, b| {
        a.pack_id
            .vendor
            .cmp(&b.pack_id.vendor)
            .then_with(|| a.pack_id.name.cmp(&b.pack_id.name))
            .then_with(|| compare_pack_versions(&b.pack_id.version, &a.pack_id.version))
    });

    let cache_unchanged = previous_cache.as_ref().is_some_and(|prev| {
        prev.schema_version == CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION
            && prev.roots == discovered_roots
            && prev.entries == entries
    });

    let indexed_unix_ms = if cache_unchanged {
        previous_cache
            .as_ref()
            .map(|p| p.indexed_unix_ms)
            .unwrap_or_else(current_unix_ms)
    } else {
        current_unix_ms()
    };

    let fresh = CmsisPackIndex {
        schema_version: CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION,
        indexed_unix_ms,
        roots: discovered_roots,
        entries,
    };

    if let Some((ref cache_dir, ref cache_path)) = cache_target
        && !cancel.is_cancelled()
        && !cache_unchanged
        && (!fresh.roots.is_empty() || cache_path.is_file())
    {
        let _ = save_cached_index_sync(cache_dir, cache_path, &fresh);
    }

    fresh
}

/// Level-2 on-demand async lookup: parses only the matching `.pdsc` descriptor(s) for `chip_query`.
pub async fn resolve_chip_from_pack_index(
    index: CmsisPackIndex,
    chip_query: String,
    preferred_pack_ref: Option<String>,
    preferred_pname: Option<String>,
    mem_cache: Option<CmsisPackMemoryCache>,
) -> Result<Option<PackDeviceSpec>, PinaraError> {
    tokio::task::spawn_blocking(move || {
        resolve_chip_from_pack_index_sync(
            &index,
            &chip_query,
            preferred_pack_ref.as_deref(),
            preferred_pname.as_deref(),
            mem_cache.as_ref(),
        )
    })
    .await
    .map_err(|err| PinaraError::InvalidState(format!("pack device resolve task failed: {err}")))?
}

/// Level-2 on-demand synchronous lookup across `CmsisPackIndex`.
pub fn resolve_chip_from_pack_index_sync(
    index: &CmsisPackIndex,
    chip_query: &str,
    preferred_pack_ref: Option<&str>,
    preferred_pname: Option<&str>,
    mem_cache: Option<&CmsisPackMemoryCache>,
) -> Result<Option<PackDeviceSpec>, PinaraError> {
    let query = chip_query.trim();
    if query.is_empty() || index.entries.is_empty() {
        return Ok(None);
    }

    let parsed_pref = preferred_pack_ref.and_then(PackId::parse_pack_reference);
    let mut ordered = index.candidate_entries_for_chip(query);
    if let Some((ref pref_vendor, ref pref_name, ref pref_ver)) = parsed_pref {
        ordered.sort_by_key(|entry| {
            let exact_pkg = entry
                .pack_id
                .matches_vendor_and_name(pref_vendor, pref_name);
            let ver_ok = pref_ver
                .as_deref()
                .is_none_or(|v| entry.pack_id.matches_version_prefix(v));
            match (exact_pkg, ver_ok) {
                (true, true) => 0u8,
                (true, false) => 1u8,
                _ => 2u8,
            }
        });
    }

    for entry in ordered {
        let raw_bytes: Arc<Vec<u8>> = match mem_cache {
            Some(cache) => match cache.read_pdsc_cached(entry) {
                Ok(b) => b,
                Err(_) => continue,
            },
            None => match std::fs::read(&entry.pdsc_path) {
                Ok(b) => Arc::new(b),
                Err(_) => continue,
            },
        };

        if let Ok(Some(mut spec)) = resolve_device_from_pdsc_bytes(
            &raw_bytes,
            &entry.root_dir,
            &entry.pdsc_path,
            query,
            preferred_pname,
        ) {
            // Ensure directory-discovered version coordinate is preserved when `.pdsc` matches.
            if spec.pack_id.version == "0.0.0" && !entry.pack_id.version.is_empty() {
                spec.pack_id.version = entry.pack_id.version.clone();
            }
            return Ok(Some(spec));
        }
    }

    Ok(None)
}

fn scan_direct_pdsc_in_version_dir(
    ver_dir: &Path,
    vendor_hint: Option<&str>,
    pack_hint: Option<&str>,
    version_hint: Option<&str>,
    prev_by_pdsc: &HashMap<FilePathKey, CmsisPackCatalogEntry>,
    seen_pdsc: &mut HashSet<FilePathKey>,
    out: &mut Vec<CmsisPackCatalogEntry>,
) {
    let Ok(rd) = std::fs::read_dir(ver_dir) else {
        return;
    };
    for file_entry in rd.flatten() {
        let path = file_entry.path();
        let is_pdsc = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdsc"));
        if !is_pdsc {
            continue;
        }
        let Ok(meta) = file_entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let clean_pdsc = strip_windows_verbatim_prefix(&path);
        let key = FilePathKey::from_path(&clean_pdsc);
        if !seen_pdsc.insert(key.clone()) {
            continue;
        }

        let mtime_ms = system_time_to_ms(meta.modified().ok());
        let byte_len = meta.len();

        if let Some(cached) = prev_by_pdsc.get(&key)
            && cached.pdsc_mtime_unix_ms == mtime_ms
            && cached.pdsc_byte_len == byte_len
        {
            out.push(cached.clone());
            continue;
        }

        let stem = clean_pdsc
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (stem_vendor, stem_name) = stem.split_once('.').unwrap_or(("Unknown", stem.as_str()));

        let vendor = vendor_hint.unwrap_or(stem_vendor).to_string();
        let name = pack_hint.unwrap_or(stem_name).to_string();
        let version = version_hint.unwrap_or("0.0.0").to_string();
        let is_dfp =
            name.to_ascii_uppercase().contains("DFP") || stem.to_ascii_uppercase().contains("DFP");

        out.push(CmsisPackCatalogEntry {
            pack_id: PackId {
                vendor,
                name,
                version,
            },
            root_dir: strip_windows_verbatim_prefix(ver_dir),
            pdsc_path: clean_pdsc,
            pdsc_mtime_unix_ms: mtime_ms,
            pdsc_byte_len: byte_len,
            is_dfp,
        });
    }
}

fn metadata_mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| system_time_to_ms(Some(t)))
        .unwrap_or(0)
}

fn system_time_to_ms(time: Option<SystemTime>) -> u64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn load_cached_index_sync(cache_path: &Path) -> Option<CmsisPackIndex> {
    let raw = std::fs::read_to_string(cache_path).ok()?;
    let parsed: CmsisPackIndex = serde_json::from_str(&raw).ok()?;
    (parsed.schema_version == CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION).then_some(parsed)
}

fn save_cached_index_sync(
    cache_dir: &Path,
    cache_path: &Path,
    index: &CmsisPackIndex,
) -> Result<(), PinaraError> {
    use std::io::Write as _;
    std::fs::create_dir_all(cache_dir).map_err(|source| PinaraError::FileIo {
        path: cache_dir.to_path_buf(),
        source,
    })?;
    let bytes = serde_json::to_vec_pretty(index)
        .map_err(|err| PinaraError::InvalidState(format!("pack cache serialize failed: {err}")))?;
    let tmp = cache_dir.join(format!(
        ".{PACK_INDEX_CACHE_FILENAME}.tmp-{}-{}",
        std::process::id(),
        current_unix_ms()
    ));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)
        .map_err(|source| PinaraError::FileIo {
            path: tmp.clone(),
            source,
        })?;
    f.write_all(&bytes)
        .and_then(|_| f.sync_all())
        .map_err(|source| PinaraError::FileIo {
            path: tmp.clone(),
            source,
        })?;
    drop(f);
    if let Err(source) = crate::document_io::replace_file(&tmp, cache_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(PinaraError::FileIo {
            path: cache_path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_packs_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-packs-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp packs dir");
        dir
    }

    fn write_synthetic_f1_pack(root: &Path, version: &str, flash_hex: &str) -> PathBuf {
        let pack_dir = root.join("Keil").join("STM32F1xx_DFP").join(version);
        std::fs::create_dir_all(pack_dir.join("SVD")).unwrap();
        std::fs::create_dir_all(pack_dir.join("Flash")).unwrap();
        std::fs::write(pack_dir.join("SVD").join("STM32F103xx.svd"), "<device/>").unwrap();
        std::fs::write(pack_dir.join("Flash").join("STM32F10x_128.FLM"), b"\x7fELF").unwrap();
        let pdsc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package schemaVersion="1.7.2">
  <vendor>Keil</vendor>
  <name>STM32F1xx_DFP</name>
  <releases><release version="{version}"/></releases>
  <devices>
    <family Dfamily="STM32F1 Series" Dvendor="STMicroelectronics:13">
      <processor Dcore="Cortex-M3" DcoreVersion="r1p1" Dfpu="0" Dmpu="0" Dendian="Little-endian"/>
      <subFamily DsubFamily="STM32F103">
        <debug svd="SVD/STM32F103xx.svd"/>
        <device Dname="STM32F103C8">
          <memory id="IROM1" start="0x08000000" size="{flash_hex}" startup="1" default="1"/>
          <memory id="IRAM1" start="0x20000000" size="0x5000" init="0" default="1"/>
          <algorithm name="Flash/STM32F10x_128.FLM" start="0x08000000" size="0x20000" default="1"/>
        </device>
      </subFamily>
    </family>
  </devices>
</package>"#
        );
        let pdsc_path = pack_dir.join("Keil.STM32F1xx_DFP.pdsc");
        std::fs::write(&pdsc_path, pdsc).unwrap();
        pack_dir
    }

    #[test]
    fn pack_index_honors_root_priority_caches_level1_and_resolves_level2_on_demand() {
        let base = unique_packs_dir("l1-l2");
        let user_root = base.join("user_packs");
        let env_root = base.join("env_packs");
        let rte_root = base.join("rte_packs");
        let cache_dir = base.join("cache");
        std::fs::create_dir_all(&user_root).unwrap();
        std::fs::create_dir_all(&env_root).unwrap();
        std::fs::create_dir_all(&rte_root).unwrap();

        write_synthetic_f1_pack(&user_root, "2.3.0", "0x10000");
        write_synthetic_f1_pack(&rte_root, "2.4.1", "0x10000");

        let opts = PackIndexOptions {
            user_pack_roots: vec![user_root.clone()],
            cmsis_pack_root_env: Some(env_root.clone()),
            // Duplicate user_root in rte_paths must be deduplicated under UserConfigured!
            keil_rte_paths: vec![user_root.clone(), rte_root.clone()],
            keil_mdk_root: None,
            include_system_roots: false,
            cache_dir: Some(cache_dir.clone()),
        };

        let index = discover_cmsis_pack_index_sync(&opts, &CancelToken::new());
        assert_eq!(index.roots.len(), 3);
        assert_eq!(index.roots[0].source, PackRootSource::UserConfigured);
        assert_eq!(index.roots[1].source, PackRootSource::CmsisPackRootEnv);
        assert_eq!(index.roots[2].source, PackRootSource::KeilToolsIniRtePath);
        assert_eq!(index.total_pack_count(), 2);
        assert!(cache_dir.join(PACK_INDEX_CACHE_FILENAME).is_file());

        // Level-2 on-demand lookup matches CubeMX `STM32F103C8Tx` against Keil `STM32F103C8`
        // and prefers newer semantic version `2.4.1` over `2.3.0`.
        let mem_cache = CmsisPackMemoryCache::new();
        let chip = resolve_chip_from_pack_index_sync(
            &index,
            "STM32F103C8Tx",
            None,
            None,
            Some(&mem_cache),
        )
        .expect("resolve chip")
        .expect("must find STM32F103C8");
        assert_eq!(chip.pack_id.version, "2.4.1");
        assert_eq!(chip.processor.core, "Cortex-M3");
        assert_eq!(chip.total_default_flash_bytes(), 64 * 1024);
        assert_eq!(chip.total_default_ram_bytes(), 20 * 1024);
        assert!(chip.svd.as_ref().unwrap().resolved_path.is_some());
        assert!(chip.algorithms[0].resolved_path.is_some());

        // Adding a newer Pack version `2.10.0` refreshes the L1 cache automatically.
        write_synthetic_f1_pack(&env_root, "2.10.0", "0x10000");
        let refreshed = discover_cmsis_pack_index_sync(&opts, &CancelToken::new());
        assert_eq!(refreshed.total_pack_count(), 3);
        let best = refreshed
            .find_best_matching_pack("Keil", "STM32F1xx_DFP", None)
            .unwrap();
        assert_eq!(best.pack_id.version, "2.10.0");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn default_mdk_arm_packs_fallback_and_same_process_pdsc_cache_invalidation_on_replace_or_delete()
     {
        let base = unique_packs_dir("p23-p24");
        let mdk_root = base.join("Keil_v5");
        let empty_legacy_pack = mdk_root.join("ARM").join("PACK");
        let real_packs_dir = mdk_root.join("ARM").join("Packs");
        std::fs::create_dir_all(&empty_legacy_pack).unwrap();
        std::fs::create_dir_all(&real_packs_dir).unwrap();

        let pack_dir = write_synthetic_f1_pack(&real_packs_dir, "2.4.1", "0x10000");
        let pdsc_path = pack_dir.join("Keil.STM32F1xx_DFP.pdsc");
        std::fs::write(pack_dir.join("Flash").join("STM32F10x_512.FLM"), b"\x7fELF").unwrap();

        // P2-3: Without RTEPATH, CMSIS_PACK_ROOT, or user_pack_roots, `<MDK_ROOT>\ARM\Packs`
        // must be discovered by default even when `<MDK_ROOT>\ARM\PACK` also exists!
        let opts = PackIndexOptions {
            user_pack_roots: Vec::new(),
            cmsis_pack_root_env: None,
            keil_rte_paths: Vec::new(),
            keil_mdk_root: Some(mdk_root),
            include_system_roots: false,
            cache_dir: Some(base.join("cache")),
        };
        let index = discover_cmsis_pack_index_sync(&opts, &CancelToken::new());
        assert_eq!(index.total_pack_count(), 1);
        assert!(
            index
                .find_best_matching_pack("Keil", "STM32F1xx_DFP", Some("2.4"))
                .is_some()
        );

        // P2-4: Populate `CmsisPackMemoryCache` and then replace & delete `.pdsc` in the SAME
        // process WITHOUT re-running `discover_cmsis_pack_index_sync` (stale `index` metadata!).
        let mem_cache = CmsisPackMemoryCache::new();
        let initial =
            resolve_chip_from_pack_index_sync(&index, "STM32F103C8", None, None, Some(&mem_cache))
                .expect("initial resolve")
                .expect("STM32F103C8 present");
        assert_eq!(initial.total_default_flash_bytes(), 64 * 1024);
        assert_eq!(
            initial.algorithms[0].relative_path,
            "Flash/STM32F10x_128.FLM"
        );

        // Replace `.pdsc` at the exact same path with 512 KiB Flash + `STM32F10x_512.FLM`.
        let updated_pdsc = r#"<?xml version="1.0" encoding="UTF-8"?>
<package schemaVersion="1.7.2">
  <vendor>Keil</vendor>
  <name>STM32F1xx_DFP</name>
  <releases><release version="2.4.1"/></releases>
  <devices>
    <family Dfamily="STM32F1 Series" Dvendor="STMicroelectronics:13">
      <processor Dcore="Cortex-M3" DcoreVersion="r1p1" Dfpu="0" Dmpu="0" Dendian="Little-endian"/>
      <subFamily DsubFamily="STM32F103">
        <debug svd="SVD/STM32F103xx.svd"/>
        <device Dname="STM32F103C8">
          <memory id="IROM1" start="0x08000000" size="0x80000" startup="1" default="1"/>
          <memory id="IRAM1" start="0x20000000" size="0x10000" init="0" default="1"/>
          <algorithm name="Flash/STM32F10x_512.FLM" start="0x08000000" size="0x80000" default="1"/>
        </device>
      </subFamily>
    </family>
  </devices>
</package>"#;
        let tmp_pdsc = pack_dir.join(".pdsc.replace.tmp");
        std::fs::write(&tmp_pdsc, updated_pdsc).unwrap();
        crate::document_io::replace_file(&tmp_pdsc, &pdsc_path).unwrap();

        let after_replace =
            resolve_chip_from_pack_index_sync(&index, "STM32F103C8", None, None, Some(&mem_cache))
                .expect("resolve after replace")
                .expect("STM32F103C8 updated");
        assert_eq!(after_replace.total_default_flash_bytes(), 512 * 1024);
        assert_eq!(
            after_replace.algorithms[0].relative_path,
            "Flash/STM32F10x_512.FLM"
        );

        // Delete `.pdsc` on disk: cache must immediately evict and return `Ok(None)` before rescan!
        std::fs::remove_file(&pdsc_path).unwrap();
        let after_delete =
            resolve_chip_from_pack_index_sync(&index, "STM32F103C8", None, None, Some(&mem_cache))
                .expect("resolve after delete");
        assert!(
            after_delete.is_none(),
            "deleted .pdsc must not be served from stale memory cache"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
