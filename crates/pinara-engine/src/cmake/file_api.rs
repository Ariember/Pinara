use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pinara_core::{
    CmakeArtifactModel, CmakeCompileCommandsStatus, CmakeCompileGroupModel, CmakeFileApiSnapshot,
    CmakeIncludePath, CmakeTargetModel, CmakeTargetType, CmakeToolchainEntry, FilePathKey,
    PINARA_FILE_API_CLIENT, PinaraError, is_elf_artifact_candidate, strip_windows_verbatim_prefix,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;

use crate::document_io::replace_file;

static QUERY_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

const INTERESTING_CACHE_KEYS: &[&str] = &[
    super::build::PRESET_CACHE_KEY,
    "IDF_TARGET",
    "CMAKE_BUILD_TYPE",
    "CMAKE_DEFAULT_BUILD_TYPE",
    "CMAKE_GENERATOR",
    "CMAKE_MAKE_PROGRAM",
    "CMAKE_TOOLCHAIN_FILE",
    "CMAKE_EXPORT_COMPILE_COMMANDS",
    "CMAKE_C_COMPILER",
    "CMAKE_CXX_COMPILER",
    "CMAKE_ASM_COMPILER",
];

/// Writes the stateful File API query at `<build_dir>/.cmake/api/v1/query/client-pinara/query.json`
/// atomically before invoking CMake configure.
pub async fn write_file_api_query(build_dir: &Path) -> Result<PathBuf, PinaraError> {
    let clean_build = strip_windows_verbatim_prefix(build_dir);
    let query_dir = clean_build
        .join(".cmake")
        .join("api")
        .join("v1")
        .join("query")
        .join(PINARA_FILE_API_CLIENT);
    tokio::fs::create_dir_all(&query_dir)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: query_dir.clone(),
            source,
        })?;

    let payload = json!({
        "requests": [
            { "kind": "codemodel", "version": 2 },
            { "kind": "toolchains", "version": 1 },
            { "kind": "cache", "version": 2 },
            { "kind": "cmakeFiles", "version": 1 }
        ]
    });
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|err| {
        PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.file_api_query_serialize_failed",
            err = err
        ))
    })?;

    let dest = query_dir.join("query.json");
    let seq = QUERY_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = query_dir.join(format!(
        ".query.json.pinara-tmp-{}-{seq}",
        std::process::id()
    ));

    let write_res: Result<(), std::io::Error> = async {
        let mut file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .await?;
        file.write_all(&bytes).await?;
        file.sync_all().await?;
        drop(file);
        Ok(())
    }
    .await;

    if let Err(source) = write_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(PinaraError::FileIo {
            path: tmp_path,
            source,
        });
    }

    let replace_res = {
        let src = tmp_path.clone();
        let dst = dest.clone();
        tokio::task::spawn_blocking(move || replace_file(&src, &dst))
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))
            .and_then(|inner| inner)
    };

    if let Err(source) = replace_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(PinaraError::FileIo { path: dest, source });
    }

    Ok(dest)
}

/// Strictly reads the latest CMake File API `index-*.json` matching `client-pinara`,
/// follows its referenced `codemodel-v2`, `target-*`, `toolchains-v1`, `cache-v2`, and
/// `cmakeFiles-v1` files, and verifies source/build directory identity.
///
/// Returns `Ok(None)` when the reply directory or an `index-*.json` does not exist yet.
pub async fn read_file_api_reply(
    source_dir: &Path,
    build_dir: &Path,
    configure_preset: Option<String>,
) -> Result<Option<CmakeFileApiSnapshot>, PinaraError> {
    let source_dir = strip_windows_verbatim_prefix(source_dir);
    let build_dir = strip_windows_verbatim_prefix(build_dir);
    tokio::task::spawn_blocking(move || {
        read_file_api_reply_sync(&source_dir, &build_dir, configure_preset)
    })
    .await
    .map_err(|err| {
        PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.file_api_read_task_failed",
            err = err
        ))
    })?
}

