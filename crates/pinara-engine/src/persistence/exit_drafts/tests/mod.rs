use super::*;
use crate::process::CancelToken;
use std::sync::atomic::{AtomicU64, Ordering};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "pinara-exit-drafts-{}-{}-{}",
            std::process::id(),
            crate::persistence::current_unix_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn store(&self) -> DraftStore {
        DraftStore::for_config_dir(Some(&self.0))
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn package() -> DraftPackage {
    DraftPackage {
        version: 1,
        documents: vec![
            Draft {
                name: "主程序.c".into(),
                text: "中🙂\nsecond\n".into(),
                encoding: TextEncoding::Utf16Be { bom: true },
                line_ending: LineEnding::CrLf,
                cursor: Some((0, 2)),
            },
            Draft {
                name: "empty.txt".into(),
                text: String::new(),
                encoding: TextEncoding::Gbk,
                line_ending: LineEnding::Mixed,
                cursor: None,
            },
        ],
    }
}
async fn save(store: &DraftStore, package: DraftPackage) {
    store
        .write(package, CancelToken::new())
        .await
        .unwrap()
        .retain()
        .await
        .unwrap();
}
async fn presence(store: &DraftStore) -> Presence {
    store.inspect(CancelToken::new()).await.unwrap()
}
async fn wait_absent(store: &DraftStore) {
    for _ in 0..100 {
        if !presence(store).await.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("unaccepted draft was not cleaned up");
}

#[tokio::test]
async fn roundtrip_preserves_text_encoding_line_ending_cursor_and_original() {
    let directory = Directory::new();
    let original = directory.0.join("主程序.c");
    std::fs::write(&original, b"original").unwrap();
    let store = directory.store();
    assert!(!presence(&store).await.exists());
    save(&store, package()).await;
    let actual = store
        .load(presence(&store).await, CancelToken::new())
        .await
        .unwrap();
    assert!(actual == package());
    assert_eq!(std::fs::read(&original).unwrap(), b"original");
    assert!(!store.pending().exists());
}

#[tokio::test]
async fn existing_package_is_never_overwritten_and_clear_requires_current_revision() {
    let directory = Directory::new();
    let store = directory.store();
    save(&store, package()).await;
    let old = presence(&store).await;
    let bytes = std::fs::read(store.ready()).unwrap();
    let mut next = package();
    next.documents[0].text = "different".into();
    assert!(store.write(next, CancelToken::new()).await.is_err());
    assert_eq!(std::fs::read(store.ready()).unwrap(), bytes);
    std::fs::write(store.ready(), b"changed package").unwrap();
    assert!(store.clear(old, CancelToken::new()).await.is_err());
    assert_eq!(std::fs::read(store.ready()).unwrap(), b"changed package");
    store
        .clear(presence(&store).await, CancelToken::new())
        .await
        .unwrap();
    assert!(!presence(&store).await.exists());
}

#[tokio::test]
async fn dropped_receipt_rolls_back_but_retained_copy_survives() {
    let directory = Directory::new();
    let store = directory.store();
    let receipt = store.write(package(), CancelToken::new()).await.unwrap();
    assert!(presence(&store).await.exists());
    drop(receipt);
    wait_absent(&store).await;
    save(&store, package()).await;
    assert!(presence(&store).await.exists());
}

#[tokio::test]
async fn cancelled_write_creates_no_body_and_cancelled_clear_preserves_copy() {
    let directory = Directory::new();
    let store = directory.store();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(store.write(package(), cancel.clone()).await.is_err());
    assert!(!store.root.exists());
    save(&store, package()).await;
    assert!(store.clear(presence(&store).await, cancel).await.is_err());
    assert!(
        store
            .load(presence(&store).await, CancelToken::new())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn corrupt_newer_oversized_and_path_payloads_remain_for_explicit_clearing() {
    let directory = Directory::new();
    let store = directory.store();
    save(&store, package()).await;
    for bytes in [
        b"{not json".to_vec(),
        br#"{"version":999,"documents":[]}"#.to_vec(),
        br#"{"version":1,"documents":[],"path":"C:/victim"}"#.to_vec(),
    ] {
        std::fs::write(store.ready(), &bytes).unwrap();
        assert!(
            store
                .load(presence(&store).await, CancelToken::new())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(store.ready()).unwrap(), bytes);
    }
    let mut malicious = package();
    malicious.documents[0].name = directory.0.join("victim.c").to_string_lossy().into_owned();
    std::fs::write(store.ready(), serde_json::to_vec(&malicious).unwrap()).unwrap();
    assert!(
        store
            .load(presence(&store).await, CancelToken::new())
            .await
            .is_err()
    );
    assert!(!directory.0.join("victim.c").exists());
    std::fs::OpenOptions::new()
        .write(true)
        .open(store.ready())
        .unwrap()
        .set_len(MAX_PACKAGE_BYTES + 1)
        .unwrap();
    assert!(
        store
            .load(presence(&store).await, CancelToken::new())
            .await
            .is_err()
    );
    store
        .clear(presence(&store).await, CancelToken::new())
        .await
        .unwrap();
    assert!(!presence(&store).await.exists());
}

#[tokio::test]
async fn incomplete_package_is_visible_and_cannot_be_overwritten() {
    let directory = Directory::new();
    let store = directory.store();
    save(&store, package()).await;
    std::fs::rename(store.ready(), store.pending()).unwrap();
    assert!(presence(&store).await.exists());
    assert!(
        store
            .load(presence(&store).await, CancelToken::new())
            .await
            .is_err()
    );
    assert!(store.write(package(), CancelToken::new()).await.is_err());
    store
        .clear(presence(&store).await, CancelToken::new())
        .await
        .unwrap();
    assert!(!store.pending().exists());
}

#[tokio::test]
async fn write_error_and_concurrent_receipt_never_replace_existing_data() {
    let directory = Directory::new();
    let store = directory.store();
    std::fs::write(directory.0.join("state"), b"obstruction").unwrap();
    assert!(store.write(package(), CancelToken::new()).await.is_err());
    assert_eq!(
        std::fs::read(directory.0.join("state")).unwrap(),
        b"obstruction"
    );
    std::fs::remove_file(directory.0.join("state")).unwrap();
    let receipt = store.write(package(), CancelToken::new()).await.unwrap();
    assert!(store.write(package(), CancelToken::new()).await.is_err());
    assert!(
        store
            .clear(presence(&store).await, CancelToken::new())
            .await
            .is_err()
    );
    receipt.retain().await.unwrap();
    assert!(
        store
            .load(presence(&store).await, CancelToken::new())
            .await
            .is_ok()
    );
}

#[test]
fn limits_and_display_name_validation_apply_before_writing() {
    let mut value = package();
    for name in [
        "",
        "..",
        "../source.c",
        "C:\\source.c",
        "/tmp/source",
        "a\nb",
    ] {
        value.documents[0].name = name.into();
        assert!(value.validate().is_err());
    }
    value = package();
    value.documents[0].text = "x".repeat(MAX_DOCUMENT_BYTES + 1);
    assert!(value.validate().is_err());
    value = package();
    value.documents = vec![value.documents[0].clone(); MAX_DOCUMENTS + 1];
    assert!(value.validate().is_err());
    value.documents.truncate(5);
    for document in &mut value.documents {
        document.text = "x".repeat(MAX_DOCUMENT_BYTES);
    }
    assert!(value.validate().is_err());
    value.documents.truncate(4);
    assert!(value.validate().is_ok());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_copy_has_protected_owner_only_acl() {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetFileSecurityW, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, SE_DACL_PROTECTED,
    };
    let directory = Directory::new();
    let store = directory.store();
    save(&store, package()).await;
    for path in [&store.root, &store.ready()] {
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut needed = 0;
        unsafe {
            GetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            assert!(needed > 0);
            let mut descriptor =
                vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
            let pointer = descriptor.as_mut_ptr().cast();
            assert_ne!(
                GetFileSecurityW(
                    path.as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    pointer,
                    needed,
                    &mut needed
                ),
                0
            );
            let (mut control, mut revision) = (0, 0);
            assert_ne!(
                GetSecurityDescriptorControl(pointer, &mut control, &mut revision),
                0
            );
            assert_ne!(control & SE_DACL_PROTECTED, 0);
            let (mut present, mut defaulted) = (0, 0);
            let mut acl = std::ptr::null_mut();
            assert_ne!(
                GetSecurityDescriptorDacl(pointer, &mut present, &mut acl, &mut defaulted),
                0
            );
            assert_ne!(present, 0);
            assert!(!acl.is_null());
            assert_eq!((*acl).AceCount, 1);
        }
    }
}
