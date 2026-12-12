use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pinara_core::{
    CmakeBuildPreset, CmakeCacheVariable, CmakeConfigurePreset, CmakePresetCatalog,
    CmakePresetConditionStatus, CmakePresetIssue, CmakePresetOrigin, FilePathKey,
    MinimalPresetPreview, MinimalPresetSpec, PinaraError, PresetIssueSeverity,
    strip_windows_verbatim_prefix,
};
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt as _;

use crate::document_io::replace_file;

static PRESET_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

const MAX_SUPPORTED_PRESET_VERSION: u32 = 10;

#[derive(Debug, Clone)]
struct RawPresetEntry {
    name: String,
    origin: CmakePresetOrigin,
    source_file: PathBuf,
    is_user_scope: bool,
    display_name: Option<String>,
    description: Option<String>,
    hidden: bool,
    inherits: Vec<String>,
    generator: Option<String>,
    binary_dir: Option<String>,
    toolchain_file: Option<String>,
    cache_variables: BTreeMap<String, Option<CmakeCacheVariable>>,
    environment: BTreeMap<String, Option<String>>,
    condition: Option<Value>,
}

#[derive(Debug, Clone)]
struct RawBuildPresetEntry {
    name: String,
    origin: CmakePresetOrigin,
    source_file: PathBuf,
    is_user_scope: bool,
    display_name: Option<String>,
    hidden: bool,
    inherits: Vec<String>,
    configure_preset: Option<String>,
    inherit_configure_environment: Option<bool>,
    environment: BTreeMap<String, Option<String>>,
    targets: Vec<String>,
    configuration: Option<String>,
    jobs: Option<u32>,
    clean_first: Option<bool>,
    verbose: Option<bool>,
    native_tool_options: Option<Vec<String>>,
    resolve_package_references: Option<String>,
    condition: Option<Value>,
}

/// Loads `CMakePresets.json` and `CMakeUserPresets.json` (plus any `include` chain)
/// in strictly read-only mode. Never invokes CMake or modifies files.
pub async fn load_cmake_presets(source_dir: &Path) -> Result<CmakePresetCatalog, PinaraError> {
    let source_dir = strip_windows_verbatim_prefix(source_dir);
    tokio::task::spawn_blocking(move || load_cmake_presets_sync(&source_dir))
        .await
        .map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.cmake.presets_read_task_failed",
                err = err
            ))
        })?
}

/// Loads `CMakePresets.json` / `CMakeUserPresets.json` sharing the exact child environment map
/// (`env_overrides`) used by `ResolvedGnuToolchain`, guaranteeing `$env{...}` expansion in
/// `binaryDir`, `toolchainFile`, and `condition` matches CMake's actual execution environment (`T2-03`).
pub async fn load_cmake_presets_with_env(
    source_dir: &Path,
    env_overrides: BTreeMap<String, String>,
) -> Result<CmakePresetCatalog, PinaraError> {
    let source_dir = strip_windows_verbatim_prefix(source_dir);
    tokio::task::spawn_blocking(move || {
        load_cmake_presets_sync_with_env(&source_dir, Some(&env_overrides))
    })
    .await
    .map_err(|err| {
        PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.presets_read_task_failed",
            err = err
        ))
    })?
}

pub fn load_cmake_presets_sync(source_dir: &Path) -> Result<CmakePresetCatalog, PinaraError> {
    load_cmake_presets_sync_with_env(source_dir, None)
}

pub fn load_cmake_presets_sync_with_env(
    source_dir: &Path,
    env_overrides: Option<&BTreeMap<String, String>>,
) -> Result<CmakePresetCatalog, PinaraError> {
    let clean_source = strip_windows_verbatim_prefix(source_dir);
    let mut catalog = CmakePresetCatalog::empty(&clean_source);

    let mut raw_configure: Vec<RawPresetEntry> = Vec::new();
    let mut raw_build: Vec<RawBuildPresetEntry> = Vec::new();
    let mut visited_files: HashSet<FilePathKey> = HashSet::new();

    if catalog.project_presets_path.is_file() {
        catalog.has_project_presets = true;
        let version = load_preset_file_recursive(
            &catalog.project_presets_path,
            &clean_source,
            false,
            CmakePresetOrigin::ProjectPresets,
            &mut visited_files,
            &mut raw_configure,
            &mut raw_build,
            &mut catalog.issues,
        );
        catalog.project_presets_version = version;
    }

    if catalog.user_presets_path.is_file() {
        catalog.has_user_presets = true;
        let version = load_preset_file_recursive(
            &catalog.user_presets_path,
            &clean_source,
            true,
            CmakePresetOrigin::UserPresets,
            &mut visited_files,
            &mut raw_configure,
            &mut raw_build,
            &mut catalog.issues,
        );
        catalog.user_presets_version = version;
    }

    // Index raw configure presets by exact name (detecting duplicates)
    let mut config_map: HashMap<String, usize> = HashMap::new();
    for (idx, entry) in raw_configure.iter().enumerate() {
        if let Some(&prev_idx) = config_map.get(&entry.name) {
            catalog.issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Error,
                file: entry.source_file.clone(),
                preset_name: Some(entry.name.clone()),
                message: pinara_core::tr!(
                    "engine.cmake.preset_duplicate_configure",
                    name = entry.name,
                    first_file = raw_configure[prev_idx].source_file.display()
                ),
            });
        } else {
            config_map.insert(entry.name.clone(), idx);
        }
    }

    let mut process_env: BTreeMap<String, String> = std::env::vars().collect();
    if let Some(overrides) = env_overrides {
        merge_env_map_platform(&mut process_env, overrides);
    }

    for idx in 0..raw_configure.len() {
        let resolved = resolve_configure_preset(
            idx,
            &raw_configure,
            &config_map,
            &clean_source,
            &process_env,
            &mut catalog.issues,
        );
        catalog.configure_presets.push(resolved);
    }

    let mut build_map: HashMap<String, usize> = HashMap::new();
    for (idx, entry) in raw_build.iter().enumerate() {
        if build_map.contains_key(&entry.name) {
            catalog.issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Warning,
                file: entry.source_file.clone(),
                preset_name: Some(entry.name.clone()),
                message: pinara_core::tr!("engine.cmake.preset_duplicate_build", name = entry.name),
            });
        } else {
            build_map.insert(entry.name.clone(), idx);
        }
    }

    for idx in 0..raw_build.len() {
        let resolved = resolve_build_preset(
            idx,
            &raw_build,
            &build_map,
            &catalog.configure_presets,
            &clean_source,
            &process_env,
            &mut catalog.issues,
        );
        catalog.build_presets.push(resolved);
    }

    Ok(catalog)
}