pub fn read_file_api_reply_sync(
    expected_source_dir: &Path,
    expected_build_dir: &Path,
    configure_preset: Option<String>,
) -> Result<Option<CmakeFileApiSnapshot>, PinaraError> {
    let expected_source = strip_windows_verbatim_prefix(expected_source_dir);
    let expected_build = strip_windows_verbatim_prefix(expected_build_dir);
    let requires_preset_marker = if let Some(name) = configure_preset.as_deref() {
        super::build::validate_cached_preset_sync(&expected_source, &expected_build, name, None)?
    } else {
        false
    };
    read_file_api_reply_for_checked_preset_sync(
        &expected_source,
        &expected_build,
        configure_preset,
        requires_preset_marker,
    )
}

pub(crate) fn read_file_api_reply_for_checked_preset_sync(
    expected_source: &Path,
    expected_build: &Path,
    configure_preset: Option<String>,
    requires_preset_marker: bool,
) -> Result<Option<CmakeFileApiSnapshot>, PinaraError> {
    let reply_dir = expected_build
        .join(".cmake")
        .join("api")
        .join("v1")
        .join("reply");

    if !reply_dir.is_dir() {
        return Ok(None);
    }

    let mut index_files: Vec<String> = Vec::new();
    let rd = std::fs::read_dir(&reply_dir).map_err(|source| PinaraError::FileIo {
        path: reply_dir.clone(),
        source,
    })?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("index-") && name.ends_with(".json") {
            index_files.push(name);
        }
    }
    index_files.sort();
    let Some(index_name) = index_files.pop() else {
        return Ok(None);
    };

    let index_path = reply_dir.join(&index_name);
    let index_raw = std::fs::read_to_string(&index_path).map_err(|source| PinaraError::FileIo {
        path: index_path.clone(),
        source,
    })?;
    let index_json: Value =
        serde_json::from_str(&index_raw).map_err(|err| PinaraError::CmakeFileApi {
            path: index_path.clone(),
            message: pinara_core::tr!("engine.cmake.file_api_index_parse_failed", err = err),
        })?;

    // Strictly verify client-pinara query reply (never blindly read arbitrary JSON in reply/)
    let client_reply = index_json
        .get("reply")
        .and_then(|r| r.get(PINARA_FILE_API_CLIENT))
        .and_then(|c| c.get("query.json"))
        .ok_or_else(|| PinaraError::CmakeFileApi {
            path: index_path.clone(),
            message: pinara_core::tr!(
                "engine.cmake.file_api_missing_client_reply",
                index = index_name,
                client = PINARA_FILE_API_CLIENT
            ),
        })?;

    if let Some(err_msg) = client_reply.get("error").and_then(Value::as_str) {
        return Err(PinaraError::CmakeFileApi {
            path: index_path,
            message: pinara_core::tr!("engine.cmake.file_api_query_error", err = err_msg),
        });
    }

    let responses = client_reply
        .get("responses")
        .and_then(Value::as_array)
        .ok_or_else(|| PinaraError::CmakeFileApi {
            path: index_path.clone(),
            message: pinara_core::tr!("engine.cmake.file_api_missing_responses").to_string(),
        })?;

    let mut warnings = Vec::new();
    let mut codemodel_file: Option<String> = None;
    let mut toolchains_file: Option<String> = None;
    let mut cache_file: Option<String> = None;
    let mut cmake_files_file: Option<String> = None;

    for resp in responses {
        if let Some(err_msg) = resp.get("error").and_then(Value::as_str) {
            warnings.push(pinara_core::tr!(
                "engine.cmake.file_api_object_warning",
                err = err_msg
            ));
            continue;
        }
        let kind = resp.get("kind").and_then(Value::as_str).unwrap_or_default();
        let json_file = resp
            .get("jsonFile")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (kind, json_file) {
            ("codemodel", Some(f)) => codemodel_file = Some(f),
            ("toolchains", Some(f)) => toolchains_file = Some(f),
            ("cache", Some(f)) => cache_file = Some(f),
            ("cmakeFiles", Some(f)) => cmake_files_file = Some(f),
            _ => {}
        }
    }

    let codemodel_rel = codemodel_file.ok_or_else(|| PinaraError::CmakeFileApi {
        path: index_path.clone(),
        message: pinara_core::tr!("engine.cmake.file_api_missing_codemodel").to_string(),
    })?;

    // Extract CMake metadata from index
    let cmake_version = index_json
        .pointer("/cmake/version/string")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let cmake_executable = index_json
        .pointer("/cmake/paths/cmake")
        .and_then(Value::as_str)
        .map(normalize_cmake_path);
    let generator_name = index_json
        .pointer("/cmake/generator/name")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let generator_multi_config = index_json
        .pointer("/cmake/generator/multiConfig")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Follow codemodel-v2 reference
    let codemodel_path = reply_dir.join(&codemodel_rel);
    let codemodel: RawCodemodelV2 = read_json_file(&codemodel_path)?;

    let reply_source = normalize_cmake_path(&codemodel.paths.source);
    let reply_build = normalize_cmake_path(&codemodel.paths.build);

    // Verify source and build directories match current workspace & preset build_dir
    if FilePathKey::from_path(&reply_source) != FilePathKey::from_path(expected_source) {
        return Err(PinaraError::CmakeFileApi {
            path: codemodel_path,
            message: pinara_core::tr!(
                "engine.cmake.file_api_source_dir_mismatch",
                reply = reply_source.display(),
                expected = expected_source.display()
            ),
        });
    }
    if FilePathKey::from_path(&reply_build) != FilePathKey::from_path(expected_build) {
        return Err(PinaraError::CmakeFileApi {
            path: codemodel_path,
            message: pinara_core::tr!(
                "engine.cmake.file_api_build_dir_mismatch",
                reply = reply_build.display(),
                expected = expected_build.display()
            ),
        });
    }

    let mut configurations = Vec::new();
    let mut targets = Vec::new();
    for cfg in codemodel.configurations {
        let cfg_name = if cfg.name.trim().is_empty() {
            "Default".to_string()
        } else {
            cfg.name.clone()
        };
        configurations.push(cfg_name.clone());

        for target_ref in cfg.targets {
            let target_path = reply_dir.join(&target_ref.json_file);
            let raw_target: RawTargetV2 = read_json_file(&target_path)?;
            targets.push(convert_raw_target(raw_target, &cfg_name, &reply_build));
        }
    }

    // Sort targets deterministically: executables first, then by name
    targets.sort_by(|a, b| {
        b.is_executable()
            .cmp(&a.is_executable())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.configuration.cmp(&b.configuration))
    });

    // Follow toolchains-v1 reference
    let toolchains = if let Some(tc_rel) = toolchains_file {
        let tc_path = reply_dir.join(tc_rel);
        match read_json_file::<RawToolchainsV1>(&tc_path) {
            Ok(raw_tc) => raw_tc
                .toolchains
                .into_iter()
                .map(|entry| CmakeToolchainEntry {
                    language: entry.language,
                    compiler_path: entry
                        .compiler
                        .path
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| normalize_cmake_path(&s)),
                    compiler_id: entry.compiler.id,
                    compiler_version: entry.compiler.version,
                    implicit_include_dirs: entry
                        .compiler
                        .implicit
                        .map(|imp| {
                            imp.include_directories
                                .into_iter()
                                .map(|d| normalize_cmake_path(&d))
                                .collect()
                        })
                        .unwrap_or_default(),
                })
                .collect(),
            Err(err) => {
                warnings.push(pinara_core::tr!(
                    "engine.cmake.file_api_toolchains_read_failed",
                    err = err
                ));
                Vec::new()
            }
        }
    } else {
        warnings.push(pinara_core::tr!("engine.cmake.file_api_missing_toolchains").to_string());
        Vec::new()
    };

    // Follow cache-v2 reference (extract key summary entries only)
    let mut cache_summary = BTreeMap::new();
    if let Some(cache_rel) = cache_file {
        let cache_path = reply_dir.join(cache_rel);
        match read_json_file::<RawCacheV2>(&cache_path) {
            Ok(raw_cache) => {
                for entry in raw_cache.entries {
                    if INTERESTING_CACHE_KEYS.contains(&entry.name.as_str()) {
                        cache_summary.insert(entry.name, entry.value);
                    }
                }
            }
            Err(err) => warnings.push(pinara_core::tr!(
                "engine.cmake.file_api_cache_read_failed",
                err = err
            )),
        }
    }

    if let Some(expected) = configure_preset.as_deref() {
        let owner = cache_summary.get(super::build::PRESET_CACHE_KEY);
        if owner.is_some_and(|owner| owner != expected)
            || (requires_preset_marker && owner.is_none())
        {
            return Err(PinaraError::CmakeFileApi {
                path: index_path,
                message: pinara_core::tr!(
                    "engine.cmake.file_api_preset_mismatch",
                    selected = expected
                ),
            });
        }
    }

    // Follow cmakeFiles-v1 reference
    let cmake_files = if let Some(cf_rel) = cmake_files_file {
        let cf_path = reply_dir.join(cf_rel);
        match read_json_file::<RawCmakeFilesV1>(&cf_path) {
            Ok(raw_cf) => raw_cf
                .inputs
                .into_iter()
                .filter(|inp| !inp.is_cmake && !inp.is_external)
                .map(|inp| inp.path)
                .collect(),
            Err(err) => {
                warnings.push(pinara_core::tr!(
                    "engine.cmake.file_api_cmake_files_read_failed",
                    err = err
                ));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let compile_commands = inspect_compile_commands_sync(&reply_build);
    if !compile_commands.exists {
        warnings
            .push(pinara_core::tr!("engine.cmake.file_api_missing_compile_commands").to_string());
    } else if !compile_commands.conflicting_files.is_empty() {
        warnings.push(pinara_core::tr!(
            "engine.cmake.file_api_conflicting_compile_commands",
            count = compile_commands.conflicting_files.len()
        ));
    }

    Ok(Some(CmakeFileApiSnapshot {
        client_name: PINARA_FILE_API_CLIENT.to_string(),
        index_file: index_name,
        cmake_version,
        cmake_executable,
        generator_name,
        generator_multi_config,
        source_dir: reply_source,
        build_dir: reply_build,
        configure_preset,
        configurations,
        targets,
        toolchains,
        cache_summary,
        cmake_files,
        compile_commands,
        warnings,
    }))
}

/// Inspects `<build_dir>/compile_commands.json` without editing it.
/// Detects duplicate conflicting compile commands for the same source file (Development Plan 6.2).
pub fn inspect_compile_commands_sync(build_dir: &Path) -> CmakeCompileCommandsStatus {
    let path = strip_windows_verbatim_prefix(build_dir).join("compile_commands.json");
    let meta = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        _ => return CmakeCompileCommandsStatus::missing(build_dir),
    };
    let byte_len = meta.len();

    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) => {
            return CmakeCompileCommandsStatus {
                path,
                exists: true,
                byte_len,
                entry_count: 0,
                conflicting_files: Vec::new(),
                parse_error: Some(pinara_core::tr!("engine.cmake.read_failed", err = err)),
            };
        }
    };

    let entries: Vec<RawCompileCommandEntry> = match serde_json::from_str(&raw) {
        Ok(list) => list,
        Err(err) => {
            return CmakeCompileCommandsStatus {
                path,
                exists: true,
                byte_len,
                entry_count: 0,
                conflicting_files: Vec::new(),
                parse_error: Some(pinara_core::tr!(
                    "engine.cmake.json_parse_failed",
                    err = err
                )),
            };
        }
    };

    let mut commands_by_file: HashMap<FilePathKey, (String, HashSet<String>)> = HashMap::new();
    for entry in &entries {
        let file_path = PathBuf::from(&entry.file);
        let full = if file_path.is_absolute() {
            file_path
        } else {
            PathBuf::from(&entry.directory).join(file_path)
        };
        let key = FilePathKey::from_path(&full);
        let normalized_cmd = entry
            .command
            .clone()
            .or_else(|| entry.arguments.as_ref().map(|args| args.join(" ")))
            .unwrap_or_default();
        let slot = commands_by_file
            .entry(key)
            .or_insert_with(|| (entry.file.clone(), HashSet::new()));
        slot.1.insert(normalized_cmd);
    }

    let mut conflicting_files: Vec<String> = commands_by_file
        .into_values()
        .filter(|(_, cmds)| cmds.len() > 1)
        .map(|(display, _)| display)
        .collect();
    conflicting_files.sort();

    CmakeCompileCommandsStatus {
        path,
        exists: true,
        byte_len,
        entry_count: entries.len(),
        conflicting_files,
        parse_error: None,
    }
}

