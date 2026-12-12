mod recovery;
mod safety;

use super::*;
use crate::app::tests::pump_until;
use crate::workbench::WorkbenchConfig;
use gpui_kit::{Entity, EntityInputHandler as _, TestAppContext, VisualTestContext};
use pinara_core::{DocumentId, LineEnding, TextEncoding};
use pinara_engine::{
    EngineRuntime,
    persistence::exit_drafts::{Draft, DraftPackage},
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "pinara-exit-drafts-ui-{}-{}-{}",
            std::process::id(),
            pinara_engine::persistence::current_unix_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("settings.toml"),
            "show_bottom_panel_on_startup = false\nlsp_auto_start = false\noffer_exit_drafts = true\n").unwrap();
        Self(path)
    }
    fn store(&self) -> DraftStore {
        DraftStore::for_config_dir(Some(&self.0))
    }
    fn save(&self) {
        let runtime = EngineRuntime::new().unwrap();
        runtime.handle().block_on(async {
            self.store()
                .write(package(), CancelToken::new())
                .await
                .unwrap()
                .retain()
                .await
                .unwrap();
        });
    }
    fn has_copy(&self) -> bool {
        self.0.join("state/exit-drafts/drafts.json").exists()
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
        documents: vec![Draft {
            name: "源文件.c".into(),
            text: "中🙂\nsecond\n".into(),
            encoding: TextEncoding::Utf16Le { bom: true },
            line_ending: LineEnding::CrLf,
            cursor: Some((0, 2)),
        }],
    }
}
fn setup<'a>(
    cx: &'a mut TestAppContext,
    directory: &Directory,
) -> (Entity<PinaraWorkbench>, &'a mut VisualTestContext) {
    cx.background_executor.allow_parking();
    let (wb, cx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        crate::app::bind_shortcuts(cx);
        PinaraWorkbench::new_with_config(
            EngineRuntime::new().unwrap(),
            None,
            None,
            WorkbenchConfig {
                config_dir: Some(directory.0.clone()),
                auto_probe_tools_on_startup: false,
                ..WorkbenchConfig::default()
            },
            window,
            cx,
        )
    });
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.settings_ui.config_loaded)
    });
    (wb, cx)
}
fn dirty_tab(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) -> DocumentId {
    let id = VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let id = wb.new_untitled_tab(window, cx);
            wb.tabs[&id].editor.entity().update(cx, |state, cx| {
                state.replace_text_in_range(None, "unsaved 中🙂", window, cx)
            });
            id
        })
    });
    cx.run_until_parked();
    assert!(wb.read_with(cx, |wb, _| wb.tabs[&id].meta.is_dirty()));
    id
}
fn begin_close(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) {
    VisualTestContext::update(cx, |window, cx| {
        wb.update(cx, |wb, cx| {
            assert!(!wb.handle_window_should_close(window, cx));
            assert!(wb.pending_close_is_window_close());
        })
    });
}
fn settle(wb: &Entity<PinaraWorkbench>, cx: &mut VisualTestContext) {
    pump_until(cx, 600, |cx| {
        wb.read_with(cx, |wb, _| wb.exit_drafts.worker.is_none())
    });
}