#[allow(clippy::too_many_arguments)]
fn load_preset_file_recursive(
    file_path: &Path,
    source_dir: &Path,
    is_user_scope: bool,
    origin: CmakePresetOrigin,
    visited: &mut HashSet<FilePathKey>,
    raw_configure: &mut Vec<RawPresetEntry>,
    raw_build: &mut Vec<RawBuildPresetEntry>,
    issues: &mut Vec<CmakePresetIssue>,
) -> Option<u32> {
    let clean_file = strip_windows_verbatim_prefix(file_path);
    let key = FilePathKey::from_path(&clean_file);
    if !visited.insert(key) {
        issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Error,
            file: clean_file,
            preset_name: None,
            message: pinara_core::tr!("engine.cmake.preset_include_cycle").to_string(),
        });
        return None;
    }

    let raw_text = match std::fs::read_to_string(&clean_file) {
        Ok(text) => text,
        Err(err) => {
            issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Error,
                file: clean_file,
                preset_name: None,
                message: pinara_core::tr!("engine.cmake.preset_read_file_failed", err = err),
            });
            return None;
        }
    };

    let root: Value = match serde_json::from_str(&raw_text) {
        Ok(v) => v,
        Err(err) => {
            issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Error,
                file: clean_file,
                preset_name: None,
                message: pinara_core::tr!("engine.cmake.preset_json_syntax_error", err = err),
            });
            return None;
        }
    };

    let Some(obj) = root.as_object() else {
        issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Error,
            file: clean_file,
            preset_name: None,
            message: pinara_core::tr!("engine.cmake.preset_root_must_be_object").to_string(),
        });
        return None;
    };

    let version = obj.get("version").and_then(Value::as_u64).map(|v| v as u32);
    match version {
        Some(v) if (1..=MAX_SUPPORTED_PRESET_VERSION).contains(&v) => {}
        Some(v) => {
            issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Warning,
                file: clean_file.clone(),
                preset_name: None,
                message: pinara_core::tr!(
                    "engine.cmake.preset_version_out_of_range",
                    version = v,
                    max = MAX_SUPPORTED_PRESET_VERSION
                ),
            });
        }
        None => {
            issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Error,
                file: clean_file.clone(),
                preset_name: None,
                message: pinara_core::tr!("engine.cmake.preset_missing_version").to_string(),
            });
        }
    }

    // Process `include` array (CMakePresets version >= 4)
    if let Some(includes) = obj.get("include").and_then(Value::as_array) {
        let base_dir = clean_file.parent().unwrap_or(source_dir);
        for inc in includes {
            if let Some(inc_str) = inc.as_str() {
                let expanded_inc = expand_include_path(inc_str, source_dir, base_dir);
                let inc_path = if Path::new(&expanded_inc).is_absolute() {
                    PathBuf::from(expanded_inc)
                } else {
                    base_dir.join(expanded_inc)
                };
                if !inc_path.is_file() {
                    issues.push(CmakePresetIssue {
                        severity: PresetIssueSeverity::Error,
                        file: clean_file.clone(),
                        preset_name: None,
                        message: pinara_core::tr!(
                            "engine.cmake.preset_include_missing",
                            path = inc_path.display()
                        ),
                    });
                } else {
                    let _ = load_preset_file_recursive(
                        &inc_path,
                        source_dir,
                        is_user_scope,
                        CmakePresetOrigin::IncludedFile {
                            path: strip_windows_verbatim_prefix(&inc_path),
                        },
                        visited,
                        raw_configure,
                        raw_build,
                        issues,
                    );
                }
            }
        }
    }

    if let Some(presets) = obj.get("configurePresets").and_then(Value::as_array) {
        for item in presets {
            if let Some(entry) =
                parse_raw_configure_preset(item, &clean_file, is_user_scope, origin.clone(), issues)
            {
                raw_configure.push(entry);
            }
        }
    }

    if let Some(presets) = obj.get("buildPresets").and_then(Value::as_array) {
        for item in presets {
            if let Some(entry) =
                parse_raw_build_preset(item, &clean_file, is_user_scope, origin.clone(), issues)
            {
                raw_build.push(entry);
            }
        }
    }

    version
}

fn expand_include_path(raw: &str, source_dir: &Path, file_dir: &Path) -> String {
    let mut s = raw.to_string();
    s = s.replace("${sourceDir}", &source_dir.to_string_lossy());
    s = s.replace("${fileDir}", &file_dir.to_string_lossy());
    s = s.replace("${dollar}", "$");
    s
}

fn parse_raw_configure_preset(
    item: &Value,
    source_file: &Path,
    is_user_scope: bool,
    origin: CmakePresetOrigin,
    issues: &mut Vec<CmakePresetIssue>,
) -> Option<RawPresetEntry> {
    let Some(obj) = item.as_object() else {
        issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Error,
            file: source_file.to_path_buf(),
            preset_name: None,
            message: pinara_core::tr!("engine.cmake.preset_configure_non_object").to_string(),
        });
        return None;
    };

    let Some(name) = obj.get("name").and_then(Value::as_str).map(str::to_string) else {
        issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Error,
            file: source_file.to_path_buf(),
            preset_name: None,
            message: pinara_core::tr!("engine.cmake.preset_configure_missing_name").to_string(),
        });
        return None;
    };

    let inherits = parse_string_or_array(obj.get("inherits"));
    let mut cache_variables = BTreeMap::new();
    if let Some(vars) = obj.get("cacheVariables").and_then(Value::as_object) {
        for (k, v) in vars {
            cache_variables.insert(k.clone(), parse_cache_var_value(v));
        }
    }

    let mut environment = BTreeMap::new();
    if let Some(env_obj) = obj.get("environment").and_then(Value::as_object) {
        for (k, v) in env_obj {
            if v.is_null() {
                environment.insert(k.clone(), None);
            } else if let Some(s) = v.as_str() {
                environment.insert(k.clone(), Some(s.to_string()));
            }
        }
    }

    Some(RawPresetEntry {
        name,
        origin,
        source_file: source_file.to_path_buf(),
        is_user_scope,
        display_name: obj
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_string),
        description: obj
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        hidden: obj.get("hidden").and_then(Value::as_bool).unwrap_or(false),
        inherits,
        generator: obj
            .get("generator")
            .and_then(Value::as_str)
            .map(str::to_string),
        binary_dir: obj
            .get("binaryDir")
            .and_then(Value::as_str)
            .map(str::to_string),
        toolchain_file: obj
            .get("toolchainFile")
            .and_then(Value::as_str)
            .map(str::to_string),
        cache_variables,
        environment,
        condition: obj.get("condition").cloned(),
    })
}

fn parse_raw_build_preset(
    item: &Value,
    source_file: &Path,
    is_user_scope: bool,
    origin: CmakePresetOrigin,
    issues: &mut Vec<CmakePresetIssue>,
) -> Option<RawBuildPresetEntry> {
    let obj = item.as_object()?;
    let Some(name) = obj.get("name").and_then(Value::as_str).map(str::to_string) else {
        issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Warning,
            file: source_file.to_path_buf(),
            preset_name: None,
            message: pinara_core::tr!("engine.cmake.preset_build_missing_name").to_string(),
        });
        return None;
    };

    let mut environment = BTreeMap::new();
    if let Some(env_obj) = obj.get("environment").and_then(Value::as_object) {
        for (k, v) in env_obj {
            if v.is_null() {
                environment.insert(k.clone(), None);
            } else if let Some(s) = v.as_str() {
                environment.insert(k.clone(), Some(s.to_string()));
            }
        }
    }

    let native_tool_options = obj
        .get("nativeToolOptions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });

    Some(RawBuildPresetEntry {
        name,
        origin,
        source_file: source_file.to_path_buf(),
        is_user_scope,
        display_name: obj
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_string),
        hidden: obj.get("hidden").and_then(Value::as_bool).unwrap_or(false),
        inherits: parse_string_or_array(obj.get("inherits")),
        configure_preset: obj
            .get("configurePreset")
            .and_then(Value::as_str)
            .map(str::to_string),
        inherit_configure_environment: obj
            .get("inheritConfigureEnvironment")
            .and_then(Value::as_bool),
        environment,
        targets: parse_string_or_array(obj.get("targets")),
        configuration: obj
            .get("configuration")
            .and_then(Value::as_str)
            .map(str::to_string),
        jobs: obj
            .get("jobs")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        clean_first: obj.get("cleanFirst").and_then(Value::as_bool),
        verbose: obj.get("verbose").and_then(Value::as_bool),
        native_tool_options,
        resolve_package_references: obj
            .get("resolvePackageReferences")
            .and_then(Value::as_str)
            .map(str::to_string),
        condition: obj.get("condition").cloned(),
    })
}