fn convert_raw_target(raw: RawTargetV2, configuration: &str, build_dir: &Path) -> CmakeTargetModel {
    let target_type = CmakeTargetType::from_file_api_str(&raw.target_type);
    let defined_in = extract_definition_location(raw.backtrace, raw.backtrace_graph.as_ref());

    let artifacts: Vec<CmakeArtifactModel> = raw
        .artifacts
        .into_iter()
        .map(|art| {
            let rel_path = PathBuf::from(&art.path);
            let full_path = if rel_path.is_absolute() {
                normalize_cmake_path(&art.path)
            } else {
                strip_windows_verbatim_prefix(&build_dir.join(rel_path))
            };
            let exists_on_disk = full_path.is_file();
            let is_elf_candidate = is_elf_artifact_candidate(&full_path, &target_type);
            CmakeArtifactModel {
                relative_path: art.path,
                full_path,
                exists_on_disk,
                is_elf_candidate,
            }
        })
        .collect();

    let primary_artifact = artifacts
        .iter()
        .find(|a| a.is_elf_candidate)
        .or_else(|| artifacts.first())
        .cloned();

    let compile_groups = raw
        .compile_groups
        .into_iter()
        .map(|cg| CmakeCompileGroupModel {
            language: cg.language,
            defines: cg.defines.into_iter().map(|d| d.define).collect(),
            includes: cg
                .includes
                .into_iter()
                .map(|inc| CmakeIncludePath {
                    path: normalize_cmake_path(&inc.path),
                    is_system: inc.is_system,
                })
                .collect(),
            flags: cg
                .compile_command_fragments
                .into_iter()
                .map(|f| f.fragment.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            sysroot: cg.sysroot.map(|s| normalize_cmake_path(&s.path)),
            source_count: cg.source_indexes.len(),
        })
        .collect();

    let (link_language, link_flags) = match raw.link {
        Some(link) => (
            link.language,
            link.command_fragments
                .into_iter()
                .map(|f| f.fragment.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        None => (None, Vec::new()),
    };

    CmakeTargetModel {
        id: raw.id,
        name: raw.name,
        name_on_disk: raw.name_on_disk,
        target_type,
        configuration: configuration.to_string(),
        defined_in,
        artifacts,
        primary_artifact,
        sources: raw.sources.into_iter().map(|s| s.path).collect(),
        compile_groups,
        link_language,
        link_flags,
        dependency_ids: raw.dependencies.into_iter().map(|d| d.id).collect(),
    }
}

fn extract_definition_location(
    backtrace: Option<usize>,
    graph: Option<&RawBacktraceGraph>,
) -> Option<String> {
    let idx = backtrace?;
    let graph = graph?;
    let node = graph.nodes.get(idx)?;
    let file = graph.files.get(node.file)?;
    Some(match node.line {
        Some(line) => format!("{file}:{line}"),
        None => file.clone(),
    })
}

fn normalize_cmake_path(raw: &str) -> PathBuf {
    let normalized = if cfg!(windows) {
        raw.replace('/', "\\")
    } else {
        raw.to_string()
    };
    strip_windows_verbatim_prefix(Path::new(&normalized))
}

fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, PinaraError> {
    let raw = std::fs::read_to_string(path).map_err(|source| PinaraError::FileIo {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_str(&raw).map_err(|err| PinaraError::CmakeFileApi {
        path: path.to_path_buf(),
        message: pinara_core::tr!("engine.cmake.json_parse_failed", err = err),
    })
}

#[derive(Debug, Deserialize)]
struct RawCodemodelV2 {
    paths: RawCodemodelPaths,
    #[serde(default)]
    configurations: Vec<RawCodemodelConfig>,
}

#[derive(Debug, Deserialize)]
struct RawCodemodelPaths {
    source: String,
    build: String,
}

#[derive(Debug, Deserialize)]
struct RawCodemodelConfig {
    #[serde(default)]
    name: String,
    #[serde(default)]
    targets: Vec<RawCodemodelTargetRef>,
}

#[derive(Debug, Deserialize)]
struct RawCodemodelTargetRef {
    #[serde(rename = "jsonFile")]
    json_file: String,
}

#[derive(Debug, Deserialize)]
struct RawTargetV2 {
    id: String,
    name: String,
    #[serde(rename = "nameOnDisk")]
    name_on_disk: Option<String>,
    #[serde(rename = "type")]
    target_type: String,
    backtrace: Option<usize>,
    #[serde(rename = "backtraceGraph")]
    backtrace_graph: Option<RawBacktraceGraph>,
    #[serde(default)]
    artifacts: Vec<RawArtifact>,
    #[serde(default)]
    sources: Vec<RawSourceEntry>,
    #[serde(default, rename = "compileGroups")]
    compile_groups: Vec<RawCompileGroup>,
    link: Option<RawLinkInfo>,
    #[serde(default)]
    dependencies: Vec<RawDependency>,
}

#[derive(Debug, Deserialize)]
struct RawBacktraceGraph {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    nodes: Vec<RawBacktraceNode>,
}

#[derive(Debug, Deserialize)]
struct RawBacktraceNode {
    file: usize,
    line: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct RawArtifact {
    path: String,
}

#[derive(Debug, Deserialize)]
struct RawSourceEntry {
    path: String,
}

#[derive(Debug, Deserialize)]
struct RawCompileGroup {
    #[serde(default)]
    language: String,
    #[serde(default)]
    defines: Vec<RawDefine>,
    #[serde(default)]
    includes: Vec<RawInclude>,
    #[serde(default, rename = "compileCommandFragments")]
    compile_command_fragments: Vec<RawFragment>,
    sysroot: Option<RawSysroot>,
    #[serde(default, rename = "sourceIndexes")]
    source_indexes: Vec<usize>,
}

#[derive(Debug, Deserialize)]
struct RawDefine {
    define: String,
}

#[derive(Debug, Deserialize)]
struct RawInclude {
    path: String,
    #[serde(default, rename = "isSystem")]
    is_system: bool,
}

#[derive(Debug, Deserialize)]
struct RawFragment {
    fragment: String,
}

#[derive(Debug, Deserialize)]
struct RawSysroot {
    path: String,
}

#[derive(Debug, Deserialize)]
struct RawLinkInfo {
    language: Option<String>,
    #[serde(default, rename = "commandFragments")]
    command_fragments: Vec<RawFragment>,
}

#[derive(Debug, Deserialize)]
struct RawDependency {
    id: String,
}

#[derive(Debug, Deserialize)]
struct RawToolchainsV1 {
    #[serde(default)]
    toolchains: Vec<RawToolchainEntry>,
}

#[derive(Debug, Deserialize)]
struct RawToolchainEntry {
    language: String,
    compiler: RawCompilerInfo,
}

#[derive(Debug, Deserialize)]
struct RawCompilerInfo {
    id: Option<String>,
    path: Option<String>,
    version: Option<String>,
    implicit: Option<RawCompilerImplicit>,
}

#[derive(Debug, Deserialize)]
struct RawCompilerImplicit {
    #[serde(default, rename = "includeDirectories")]
    include_directories: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawCacheV2 {
    #[serde(default)]
    entries: Vec<RawCacheEntry>,
}

#[derive(Debug, Deserialize)]
struct RawCacheEntry {
    name: String,
    value: String,
}

#[derive(Debug, Deserialize)]
struct RawCmakeFilesV1 {
    #[serde(default)]
    inputs: Vec<RawCmakeFileInput>,
}

#[derive(Debug, Deserialize)]
struct RawCmakeFileInput {
    path: String,
    #[serde(default, rename = "isCMake")]
    is_cmake: bool,
    #[serde(default, rename = "isExternal")]
    is_external: bool,
}

#[derive(Debug, Deserialize)]
struct RawCompileCommandEntry {
    directory: String,
    file: String,
    command: Option<String>,
    arguments: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_fapi_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-fapi-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp fapi dir");
        dir
    }

    #[test]
    fn rejects_reply_without_client_pinara_or_with_mismatched_source_dir() {
        let root = unique_fapi_dir("mismatch");
        let src = root.join("src");
        let build = root.join("build");
        let reply = build.join(".cmake").join("api").join("v1").join("reply");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&reply).unwrap();

        // 1) Index without client-pinara reply must be rejected
        std::fs::write(
            reply.join("index-2026-12-09T07-00-00-0001.json"),
            r#"{"cmake":{"version":{"string":"4.4.2"},"generator":{"name":"Ninja","multiConfig":false}},"reply":{}}"#,
        )
        .unwrap();
        let err = read_file_api_reply_sync(&src, &build, Some("Debug".to_string()))
            .expect_err("must reject index without client-pinara");
        assert!(matches!(err, PinaraError::CmakeFileApi { .. }));

        // 2) Index pointing to a codemodel for a different source dir must be rejected
        let other_src = root.join("other-src");
        std::fs::write(
            reply.join("index-2026-12-09T07-00-01-0002.json"),
            serde_json::to_string(&json!({
                "cmake": {
                    "version": { "string": "4.4.2" },
                    "generator": { "name": "Ninja", "multiConfig": false }
                },
                "reply": {
                    "client-pinara": {
                        "query.json": {
                            "responses": [
                                { "kind": "codemodel", "jsonFile": "codemodel-v2-test.json" }
                            ]
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            reply.join("codemodel-v2-test.json"),
            serde_json::to_string(&json!({
                "paths": {
                    "source": other_src.to_string_lossy(),
                    "build": build.to_string_lossy()
                },
                "configurations": []
            }))
            .unwrap(),
        )
        .unwrap();

        let err = read_file_api_reply_sync(&src, &build, Some("Debug".to_string()))
            .expect_err("must reject mismatched source dir");
        assert!(err.to_string().contains("源码目录不匹配"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_conflicting_compile_commands_for_same_source_file() {
        let dir = unique_fapi_dir("compdb");
        let entries = json!([
            {
                "directory": dir.to_string_lossy(),
                "file": "main.c",
                "command": "arm-none-eabi-gcc -DDEBUG -c main.c"
            },
            {
                "directory": dir.to_string_lossy(),
                "file": "main.c",
                "command": "arm-none-eabi-gcc -DRELEASE -c main.c"
            }
        ]);
        std::fs::write(
            dir.join("compile_commands.json"),
            serde_json::to_string_pretty(&entries).unwrap(),
        )
        .unwrap();

        let status = inspect_compile_commands_sync(&dir);
        assert!(status.exists);
        assert_eq!(status.entry_count, 2);
        assert_eq!(status.conflicting_files, vec!["main.c"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
