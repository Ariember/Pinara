use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Translation {
    zh: String,
    en: String,
}

fn read_catalogs(dir: &Path, prefix: &str, catalog: &mut BTreeMap<String, Translation>) {
    for entry in fs::read_dir(dir).expect("read locale directory") {
        let path = entry.expect("read locale entry").path();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap();
        let module = format!("{prefix}{stem}.");
        if path.is_dir() {
            read_catalogs(&path, &module, catalog);
        } else if path.extension().is_some_and(|ext| ext == "toml") {
            let text = fs::read_to_string(&path).expect("read UTF-8 catalog");
            let entries: BTreeMap<String, Translation> =
                toml::from_str(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
            for (key, translation) in entries {
                let key = format!("{module}{key}");
                assert!(
                    !translation.en.is_empty() && !translation.zh.is_empty(),
                    "empty translation: {key}"
                );
                assert!(
                    catalog.insert(key.clone(), translation).is_none(),
                    "duplicate translation: {key}"
                );
            }
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=locales");
    let mut catalog = BTreeMap::new();
    read_catalogs(Path::new("locales"), "", &mut catalog);
    let mut code =
        String::from("#[doc(hidden)]\n#[macro_export]\nmacro_rules! pinara_translate {\n");
    for (key, Translation { zh, en }) in catalog {
        let choice = "$crate::i18n::language() == $crate::i18n::Language::Chinese";
        if zh.contains('{') || en.contains('{') {
            writeln!(code, "({key:?}, $($args:tt)+) => {{ if {choice} {{ format!({zh:?}, $($args)+) }} else {{ format!({en:?}, $($args)+) }} }};").unwrap();
        } else {
            writeln!(
                code,
                "({key:?} $(,)?) => {{ if {choice} {{ {zh:?} }} else {{ {en:?} }} }};"
            )
            .unwrap();
        }
    }
    code.push_str("}\n");
    fs::write(
        PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("catalog.rs"),
        code,
    )
    .expect("write compiled locale catalog");
}