fn parse_string_or_array(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_cache_var_value(v: &Value) -> Option<CmakeCacheVariable> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(CmakeCacheVariable {
            value: Some(s.clone()),
            var_type: None,
        }),
        Value::Bool(b) => Some(CmakeCacheVariable {
            value: Some(if *b { "ON" } else { "OFF" }.to_string()),
            var_type: Some("BOOL".to_string()),
        }),
        Value::Object(map) => {
            let var_type = map.get("type").and_then(Value::as_str).map(str::to_string);
            let value = match map.get("value") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Bool(b)) => Some(if *b { "ON" } else { "OFF" }.to_string()),
                _ => None,
            };
            Some(CmakeCacheVariable { value, var_type })
        }
        _ => None,
    }
}

#[derive(Default)]
struct MergedRawConfigure {
    inherits_chain: Vec<String>,
    generator: Option<String>,
    binary_dir: Option<String>,
    toolchain_file: Option<String>,
    cache_variables: BTreeMap<String, Option<CmakeCacheVariable>>,
    environment: BTreeMap<String, Option<String>>,
    conditions: Vec<Value>,
}

fn resolve_configure_preset(
    idx: usize,
    all: &[RawPresetEntry],
    map: &HashMap<String, usize>,
    source_dir: &Path,
    process_env: &BTreeMap<String, String>,
    catalog_issues: &mut Vec<CmakePresetIssue>,
) -> CmakeConfigurePreset {
    let entry = &all[idx];
    let mut merged = MergedRawConfigure::default();
    let mut visiting = HashSet::new();
    let mut preset_issues = Vec::new();

    collect_configure_inheritance(
        idx,
        all,
        map,
        &mut visiting,
        &mut merged,
        &mut preset_issues,
        catalog_issues,
    );

    let file_dir = entry.source_file.parent().unwrap_or(source_dir);
    let macro_ctx = MacroContext {
        source_dir,
        file_dir,
        preset_name: &entry.name,
        generator: merged.generator.as_deref(),
        preset_env: &merged.environment,
        process_env,
    };

    // Expand environment values first so subsequent fields can reference $env{...}
    let mut expanded_env = BTreeMap::new();
    for (k, v) in &merged.environment {
        let expanded = v
            .as_ref()
            .map(|raw| expand_macros(raw, &macro_ctx, &mut preset_issues));
        expanded_env.insert(k.clone(), expanded);
    }

    let macro_ctx = MacroContext {
        source_dir,
        file_dir,
        preset_name: &entry.name,
        generator: merged.generator.as_deref(),
        preset_env: &expanded_env,
        process_env,
    };

    let binary_dir_raw = merged.binary_dir.clone();
    let binary_dir = binary_dir_raw.as_deref().map(|raw| {
        let expanded = expand_macros(raw, &macro_ctx, &mut preset_issues);
        resolve_preset_path(source_dir, &expanded)
    });

    // toolchainFile can also be set via cacheVariables.CMAKE_TOOLCHAIN_FILE
    let toolchain_file_raw = merged.toolchain_file.clone().or_else(|| {
        merged
            .cache_variables
            .get("CMAKE_TOOLCHAIN_FILE")
            .and_then(|opt| opt.as_ref())
            .and_then(|cv| cv.value.clone())
    });
    let toolchain_file = toolchain_file_raw.as_deref().map(|raw| {
        let expanded = expand_macros(raw, &macro_ctx, &mut preset_issues);
        resolve_preset_path(source_dir, &expanded)
    });

    let mut expanded_cache = BTreeMap::new();
    for (k, maybe_var) in &merged.cache_variables {
        if let Some(cv) = maybe_var {
            let expanded_val = cv
                .value
                .as_deref()
                .map(|raw| expand_macros(raw, &macro_ctx, &mut preset_issues));
            expanded_cache.insert(
                k.clone(),
                CmakeCacheVariable {
                    value: expanded_val,
                    var_type: cv.var_type.clone(),
                },
            );
        }
    }

    let condition_status = evaluate_conditions(&merged.conditions, &macro_ctx);

    if !entry.hidden && binary_dir.is_none() {
        preset_issues
            .push(pinara_core::tr!("engine.cmake.preset_missing_binary_dir_issue").to_string());
    }

    CmakeConfigurePreset {
        name: entry.name.clone(),
        display_name: entry.display_name.clone(),
        description: entry.description.clone(),
        hidden: entry.hidden,
        origin: entry.origin.clone(),
        source_file: entry.source_file.clone(),
        inherits_chain: merged.inherits_chain,
        generator: merged.generator,
        binary_dir_raw,
        binary_dir,
        toolchain_file_raw,
        toolchain_file,
        cache_variables: expanded_cache,
        environment: expanded_env,
        condition_status,
        issues: preset_issues,
    }
}

fn collect_configure_inheritance(
    idx: usize,
    all: &[RawPresetEntry],
    map: &HashMap<String, usize>,
    visiting: &mut HashSet<usize>,
    merged: &mut MergedRawConfigure,
    preset_issues: &mut Vec<String>,
    catalog_issues: &mut Vec<CmakePresetIssue>,
) {
    let entry = &all[idx];
    if !visiting.insert(idx) {
        let msg = pinara_core::tr!("engine.cmake.preset_configure_cycle", name = entry.name);
        preset_issues.push(msg.clone());
        catalog_issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Error,
            file: entry.source_file.clone(),
            preset_name: Some(entry.name.clone()),
            message: msg,
        });
        return;
    }

    // Per CMake specification: earlier parents in `inherits` have higher priority than later ones;
    // iterating in reverse lets earlier parents override later parents, and self overrides all.
    for parent_name in entry.inherits.iter().rev() {
        if let Some(&parent_idx) = map.get(parent_name) {
            let parent = &all[parent_idx];
            if !entry.is_user_scope && parent.is_user_scope {
                let msg = pinara_core::tr!(
                    "engine.cmake.preset_cannot_inherit_user",
                    name = entry.name,
                    parent = parent_name
                );
                preset_issues.push(msg.clone());
                catalog_issues.push(CmakePresetIssue {
                    severity: PresetIssueSeverity::Error,
                    file: entry.source_file.clone(),
                    preset_name: Some(entry.name.clone()),
                    message: msg,
                });
                continue;
            }
            collect_configure_inheritance(
                parent_idx,
                all,
                map,
                visiting,
                merged,
                preset_issues,
                catalog_issues,
            );
            if !merged.inherits_chain.contains(parent_name) {
                merged.inherits_chain.push(parent_name.clone());
            }
        } else {
            let msg = pinara_core::tr!(
                "engine.cmake.preset_parent_not_found",
                name = entry.name,
                parent = parent_name
            );
            preset_issues.push(msg.clone());
            catalog_issues.push(CmakePresetIssue {
                severity: PresetIssueSeverity::Error,
                file: entry.source_file.clone(),
                preset_name: Some(entry.name.clone()),
                message: msg,
            });
        }
    }

    if let Some(g) = &entry.generator {
        merged.generator = Some(g.clone());
    }
    if let Some(b) = &entry.binary_dir {
        merged.binary_dir = Some(b.clone());
    }
    if let Some(tc) = &entry.toolchain_file {
        merged.toolchain_file = Some(tc.clone());
    }
    for (k, v) in &entry.cache_variables {
        merged.cache_variables.insert(k.clone(), v.clone());
    }
    for (k, v) in &entry.environment {
        merged.environment.insert(k.clone(), v.clone());
    }
    if let Some(cond) = &entry.condition {
        merged.conditions.push(cond.clone());
    }

    visiting.remove(&idx);
}

