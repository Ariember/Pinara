#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod editor;
mod icons;
mod language;
mod motion;
mod panels;
mod ui;
mod window_placement;
mod workbench;

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gpui_kit::component::TitleBar;
use gpui_kit::{App, AppContext as _, Entity, Task, TaskExt as _, WindowOptions};
use pinara_engine::EngineRuntime;
use pinara_engine::persistence::{AppSettingsStore, WorkspaceSessionStore};
use tracing_subscriber::EnvFilter;

use crate::app::{PinaraWorkbench, WorkspaceOpened, bind_shortcuts};

fn resolve_startup_targets(
    path: Option<PathBuf>,
    session: &WorkspaceSessionStore,
) -> (Option<PathBuf>, Option<PathBuf>) {
    if let Some(path) = path {
        if path.is_dir() {
            return (Some(path), None);
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from);
        return (parent, Some(path));
    }

    match session.load() {
        Ok(folder) => (folder, None),
        Err(err) => {
            tracing::warn!("无法恢复上次工程: {err}");
            (None, None)
        }
    }
}

fn track_open_workspace(
    view: &Entity<PinaraWorkbench>,
    session: WorkspaceSessionStore,
    cx: &mut App,
) {
    // Serialize switches and allow a normal quit to finish the final save.
    let pending = Rc::new(Cell::new(None::<Task<()>>));
    let on_switch = pending.clone();
    cx.subscribe(view, move |_, WorkspaceOpened(folder), cx| {
        let previous = on_switch.take();
        let folder = folder.clone();
        let session = session.clone();
        on_switch.set(Some(cx.background_executor().spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            if let Err(err) = session.save(&folder) {
                tracing::warn!("无法保存上次工程: {err}");
            }
        })));
    })
    .detach();
    cx.on_app_quit(move |_| {
        let last_save = pending.take();
        async move {
            if let Some(task) = last_save {
                task.await;
            }
        }
    })
    .detach();
}

fn main() {
    if let Some(code) = pinara_engine::ssh::askpass_exit_code() {
        std::process::exit(code);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let runtime = EngineRuntime::new().expect("failed to initialize Pinara background runtime");
    let session = WorkspaceSessionStore::default_platform_store();
    // Read the same snapshot used by the workbench before constructing localized controls.
    let settings = runtime
        .handle()
        .block_on(AppSettingsStore::default_platform_store().load());
    let editor_state = settings
        .as_ref()
        .is_ok_and(|loaded| loaded.settings.remember_window_position)
        .then(|| {
            runtime
                .handle()
                .block_on(PinaraWorkbench::preload_editor_session())
        });
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let restore_session = path.is_none();
    let (initial_folder, initial_file) = if path.is_some()
        || settings
            .as_ref()
            .is_ok_and(|loaded| loaded.settings.restore_workspace)
    {
        resolve_startup_targets(path, &session)
    } else {
        (None, None)
    };

    gpui_kit::application()
        .with_assets(icons::PinaraAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let startup_app_settings = settings
                .as_ref()
                .map(|loaded| loaded.settings.clone())
                .unwrap_or_default();
            language::apply(startup_app_settings.language, cx);
            icons::install_icon_resolver(cx);
            let appearance = cx.window_appearance();
            ui::init_theme(ui::theme_mode(&startup_app_settings, appearance), cx);
            ui::apply_theme_settings(&startup_app_settings, appearance, cx);
            bind_shortcuts(cx);
            cx.activate(true);

            let saved_window = editor_state
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .and_then(|state| state.window.as_ref());
            let (bounds, display_id) = window_placement::startup(saved_window, cx);
            let mut titlebar = TitleBar::title_bar_options();
            titlebar.title = Some("Pinara".into());
            let options = WindowOptions {
                window_bounds: Some(bounds),
                display_id,
                titlebar: Some(titlebar),
                ..TitleBar::window_options()
            };

            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("Pinara");
                ui::apply_window_typography(&startup_app_settings, window, cx);
                let deferred_settings = startup_app_settings.clone();
                window.defer(cx, move |window, cx| {
                    ui::apply_window_typography(&deferred_settings, window, cx);
                });
                cx.new(|cx| {
                    track_open_workspace(&cx.entity(), session, cx);
                    let mut workbench = PinaraWorkbench::initialize(
                        runtime,
                        initial_folder,
                        initial_file,
                        Default::default(),
                        Some(settings),
                        window,
                        cx,
                    );
                    workbench.start_editor_session(restore_session, editor_state, window, cx);
                    workbench.check_exit_drafts(window, cx);
                    workbench
                })
            })
            .detach_and_log_err(cx);
        });
}
