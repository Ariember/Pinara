use super::*;
use serde_json::json;

fn release(version: &str) -> serde_json::Value {
    json!({
        "tag_name": format!("v{version}"),
        "draft": false,
        "prerelease": version.contains('-'),
        "assets": [{
            "name": format!("pinara-{version}-123456789abc-windows-x64-portable.zip"),
            "size": 100,
            "digest": format!("sha256:{}", "a".repeat(64))
        }]
    })
}

fn select(current: &str, releases: serde_json::Value) -> Result<Update, UpdateError> {
    select_release(
        &current.parse().unwrap(),
        &serde_json::to_vec(&releases).unwrap(),
    )
}

#[test]
fn channel_and_semver_precedence() {
    let mut draft = release("3.0.0");
    draft["draft"] = json!(true);
    let list = json!([
        draft,
        release("1.9.0"),
        release("2.0.0-alpha.10"),
        release("1.10.0")
    ]);
    for (current, expected) in [("1.9.0", "1.10.0"), ("2.0.0-alpha.9", "2.0.0-alpha.10")] {
        let Update::Available(p) = select(current, list.clone()).unwrap() else {
            panic!()
        };
        assert_eq!(p.version(), expected);
    }
    assert_eq!(select("1.10.0", list), Ok(Update::Current));
    assert_eq!(
        select("1.0.0", json!([release("1.0.0+build")])),
        Ok(Update::Current)
    );
    assert_eq!(select("1.0.0", json!([])), Ok(Update::NoRelease));
    assert_eq!(select("1.0.0", json!({})), Err(UpdateError::Check));
}

#[test]
fn refuses_unverifiable_dirty_or_ambiguous_assets() {
    let mut r = release("1.2.0");
    for (field, value) in [
        ("digest", json!(null)),
        ("size", json!(MAX_ZIP_BYTES + 1)),
        (
            "name",
            json!("pinara-1.2.0-123456789abc-dirty-windows-x64-portable.zip"),
        ),
    ] {
        let mut bad = r.clone();
        bad["assets"][0][field] = value;
        assert_eq!(
            select("1.0.0", json!([bad])),
            Err(UpdateError::MissingPackage)
        );
    }
    let dup = r["assets"][0].clone();
    r["assets"].as_array_mut().unwrap().push(dup);
    assert_eq!(
        select("1.0.0", json!([r])),
        Err(UpdateError::MissingPackage)
    );
}

#[test]
fn both_editions_use_the_zip_even_when_setup_is_listed_first() {
    let mut r = release("1.2.0");
    let mut setup = r["assets"][0].clone();
    setup["name"] = json!("pinara-1.2.0-123456789abc-windows-x64-setup.exe");
    r["assets"].as_array_mut().unwrap().insert(0, setup);
    let Update::Available(p) = select("1.0.0", json!([r])).unwrap() else {
        panic!()
    };
    assert_eq!(p.name, "pinara-1.2.0-123456789abc-windows-x64-portable");
}

#[test]
fn unlisted_files_in_package_directories_block_updates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("licenses/rust")).unwrap();
    fs::create_dir(root.join("source")).unwrap();
    fs::write(root.join("licenses/rust/notice"), "notice").unwrap();
    fs::write(root.join("source/package.zip"), "source").unwrap();
    let hash = "a".repeat(64);
    fs::write(
        root.join("SHA256SUMS.txt"),
        format!("{hash} *licenses/rust/notice\n{hash} *source/package.zip\n"),
    )
    .unwrap();
    assert!(package_directories_match(root).unwrap());
    fs::write(root.join("source/main.c"), "user file").unwrap();
    assert!(!package_directories_match(root).unwrap());
}

#[test]
fn portable_swap_rolls_back_and_preserves_unrelated_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let stage = root.join("stage");
    fs::create_dir(&stage).unwrap();
    for path in [root, &stage] {
        for name in DIRS {
            fs::create_dir(path.join(name)).unwrap();
        }
        for name in FILES {
            fs::write(path.join(name), if path == root { "old" } else { "new" }).unwrap();
        }
    }
    fs::write(root.join("other"), "keep").unwrap();
    fs::write(root.join("Uninstall-Pinara.exe"), "uninstaller").unwrap();
    fs::remove_file(stage.join("pinara.exe")).unwrap();
    assert_eq!(replace(root, &stage, "1.0.0"), Err(UpdateError::Install));
    for name in FILES {
        assert_eq!(fs::read_to_string(root.join(name)).unwrap(), "old");
    }
    fs::write(stage.join("pinara.exe"), "new").unwrap();
    replace(root, &stage, "1.0.0").unwrap();
    for name in FILES {
        assert_eq!(fs::read_to_string(root.join(name)).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(root.join(".pinara-backup-1.0.0").join(name)).unwrap(),
            "old"
        );
    }
    assert_eq!(fs::read_to_string(root.join("other")).unwrap(), "keep");
    assert_eq!(
        fs::read_to_string(root.join("Uninstall-Pinara.exe")).unwrap(),
        "uninstaller"
    );
}