#[derive(Default)]
struct MergedRawBuild {
    configure_preset: Option<String>,
    inherit_configure_environment: Option<bool>,
    environment: BTreeMap<String, Option<String>>,
    targets: Vec<String>,
    configuration: Option<String>,
    jobs: Option<u32>,
    clean_first: Option<bool>,
    verbose: Option<bool>,
    native_tool_options: Option<Vec<String>>,
    resolve_package_references: Option<String>,
    conditions: Vec<Value>,
}

#[allow(clippy::too_many_arguments)]
fn resolve_build_preset(
    idx: usize,
    all: &[RawBuildPresetEntry],
    map: &HashMap<String, usize>,
    resolved_configure: &[CmakeConfigurePreset],
    source_dir: &Path,
    process_env: &BTreeMap<String, String>,
    catalog_issues: &mut Vec<CmakePresetIssue>,
) -> CmakeBuildPreset {
    let entry = &all[idx];
    let mut merged = MergedRawBuild::default();
    let mut visiting = HashSet::new();

    collect_build_inheritance(idx, all, map, &mut visiting, &mut merged, catalog_issues);

    let inherit_configure_environment = merged.inherit_configure_environment.unwrap_or(true);
    let assoc_cfg = merged
        .configure_preset
        .as_deref()
        .and_then(|cp| resolved_configure.iter().find(|c| c.name == cp));
    let assoc_generator = assoc_cfg.and_then(|c| c.generator.as_deref());

    // Per CMake Build Preset rules: when `inheritConfigureEnvironment` is true (default),
    // start from the associated `configurePreset`'s resolved environment, then overlay the
    // `buildPreset`'s inherited environment (expanding `$env{...}` against the merged base!).
    let mut base_env: BTreeMap<String, Option<String>> = if inherit_configure_environment {
        assoc_cfg.map(|c| c.environment.clone()).unwrap_or_default()
    } else {
        BTreeMap::new()
    };

    let file_dir = entry.source_file.parent().unwrap_or(source_dir);
    let mut build_issues = Vec::new();
    for (k, opt_raw) in &merged.environment {
        let expanded_val = opt_raw.as_ref().map(|raw| {
            let ctx = MacroContext {
                source_dir,
                file_dir,
                preset_name: &entry.name,
                generator: assoc_generator,
                preset_env: &base_env,
                process_env,
            };
            expand_macros(raw, &ctx, &mut build_issues)
        });
        if cfg!(windows) {
            let stale: Vec<String> = base_env
                .keys()
                .filter(|ek| ek.eq_ignore_ascii_case(k) && ek.as_str() != k.as_str())
                .cloned()
                .collect();
            for ek in stale {
                base_env.remove(&ek);
            }
        }
        base_env.insert(k.clone(), expanded_val);
    }

    let macro_ctx = MacroContext {
        source_dir,
        file_dir,
        preset_name: &entry.name,
        generator: assoc_generator,
        preset_env: &base_env,
        process_env,
    };
    let targets = merged
        .targets
        .into_iter()
        .map(|t| expand_macros(&t, &macro_ctx, &mut build_issues))
        .collect();
    let configuration = merged
        .configuration
        .map(|c| expand_macros(&c, &macro_ctx, &mut build_issues));
    let native_tool_options = merged
        .native_tool_options
        .unwrap_or_default()
        .into_iter()
        .map(|opt| expand_macros(&opt, &macro_ctx, &mut build_issues))
        .collect();
    let condition_status = evaluate_conditions(&merged.conditions, &macro_ctx);

    CmakeBuildPreset {
        name: entry.name.clone(),
        display_name: entry.display_name.clone(),
        hidden: entry.hidden,
        configure_preset: merged.configure_preset,
        targets,
        configuration,
        inherit_configure_environment,
        environment: base_env,
        jobs: merged.jobs,
        clean_first: merged.clean_first.unwrap_or(false),
        verbose: merged.verbose.unwrap_or(false),
        native_tool_options,
        resolve_package_references: merged.resolve_package_references,
        origin: entry.origin.clone(),
        condition_status,
    }
}

fn collect_build_inheritance(
    idx: usize,
    all: &[RawBuildPresetEntry],
    map: &HashMap<String, usize>,
    visiting: &mut HashSet<usize>,
    merged: &mut MergedRawBuild,
    catalog_issues: &mut Vec<CmakePresetIssue>,
) {
    let entry = &all[idx];
    if !visiting.insert(idx) {
        catalog_issues.push(CmakePresetIssue {
            severity: PresetIssueSeverity::Error,
            file: entry.source_file.clone(),
            preset_name: Some(entry.name.clone()),
            message: pinara_core::tr!("engine.cmake.preset_build_cycle", name = entry.name),
        });
        return;
    }

    for parent_name in entry.inherits.iter().rev() {
        if let Some(&parent_idx) = map.get(parent_name) {
            let parent = &all[parent_idx];
            if !entry.is_user_scope && parent.is_user_scope {
                continue;
            }
            collect_build_inheritance(parent_idx, all, map, visiting, merged, catalog_issues);
        }
    }

    if let Some(cp) = &entry.configure_preset {
        merged.configure_preset = Some(cp.clone());
    }
    if let Some(inh) = entry.inherit_configure_environment {
        merged.inherit_configure_environment = Some(inh);
    }
    for (k, v) in &entry.environment {
        merged.environment.insert(k.clone(), v.clone());
    }
    if !entry.targets.is_empty() {
        merged.targets = entry.targets.clone();
    }
    if let Some(cfg) = &entry.configuration {
        merged.configuration = Some(cfg.clone());
    }
    if let Some(jobs) = entry.jobs {
        merged.jobs = Some(jobs);
    }
    if let Some(cf) = entry.clean_first {
        merged.clean_first = Some(cf);
    }
    if let Some(vb) = entry.verbose {
        merged.verbose = Some(vb);
    }
    if let Some(opts) = &entry.native_tool_options {
        merged.native_tool_options = Some(opts.clone());
    }
    if let Some(rpr) = &entry.resolve_package_references {
        merged.resolve_package_references = Some(rpr.clone());
    }
    if let Some(cond) = &entry.condition {
        merged.conditions.push(cond.clone());
    }
    visiting.remove(&idx);
}

struct MacroContext<'a> {
    source_dir: &'a Path,
    file_dir: &'a Path,
    preset_name: &'a str,
    generator: Option<&'a str>,
    preset_env: &'a BTreeMap<String, Option<String>>,
    process_env: &'a BTreeMap<String, String>,
}

fn host_system_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "Darwin"
    } else {
        "Linux"
    }
}

fn path_list_sep() -> &'static str {
    if cfg!(windows) { ";" } else { ":" }
}

fn expand_macros(raw: &str, ctx: &MacroContext<'_>, issues: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(dollar_idx) = rest.find('$') {
        out.push_str(&rest[..dollar_idx]);
        let after = &rest[dollar_idx..];

        if let Some(after_brace) = after.strip_prefix("${") {
            if let Some(end) = after_brace.find('}') {
                let key = &after_brace[..end];
                let replacement = match key {
                    "sourceDir" => Some(ctx.source_dir.to_string_lossy().into_owned()),
                    "sourceParentDir" => Some(
                        ctx.source_dir
                            .parent()
                            .unwrap_or(ctx.source_dir)
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    "sourceDirName" => Some(
                        ctx.source_dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                    "presetName" => Some(ctx.preset_name.to_string()),
                    "generator" => Some(ctx.generator.unwrap_or_default().to_string()),
                    "hostSystemName" => Some(host_system_name().to_string()),
                    "fileDir" => Some(ctx.file_dir.to_string_lossy().into_owned()),
                    "dollar" => Some("$".to_string()),
                    "pathListSep" => Some(path_list_sep().to_string()),
                    _ => None,
                };
                if let Some(val) = replacement {
                    out.push_str(&val);
                } else {
                    let literal = format!("${{{key}}}");
                    issues.push(pinara_core::tr!(
                        "engine.cmake.preset_unknown_macro",
                        macro = literal
                    ));
                    out.push_str(&literal);
                }
                rest = &after_brace[end + 1..];
                continue;
            }
        } else if let Some(after_env) = after.strip_prefix("$env{") {
            if let Some(end) = after_env.find('}') {
                let var_name = &after_env[..end];
                let val = lookup_env_value(var_name, ctx.preset_env, ctx.process_env);
                out.push_str(&val);
                rest = &after_env[end + 1..];
                continue;
            }
        } else if let Some(after_penv) = after.strip_prefix("$penv{") {
            if let Some(end) = after_penv.find('}') {
                let var_name = &after_penv[..end];
                let val = lookup_process_env(var_name, ctx.process_env);
                out.push_str(&val);
                rest = &after_penv[end + 1..];
                continue;
            }
        } else if let Some(after_vendor) = after.strip_prefix("$vendor{")
            && let Some(end) = after_vendor.find('}')
        {
            let literal = format!("$vendor{{{}}}", &after_vendor[..end]);
            issues.push(pinara_core::tr!(
                "engine.cmake.preset_skipped_vendor_macro",
                macro = literal
            ));
            out.push_str(&literal);
            rest = &after_vendor[end + 1..];
            continue;
        }

        out.push('$');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn lookup_env_value(
    name: &str,
    preset_env: &BTreeMap<String, Option<String>>,
    process_env: &BTreeMap<String, String>,
) -> String {
    if let Some(opt_val) = preset_env.get(name) {
        return opt_val.clone().unwrap_or_default();
    }
    lookup_process_env(name, process_env)
}

fn lookup_process_env(name: &str, process_env: &BTreeMap<String, String>) -> String {
    if let Some(v) = process_env.get(name) {
        return v.clone();
    }
    if cfg!(windows)
        && let Some((_, v)) = process_env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
    {
        return v.clone();
    }
    String::new()
}

pub(crate) fn merge_env_map_platform(
    target: &mut BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) {
    for (k, v) in overrides {
        if cfg!(windows) {
            let existing_keys: Vec<String> = target
                .keys()
                .filter(|ek| ek.eq_ignore_ascii_case(k))
                .cloned()
                .collect();
            for ek in existing_keys {
                target.remove(&ek);
            }
        }
        target.insert(k.clone(), v.clone());
    }
}

/// Parameters for generating or updating a Pinara-managed local bridge preset in
/// `CMakeUserPresets.json` (strictly never modifying version-controlled `CMakePresets.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeUserPresetSpec {
    pub preset_name: String,
    pub inherits_preset: Option<String>,
    pub binary_dir: String,
    pub ninja_executable: Option<PathBuf>,
    pub generator: Option<String>,
    pub toolchain_file: Option<String>,
}

/// Builds or merges a Pinara-managed bridge preset strictly targeting `CMakeUserPresets.json`,
/// pinning `CMAKE_MAKE_PROGRAM` to the selected `ninja.exe` path (`T2-03` §2.2 item 3).
pub fn preview_user_bridge_preset(
    source_dir: &Path,
    spec: &BridgeUserPresetSpec,
) -> Result<MinimalPresetPreview, PinaraError> {
    let clean_source = strip_windows_verbatim_prefix(source_dir);
    let target_path = clean_source.join("CMakeUserPresets.json");
    let preset_name = spec.preset_name.trim();
    if preset_name.is_empty() {
        return Err(PinaraError::CmakePreset {
            path: target_path,
            message: pinara_core::tr!("engine.cmake.preset_name_empty").to_string(),
        });
    }

    let mut cache_vars = Map::new();
    cache_vars.insert(
        "CMAKE_EXPORT_COMPILE_COMMANDS".to_string(),
        Value::String("ON".to_string()),
    );
    if let Some(ninja) = &spec.ninja_executable {
        let posix_ninja = strip_windows_verbatim_prefix(ninja)
            .to_string_lossy()
            .replace('\\', "/");
        cache_vars.insert(
            "CMAKE_MAKE_PROGRAM".to_string(),
            json!({
                "type": "FILEPATH",
                "value": posix_ninja
            }),
        );
    }

    let mut new_preset = Map::new();
    new_preset.insert("name".to_string(), Value::String(preset_name.to_string()));
    if let Some(parent) = spec
        .inherits_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        new_preset.insert("inherits".to_string(), Value::String(parent.to_string()));
    }
    if let Some(generator) = spec
        .generator
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        new_preset.insert(
            "generator".to_string(),
            Value::String(generator.to_string()),
        );
    }
    new_preset.insert(
        "binaryDir".to_string(),
        Value::String(spec.binary_dir.trim().to_string()),
    );
    if let Some(tc) = spec
        .toolchain_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        new_preset.insert("toolchainFile".to_string(), Value::String(tc.to_string()));
    }
    new_preset.insert("cacheVariables".to_string(), Value::Object(cache_vars));

    let source_contents = match std::fs::read_to_string(&target_path) {
        Ok(contents) => Some(contents),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(PinaraError::FileIo {
                path: target_path,
                source,
            });
        }
    };

    let minimal_spec = MinimalPresetSpec {
        preset_name: preset_name.to_string(),
        build_type: String::new(),
        generator: spec
            .generator
            .clone()
            .unwrap_or_else(|| "Ninja".to_string()),
        binary_dir: spec.binary_dir.clone(),
        toolchain_file: spec.toolchain_file.clone(),
        export_compile_commands: true,
    };

    if let Some(existing_raw) = source_contents.as_ref() {
        let mut root: Value =
            serde_json::from_str(existing_raw).map_err(|err| PinaraError::CmakePreset {
                path: target_path.clone(),
                message: pinara_core::tr!(
                    "engine.cmake.user_preset_existing_parse_failed",
                    err = err
                ),
            })?;
        let Some(root_obj) = root.as_object_mut() else {
            return Err(PinaraError::CmakePreset {
                path: target_path,
                message: pinara_core::tr!("engine.cmake.preset_existing_not_object").to_string(),
            });
        };
        let arr = root_obj
            .entry("configurePresets".to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| PinaraError::CmakePreset {
                path: target_path.clone(),
                message: pinara_core::tr!("engine.cmake.preset_existing_configure_not_array")
                    .to_string(),
            })?;

        let mut preserved = Vec::new();
        let mut replaced_existing = false;
        for item in arr.iter_mut() {
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                if name == preset_name {
                    *item = Value::Object(new_preset.clone());
                    replaced_existing = true;
                } else {
                    preserved.push(name.to_string());
                }
            }
        }
        if !replaced_existing {
            arr.push(Value::Object(new_preset));
        }

        let json_preview = serde_json::to_string_pretty(&root).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.cmake.preset_serialize_failed",
                err = err
            ))
        })?;

        Ok(MinimalPresetPreview {
            target_path,
            source_contents,
            spec: minimal_spec,
            will_merge_existing: true,
            added_preset_names: vec![preset_name.to_string()],
            preserved_existing_presets: preserved,
            json_preview: format!("{json_preview}\n"),
        })
    } else {
        let root = json!({
            "version": 6,
            "configurePresets": [Value::Object(new_preset)]
        });
        let json_preview = serde_json::to_string_pretty(&root).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.cmake.preset_serialize_failed",
                err = err
            ))
        })?;
        Ok(MinimalPresetPreview {
            target_path,
            source_contents,
            spec: minimal_spec,
            will_merge_existing: false,
            added_preset_names: vec![preset_name.to_string()],
            preserved_existing_presets: Vec::new(),
            json_preview: format!("{json_preview}\n"),
        })
    }
}

/// Atomically writes a Pinara-managed `CMakeUserPresets.json` bridge preset without touching `CMakePresets.json`.
pub async fn write_user_bridge_preset_atomic(
    preview: &MinimalPresetPreview,
) -> Result<PathBuf, PinaraError> {
    write_minimal_presets_atomic(preview).await
}

fn resolve_preset_path(source_dir: &Path, expanded: &str) -> PathBuf {
    let raw = PathBuf::from(expanded);
    let joined = if raw.is_absolute() {
        raw
    } else {
        source_dir.join(raw)
    };
    normalize_lexical_path(&strip_windows_verbatim_prefix(&joined))
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn evaluate_conditions(conditions: &[Value], ctx: &MacroContext<'_>) -> CmakePresetConditionStatus {
    if conditions.is_empty() {
        return CmakePresetConditionStatus::AlwaysEnabled;
    }

    let mut had_condition = false;
    let mut indeterminate_reason: Option<String> = None;

    for cond in conditions {
        if cond.is_null() {
            continue;
        }
        had_condition = true;
        match eval_single_condition(cond, ctx) {
            CondEval::True => {}
            CondEval::False(reason) => {
                return CmakePresetConditionStatus::Unsatisfied { reason };
            }
            CondEval::Indeterminate(reason) => {
                if indeterminate_reason.is_none() {
                    indeterminate_reason = Some(reason);
                }
            }
        }
    }

    if let Some(reason) = indeterminate_reason {
        CmakePresetConditionStatus::Indeterminate { reason }
    } else if had_condition {
        CmakePresetConditionStatus::Satisfied
    } else {
        CmakePresetConditionStatus::AlwaysEnabled
    }
}

enum CondEval {
    True,
    False(String),
    Indeterminate(String),
}

fn eval_single_condition(cond: &Value, ctx: &MacroContext<'_>) -> CondEval {
    if cond.is_null() {
        return CondEval::True;
    }
    let Some(obj) = cond.as_object() else {
        return CondEval::Indeterminate(
            pinara_core::tr!("engine.cmake.cond_not_object").to_string(),
        );
    };
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return CondEval::Indeterminate(
            pinara_core::tr!("engine.cmake.cond_missing_type").to_string(),
        );
    };

    let mut ignored_issues = Vec::new();
    let expand_str = |key: &str, issues: &mut Vec<String>| -> Option<String> {
        obj.get(key)
            .and_then(Value::as_str)
            .map(|s| expand_macros(s, ctx, issues))
    };

    match kind {
        "const" => match obj.get("value").and_then(Value::as_bool) {
            Some(true) => CondEval::True,
            Some(false) => {
                CondEval::False(pinara_core::tr!("engine.cmake.cond_const_false").to_string())
            }
            None => CondEval::Indeterminate(
                pinara_core::tr!("engine.cmake.cond_const_missing_value").to_string(),
            ),
        },
        "equals" | "notEquals" => {
            let (Some(lhs), Some(rhs)) = (
                expand_str("lhs", &mut ignored_issues),
                expand_str("rhs", &mut ignored_issues),
            ) else {
                return CondEval::Indeterminate(pinara_core::tr!(
                    "engine.cmake.cond_missing_lhs_rhs",
                    kind = kind
                ));
            };
            let eq = lhs == rhs;
            let pass = if kind == "equals" { eq } else { !eq };
            if pass {
                CondEval::True
            } else {
                CondEval::False(pinara_core::tr!(
                    "engine.cmake.cond_comparison_failed",
                    kind = kind,
                    lhs = lhs,
                    rhs = rhs
                ))
            }
        }
        "inList" | "notInList" => {
            let Some(needle) = expand_str("string", &mut ignored_issues) else {
                return CondEval::Indeterminate(pinara_core::tr!(
                    "engine.cmake.cond_missing_string",
                    kind = kind
                ));
            };
            let Some(list) = obj.get("list").and_then(Value::as_array) else {
                return CondEval::Indeterminate(pinara_core::tr!(
                    "engine.cmake.cond_missing_list",
                    kind = kind
                ));
            };
            let in_list = list
                .iter()
                .filter_map(Value::as_str)
                .map(|s| expand_macros(s, ctx, &mut ignored_issues))
                .any(|item| item == needle);
            let pass = if kind == "inList" { in_list } else { !in_list };
            if pass {
                CondEval::True
            } else {
                CondEval::False(pinara_core::tr!(
                    "engine.cmake.cond_in_list_failed",
                    kind = kind,
                    value = needle
                ))
            }
        }
        "allOf" => {
            let Some(items) = obj.get("conditions").and_then(Value::as_array) else {
                return CondEval::Indeterminate(pinara_core::tr!(
                    "engine.cmake.cond_missing_conditions",
                    kind = "allOf"
                ));
            };
            let mut indet = None;
            for sub in items {
                match eval_single_condition(sub, ctx) {
                    CondEval::True => {}
                    CondEval::False(r) => return CondEval::False(r),
                    CondEval::Indeterminate(r) => {
                        if indet.is_none() {
                            indet = Some(r);
                        }
                    }
                }
            }
            match indet {
                Some(r) => CondEval::Indeterminate(r),
                None => CondEval::True,
            }
        }
        "anyOf" => {
            let Some(items) = obj.get("conditions").and_then(Value::as_array) else {
                return CondEval::Indeterminate(pinara_core::tr!(
                    "engine.cmake.cond_missing_conditions",
                    kind = "anyOf"
                ));
            };
            let mut last_false = None;
            let mut indet = None;
            for sub in items {
                match eval_single_condition(sub, ctx) {
                    CondEval::True => return CondEval::True,
                    CondEval::False(r) => last_false = Some(r),
                    CondEval::Indeterminate(r) => {
                        if indet.is_none() {
                            indet = Some(r);
                        }
                    }
                }
            }
            if let Some(r) = indet {
                CondEval::Indeterminate(r)
            } else {
                CondEval::False(last_false.unwrap_or_else(|| {
                    pinara_core::tr!("engine.cmake.cond_any_of_none").to_string()
                }))
            }
        }
        "not" => {
            let Some(sub) = obj.get("condition") else {
                return CondEval::Indeterminate(
                    pinara_core::tr!("engine.cmake.cond_not_missing_condition").to_string(),
                );
            };
            match eval_single_condition(sub, ctx) {
                CondEval::True => CondEval::False(
                    pinara_core::tr!("engine.cmake.cond_not_negated_false").to_string(),
                ),
                CondEval::False(_) => CondEval::True,
                CondEval::Indeterminate(r) => CondEval::Indeterminate(r),
            }
        }
        other => CondEval::Indeterminate(pinara_core::tr!(
            "engine.cmake.cond_unsupported_offline",
            kind = other
        )),
    }
}

/// Builds a reviewable preview for creating or structurally merging `CMakePresets.json`.
///
/// Strictly obeys Development Plan 4.2 & AGENTS.md Rule 10:
/// - Does NOT write to disk until the user explicitly confirms;
/// - When `CMakePresets.json` already exists, preserves all existing user keys and presets
///   and refuses to overwrite an existing preset with the same name.
pub fn preview_minimal_presets(
    source_dir: &Path,
    spec: &MinimalPresetSpec,
) -> Result<MinimalPresetPreview, PinaraError> {
    let clean_source = strip_windows_verbatim_prefix(source_dir);
    let target_path = clean_source.join("CMakePresets.json");

    let preset_name = spec.preset_name.trim();
    if preset_name.is_empty() {
        return Err(PinaraError::CmakePreset {
            path: target_path,
            message: pinara_core::tr!("engine.cmake.preset_name_empty").to_string(),
        });
    }

    let mut cache_vars = Map::new();
    if !spec.build_type.trim().is_empty() {
        cache_vars.insert(
            "CMAKE_BUILD_TYPE".to_string(),
            Value::String(spec.build_type.trim().to_string()),
        );
    }
    if spec.export_compile_commands {
        cache_vars.insert(
            "CMAKE_EXPORT_COMPILE_COMMANDS".to_string(),
            Value::String("ON".to_string()),
        );
    }

    let mut new_preset = Map::new();
    new_preset.insert("name".to_string(), Value::String(preset_name.to_string()));
    new_preset.insert(
        "displayName".to_string(),
        Value::String(format!("{} ({})", preset_name, spec.generator)),
    );
    new_preset.insert(
        "generator".to_string(),
        Value::String(spec.generator.trim().to_string()),
    );
    new_preset.insert(
        "binaryDir".to_string(),
        Value::String(spec.binary_dir.trim().to_string()),
    );
    if let Some(tc) = spec
        .toolchain_file
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        new_preset.insert(
            "toolchainFile".to_string(),
            Value::String(tc.trim().to_string()),
        );
    }
    if !cache_vars.is_empty() {
        new_preset.insert("cacheVariables".to_string(), Value::Object(cache_vars));
    }

    let source_contents = match std::fs::read_to_string(&target_path) {
        Ok(contents) => Some(contents),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(PinaraError::FileIo {
                path: target_path.clone(),
                source,
            });
        }
    };
    if let Some(existing_raw) = source_contents.as_ref() {
        let mut root: Value =
            serde_json::from_str(existing_raw).map_err(|err| PinaraError::CmakePreset {
                path: target_path.clone(),
                message: pinara_core::tr!("engine.cmake.preset_existing_parse_failed", err = err),
            })?;
        let Some(root_obj) = root.as_object_mut() else {
            return Err(PinaraError::CmakePreset {
                path: target_path,
                message: pinara_core::tr!("engine.cmake.preset_existing_not_object").to_string(),
            });
        };

        let existing_presets_arr = root_obj
            .entry("configurePresets".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(arr) = existing_presets_arr.as_array_mut() else {
            return Err(PinaraError::CmakePreset {
                path: target_path,
                message: pinara_core::tr!("engine.cmake.preset_existing_configure_not_array")
                    .to_string(),
            });
        };

        let mut preserved = Vec::new();
        for item in arr.iter() {
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                if name == preset_name {
                    return Err(PinaraError::CmakePreset {
                        path: target_path,
                        message: pinara_core::tr!(
                            "engine.cmake.preset_existing_duplicate_name",
                            name = preset_name
                        ),
                    });
                }
                preserved.push(name.to_string());
            }
        }

        arr.push(Value::Object(new_preset));
        let json_preview = serde_json::to_string_pretty(&root).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.cmake.preset_serialize_failed",
                err = err
            ))
        })?;

        Ok(MinimalPresetPreview {
            target_path,
            source_contents,
            spec: spec.clone(),
            will_merge_existing: true,
            added_preset_names: vec![preset_name.to_string()],
            preserved_existing_presets: preserved,
            json_preview: format!("{json_preview}\n"),
        })
    } else {
        let root = json!({
            "version": 6,
            "cmakeMinimumRequired": {
                "major": 3,
                "minor": 22,
                "patch": 0
            },
            "configurePresets": [
                Value::Object(new_preset)
            ]
        });
        let json_preview = serde_json::to_string_pretty(&root).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.cmake.preset_serialize_failed",
                err = err
            ))
        })?;

        Ok(MinimalPresetPreview {
            target_path,
            source_contents,
            spec: spec.clone(),
            will_merge_existing: false,
            added_preset_names: vec![preset_name.to_string()],
            preserved_existing_presets: Vec::new(),
            json_preview: format!("{json_preview}\n"),
        })
    }
}

/// Atomically writes a user-confirmed `MinimalPresetPreview` to `CMakePresets.json`
/// via temp file + `MoveFileExW`.
pub async fn write_minimal_presets_atomic(
    preview: &MinimalPresetPreview,
) -> Result<PathBuf, PinaraError> {
    let dest = strip_windows_verbatim_prefix(&preview.target_path);
    let parent = dest.parent().ok_or_else(|| {
        PinaraError::InvalidState(pinara_core::tr!(
            "engine.cmake.preset_invalid_target_path",
            path = dest.display()
        ))
    })?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: parent.to_path_buf(),
            source,
        })?;

    let seq = PRESET_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".CMakePresets.json.pinara-tmp-{}-{seq}",
        std::process::id()
    ));

    let write_res: Result<(), std::io::Error> = async {
        let mut file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .await?;
        file.write_all(preview.json_preview.as_bytes()).await?;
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
        let expected = preview.source_contents.clone();
        tokio::task::spawn_blocking(move || {
            let current = match std::fs::read(&dst) {
                Ok(contents) => Some(contents),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(source) => {
                    return Err(PinaraError::FileIo { path: dst, source });
                }
            };
            if current.as_deref() != expected.as_ref().map(|contents| contents.as_bytes()) {
                return Err(PinaraError::ExternalFileModified { path: dst });
            }
            replace_file(&src, &dst).map_err(|source| PinaraError::FileIo { path: dst, source })
        })
        .await
        .map_err(|err| PinaraError::InvalidState(err.to_string()))
        .and_then(|inner| inner)
    };

    if let Err(err) = replace_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }

    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_preset_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-presets-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp preset dir");
        dir
    }

    #[test]
    fn resolves_inheritance_macros_user_presets_and_conditions() {
        let dir = unique_preset_dir("inherit");
        let project_presets = json!({
            "version": 6,
            "configurePresets": [
                {
                    "name": "stm32-base",
                    "hidden": true,
                    "generator": "Ninja",
                    "toolchainFile": "${sourceDir}/arm-none-eabi.cmake",
                    "cacheVariables": {
                        "CMAKE_EXPORT_COMPILE_COMMANDS": "ON"
                    },
                    "environment": {
                        "PINARA_BUILD_TAG": "v1"
                    }
                },
                {
                    "name": "Debug",
                    "displayName": "STM32 Debug",
                    "inherits": "stm32-base",
                    "binaryDir": "${sourceDir}/build/${presetName}-$env{PINARA_BUILD_TAG}",
                    "cacheVariables": {
                        "CMAKE_BUILD_TYPE": "Debug"
                    },
                    "condition": {
                        "type": "equals",
                        "lhs": "${hostSystemName}",
                        "rhs": host_system_name()
                    }
                },
                {
                    "name": "LinuxOnly",
                    "inherits": "stm32-base",
                    "binaryDir": "${sourceDir}/build/${presetName}",
                    "condition": {
                        "type": "equals",
                        "lhs": "${hostSystemName}",
                        "rhs": "NonExistentOS"
                    }
                }
            ],
            "buildPresets": [
                {
                    "name": "build-debug",
                    "configurePreset": "Debug",
                    "targets": ["pinara_minimal.elf"]
                }
            ]
        });
        let user_presets = json!({
            "version": 6,
            "configurePresets": [
                {
                    "name": "LocalDebug",
                    "inherits": "Debug",
                    "binaryDir": "${sourceDir}/build/local-${presetName}"
                }
            ]
        });
        std::fs::write(
            dir.join("CMakePresets.json"),
            serde_json::to_string_pretty(&project_presets).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("CMakeUserPresets.json"),
            serde_json::to_string_pretty(&user_presets).unwrap(),
        )
        .unwrap();

        let catalog = load_cmake_presets_sync(&dir).expect("load presets");
        assert!(catalog.has_project_presets);
        assert!(catalog.has_user_presets);
        assert!(!catalog.has_errors());

        let visible = catalog.visible_configure_presets();
        assert_eq!(visible.len(), 3);

        let debug = catalog
            .find_configure_preset("Debug")
            .expect("Debug preset");
        assert_eq!(debug.generator.as_deref(), Some("Ninja"));
        assert_eq!(debug.inherits_chain, vec!["stm32-base"]);
        assert_eq!(debug.binary_dir, Some(dir.join("build").join("Debug-v1")));
        assert_eq!(debug.toolchain_file, Some(dir.join("arm-none-eabi.cmake")));
        assert_eq!(debug.exports_compile_commands(), Some(true));
        assert_eq!(
            debug.condition_status,
            CmakePresetConditionStatus::Satisfied
        );
        assert!(debug.is_selectable());

        // Case-sensitive exact lookup
        assert!(catalog.find_configure_preset("debug").is_none());

        let linux_only = catalog
            .find_configure_preset("LinuxOnly")
            .expect("LinuxOnly preset");
        assert!(!linux_only.is_selectable());
        assert!(matches!(
            linux_only.condition_status,
            CmakePresetConditionStatus::Unsatisfied { .. }
        ));

        let local = catalog
            .find_configure_preset("LocalDebug")
            .expect("LocalDebug from user presets");
        assert_eq!(local.origin, CmakePresetOrigin::UserPresets);
        assert_eq!(
            local.binary_dir,
            Some(dir.join("build").join("local-LocalDebug"))
        );
        assert_eq!(local.build_type(), Some("Debug"));

        let build_presets = catalog.build_presets_for_configure("Debug");
        assert_eq!(build_presets.len(), 1);
        assert_eq!(build_presets[0].targets, vec!["pinara_minimal.elf"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_inheritance_cycles_and_forbidden_project_to_user_inheritance() {
        let dir = unique_preset_dir("cycle");
        let project_presets = json!({
            "version": 6,
            "configurePresets": [
                { "name": "A", "inherits": "B", "binaryDir": "${sourceDir}/build/A" },
                { "name": "B", "inherits": "A", "binaryDir": "${sourceDir}/build/B" },
                { "name": "BadRef", "inherits": "UserOnly", "binaryDir": "${sourceDir}/build/Bad" }
            ]
        });
        let user_presets = json!({
            "version": 6,
            "configurePresets": [
                { "name": "UserOnly", "binaryDir": "${sourceDir}/build/U" }
            ]
        });
        std::fs::write(
            dir.join("CMakePresets.json"),
            serde_json::to_string_pretty(&project_presets).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("CMakeUserPresets.json"),
            serde_json::to_string_pretty(&user_presets).unwrap(),
        )
        .unwrap();

        let catalog = load_cmake_presets_sync(&dir).expect("load presets with errors");
        assert!(catalog.has_errors());
        assert!(
            catalog
                .issues
                .iter()
                .any(|i| i.message.contains("循环继承"))
        );
        assert!(
            catalog
                .issues
                .iter()
                .any(|i| i.message.contains("不能继承 CMakeUserPresets.json"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn minimal_preset_preview_rejects_changed_created_and_deleted_sources() {
        let original = r#"{"version":6,"configurePresets":[{"name":"Debug"}]}"#;
        let changed =
            r#"{"version":6,"configurePresets":[{"name":"External"}],"vendor":{"keep":true}}"#;
        for (tag, initial, current) in [
            ("changed", Some(original), Some(changed)),
            ("created", None, Some(changed)),
            ("deleted", Some(original), None),
        ] {
            let dir = unique_preset_dir(tag);
            let path = dir.join("CMakePresets.json");
            if let Some(contents) = initial {
                std::fs::write(&path, contents).unwrap();
            }
            let spec = MinimalPresetSpec {
                preset_name: "Release".to_string(),
                build_type: "Release".to_string(),
                ..MinimalPresetSpec::default()
            };
            let preview = preview_minimal_presets(&dir, &spec).unwrap();
            assert_eq!(preview.source_contents.as_deref(), initial);
            match current {
                Some(contents) => std::fs::write(&path, contents).unwrap(),
                None => std::fs::remove_file(&path).unwrap(),
            }

            let err = write_minimal_presets_atomic(&preview).await.unwrap_err();
            assert!(matches!(err, PinaraError::ExternalFileModified { .. }));
            assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), current);
            assert!(std::fs::read_dir(&dir).unwrap().all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("pinara-tmp")
            }));

            let fresh = preview_minimal_presets(&dir, &preview.spec).unwrap();
            assert_eq!(fresh.source_contents.as_deref(), current);
            write_minimal_presets_atomic(&fresh).await.unwrap();
            let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert!(
                written["configurePresets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["name"] == "Release")
            );
            if current.is_some() {
                assert_eq!(written["vendor"]["keep"], true);
                assert_eq!(written["configurePresets"][0]["name"], "External");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn minimal_preset_preview_merges_structurally_without_overwriting_existing_presets() {
        let dir = unique_preset_dir("merge");

        // 1) Fresh project without CMakePresets.json
        let spec_debug = MinimalPresetSpec {
            preset_name: "Debug".to_string(),
            build_type: "Debug".to_string(),
            generator: "Ninja".to_string(),
            binary_dir: "${sourceDir}/build/${presetName}".to_string(),
            toolchain_file: Some("${sourceDir}/arm-none-eabi.cmake".to_string()),
            export_compile_commands: true,
        };
        let preview = preview_minimal_presets(&dir, &spec_debug).expect("preview new");
        assert!(!preview.will_merge_existing);
        assert!(!dir.join("CMakePresets.json").exists()); // Preview never writes!

        write_minimal_presets_atomic(&preview)
            .await
            .expect("write new presets");
        assert!(dir.join("CMakePresets.json").is_file());

        // 2) Duplicate preset name is rejected rather than overwriting
        let dup_err = preview_minimal_presets(&dir, &spec_debug)
            .expect_err("duplicate preset must not overwrite");
        assert!(matches!(dup_err, PinaraError::CmakePreset { .. }));

        // 3) Merging a second preset preserves the existing Debug preset
        let spec_rel = MinimalPresetSpec {
            preset_name: "Release".to_string(),
            build_type: "Release".to_string(),
            ..spec_debug
        };
        let merge_preview = preview_minimal_presets(&dir, &spec_rel).expect("preview merge");
        assert!(merge_preview.will_merge_existing);
        assert_eq!(merge_preview.preserved_existing_presets, vec!["Debug"]);
        assert_eq!(merge_preview.added_preset_names, vec!["Release"]);

        write_minimal_presets_atomic(&merge_preview)
            .await
            .expect("write merged presets");

        let catalog = load_cmake_presets(&dir).await.expect("reload merged");
        assert!(catalog.find_configure_preset("Debug").is_some());
        assert!(catalog.find_configure_preset("Release").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
