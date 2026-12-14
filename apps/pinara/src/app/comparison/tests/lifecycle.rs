use super::*;

#[test]
fn comparison_autosave_guard_survives_reset_and_older_save_completion() {
    let mut meta = DocumentMeta::new_untitled(DocumentId(1), "draft".into(), LineEnding::Lf);
    meta.version = 4;
    meta.saved_version = 1;
    let mut state = ComparisonState {
        restored_after_version: Some(4),
        ..Default::default()
    };
    assert!(state.blocks_auto_save(&meta));
    state.reset_diff();
    meta.saved_version = 4;
    assert!(state.blocks_auto_save(&meta));
    meta.version = 7;
    assert!(state.blocks_auto_save(&meta));
    meta.saved_version = 7;
    assert!(!state.blocks_auto_save(&meta));
}

#[gpui_kit::test]
fn comparison_restore_requires_manual_save_even_after_editing_and_closing_preview(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-no-autosave");
    let path = dir.join("working.txt");
    std::fs::write(&path, "working\n").unwrap();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_path(path.clone(), window, cx);
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.active_tab_id_live().is_some())
    });
    let doc = wb.read_with(vcx, |wb, _| wb.active_tab_id_live().unwrap());
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.settings_ui.config.auto_save = AutoSaveMode::AfterDelay;
            wb.settings_ui.config.format_on_save = false;
            install(wb, doc, "snapshot\n", window, cx);
            wb.restore_comparison_hunk(window, cx);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let tab = &wb.tabs[&doc];
            assert!(tab.meta.is_dirty());
            assert_eq!(tab.editor.snapshot_text(cx), "snapshot\n");
            wb.autosave_document(doc, window, cx);
            assert!(!wb.tabs[&doc].is_saving);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("more".into(), window, cx);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.tabs.get_mut(&doc).unwrap().set_comparison(None);
            assert!(
                wb.tabs[&doc]
                    .comparison
                    .blocks_auto_save(&wb.tabs[&doc].meta)
            );
            wb.settings_ui.config.auto_save = AutoSaveMode::OnTabSwitch;
            wb.new_untitled_tab(window, cx);
            assert!(!wb.tabs[&doc].is_saving);
        })
    });
    vcx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "working\n");
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.save_document(doc, false, window, cx);
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| {
            !wb.tabs[&doc].is_saving && !wb.tabs[&doc].meta.is_dirty()
        })
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "snapshot\nmore");
    wb.read_with(vcx, |wb, _| {
        assert!(
            !wb.tabs[&doc]
                .comparison
                .blocks_auto_save(&wb.tabs[&doc].meta)
        )
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_replacing_snapshot_cancels_worker_and_never_applies_old_result(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-cancel");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            let left = EditorAdapter::new_with_text("first".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "first".into())));
            wb.ensure_comparison(doc, cx);
            let cancel = wb.tabs[&doc]
                .comparison
                .worker
                .as_ref()
                .unwrap()
                .cancel
                .clone();
            let left = EditorAdapter::new_with_text("second🙂".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "second".into())));
            assert!(cancel.is_cancelled());
            wb.ensure_comparison(doc, cx);
            doc
        })
    });
    pump_until(vcx, 100, |cx| {
        wb.read_with(cx, |wb, _| wb.tabs[&doc].comparison.result.is_some())
    });
    wb.read_with(vcx, |wb, _| {
        assert_eq!(
            wb.tabs[&doc].comparison.result.as_ref().unwrap().old,
            "second🙂"
        )
    });
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let tab = wb.tabs.get_mut(&doc).unwrap();
            tab.comparison.selected = Some(0);
            // Mutate before InputEvent::Change advances DocumentMeta::version.
            tab.editor.replace_selected_text("typed".into(), window, cx);
            assert_eq!(
                restore(tab, window, cx),
                Err(tr!("editor.comparison.stale"))
            );
            assert_eq!(tab.editor.snapshot_text(cx), "typed");
            wb.step_comparison(false, window, cx);
            assert_eq!(wb.tabs[&doc].editor.selected_byte_range(cx), 5..5);
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let left = EditorAdapter::new_with_text("third".into(), None, window, cx);
            wb.tabs
                .get_mut(&doc)
                .unwrap()
                .set_comparison(Some((left, "third".into())));
            wb.ensure_comparison(doc, cx);
            let cancel = wb.tabs[&doc]
                .comparison
                .worker
                .as_ref()
                .unwrap()
                .cancel
                .clone();
            wb.tabs.get_mut(&doc).unwrap().set_comparison(None);
            assert!(cancel.is_cancelled());
            assert!(wb.tabs[&doc].comparison.result.is_none());
        });
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_toolbar_switches_real_rendered_modes_without_replacing_editor(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-toolbar");
    let doc = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            let doc = wb.new_untitled_tab(window, cx);
            wb.tabs[&doc]
                .editor
                .replace_selected_text("new\nextra\n".into(), window, cx);
            doc
        })
    });
    vcx.run_until_parked();
    let editor_id = VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            install(wb, doc, "old\n", window, cx);
            cx.notify();
            wb.tabs[&doc].editor.entity().entity_id()
        })
    });
    vcx.run_until_parked();
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-layout", doc.0), cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, _| {
        assert!(wb.settings_ui.config.diff_inline);
        assert_eq!(wb.tabs[&doc].editor.entity().entity_id(), editor_id);
        assert_eq!(wb.tabs[&doc].comparison.rows.len(), 3);
    });
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-next", doc.0), cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, cx| {
        assert_eq!(wb.tabs[&doc].editor.selected_byte_range(cx), 0..10)
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn comparison_git_diff_toolbar_navigates_files_opens_source_and_copies_path(
    cx: &mut TestAppContext,
) {
    let (wb, vcx, dir) = workbench(cx, "comparison-git-toolbar");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@pinara.dev"],
        &["config", "user.name", "Pinara Test"],
    ] {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }
    std::fs::write(repo.join("README_CN.md"), "# Pinara\n旧说明\n").unwrap();
    for args in [&["add", "."][..], &["commit", "-m", "init"]] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    std::fs::write(repo.join("README_CN.md"), "# Pinara\n新说明\n").unwrap();
    std::fs::write(
        repo.join("shim.h"),
        "/* Auto-generated shim for clangd */\n#pragma once\n",
    )
    .unwrap();

    wb.update(vcx, |wb, cx| {
        wb.settings_ui.config.preview_tabs = true;
        wb.git_panel.snapshot = Some(pinara_core::GitRepoSnapshot {
            repo_root: repo.clone(),
            head_branch: "main".into(),
            head_oid: String::new(),
            detached: false,
            upstream: None,
            ahead: 0,
            behind: 0,
            remotes: Vec::new(),
            operation: None,
            entries: vec![
                pinara_core::GitFileEntry {
                    rel_path: "README_CN.md".into(),
                    orig_path: None,
                    index_status: None,
                    worktree_status: Some(pinara_core::GitChangeKind::Modified),
                    staged_stat: None,
                    unstaged_stat: None,
                    whole_stat: None,
                },
                pinara_core::GitFileEntry {
                    rel_path: "shim.h".into(),
                    orig_path: None,
                    index_status: None,
                    worktree_status: Some(pinara_core::GitChangeKind::Untracked),
                    staged_stat: None,
                    unstaged_stat: None,
                    whole_stat: None,
                },
            ],
            worktrees: Vec::new(),
            branches: Vec::new(),
            tags: Vec::new(),
            stashes: Vec::new(),
            recent_commits: Vec::new(),
            recent_graph: Vec::new(),
            head_is_unpushed: false,
        });
        cx.notify();
    });

    VisualTestContext::update(vcx, |window, cx| {
        wb.update(cx, |wb, cx| {
            wb.open_git_file_diff("shim.h".into(), None, window, cx);
        });
    });
    pump_until(vcx, 200, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.git_panel.comparison_cancel.is_none()
                && wb
                    .active_tab_id_live()
                    .and_then(|id| wb.tabs.get(&id))
                    .is_some_and(|t| t.comparison.result.is_some())
        })
    });

    let shim_doc = wb.read_with(vcx, |wb, _| {
        let id = wb.active_tab_id_live().unwrap();
        let tab = &wb.tabs[&id];
        assert_eq!(tab.comparison_label.as_deref(), Some("HEAD"));
        assert!(tab.comparison.left_missing);
        assert!(!tab.comparison.right_missing);
        assert!(wb.can_step_git_diff_file(id));
        id
    });

    // Copy file path action writes relative path to clipboard.
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-copy-path", shim_doc.0), cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|item| item.text()),
        Some("shim.h".into())
    );

    // Clicking '>' steps to the next changed file (README_CN.md) in place of the preview tab.
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-next-file", shim_doc.0), cx);
    });
    pump_until(vcx, 200, |cx| {
        wb.read_with(cx, |wb, _| {
            wb.git_panel.comparison_cancel.is_none()
                && wb.active_tab_id_live().is_some_and(|id| {
                    id != shim_doc
                        && wb
                            .tabs
                            .get(&id)
                            .is_some_and(|t| t.comparison.result.is_some())
                })
        })
    });

    let readme_doc = wb.read_with(vcx, |wb, _| {
        let id = wb.active_tab_id_live().unwrap();
        let tab = &wb.tabs[&id];
        assert_eq!(tab.comparison_label.as_deref(), Some("HEAD"));
        assert!(!tab.comparison.left_missing);
        assert!(tab.disk_snapshot.is_some());
        id
    });

    // Clicking 'Open file' exits diff preview into editable source view.
    VisualTestContext::update(vcx, |window, cx| {
        window.draw(cx).clear(cx);
        window.click(("comparison-open-file", readme_doc.0), cx);
    });
    vcx.run_until_parked();
    wb.read_with(vcx, |wb, _| {
        assert!(!wb.is_pane_preview(readme_doc));
        assert!(wb.tabs[&readme_doc].disk_snapshot.is_none());
    });

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "run separately on Windows with PINARA_DIFF_CAPTURE to inspect rendered PNG"]
fn comparison_git_diff_native_visual_capture() {
    use gpui_kit::{WindowOptions, size};
    let dir = unique_test_dir("diff-visual");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@pinara.dev"],
        &["config", "user.name", "Pinara Test"],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    std::fs::write(
        repo.join("README_CN.md"),
        "# Pinara 嵌入式开发工作台\n\n快速开始：打开 CMake 工程并连接探针。\n支持单核 Cortex-M 烧录与源码调试。\n",
    )
    .unwrap();
    for args in [&["add", "."][..], &["commit", "-m", "init"]] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    std::fs::write(
        repo.join("README_CN.md"),
        "# Pinara 嵌入式开发工作台\n\n快速开始：打开 CMake / Keil 工程并连接探针。\n支持单核 Cortex-M 烧录与源码调试。\n",
    )
    .unwrap();
    let shim_dir = repo.join(".pinara/derived/keil-uvprojx-AC5_Debug");
    std::fs::create_dir_all(&shim_dir).unwrap();
    std::fs::write(
        shim_dir.join("pinara_ac5_clangd_shim.h"),
        "/* Auto-generated by Pinara in .pinara/derived/ for clangd AC5 compatibility */\n#pragma once\n#define __nop() ((void)0)\n",
    )
    .unwrap();

    let out_dir = PathBuf::from(
        std::env::var_os("PINARA_DIFF_CAPTURE").expect("set PINARA_DIFF_CAPTURE directory"),
    );
    std::fs::create_dir_all(&out_dir).unwrap();
    let config_dir = dir.join("config");
    let runtime = EngineRuntime::new().unwrap();
    let repo_for_win = repo.clone();
    gpui_kit::application()
        .with_assets(crate::icons::PinaraAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            crate::icons::install_icon_resolver(cx);
            crate::ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
            crate::app::bind_shortcuts(cx);
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Reduce,
                cx,
            );
            let request = gpui_kit::open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        PinaraWorkbench::new_with_config(
                            runtime,
                            Some(repo_for_win),
                            None,
                            WorkbenchConfig {
                                config_dir: Some(config_dir),
                                auto_probe_tools_on_startup: false,
                                ..Default::default()
                            },
                            window,
                            cx,
                        )
                    })
                },
            );
            cx.spawn(async move |cx| {
                let (handle, wb) = request.await.unwrap();
                handle
                    .update(cx, |_, window, _| window.resize(size(px(1360.), px(760.))))
                    .unwrap();
                for _ in 0..200 {
                    let ready = cx.update(|cx| {
                        let wb = wb.read(cx);
                        wb.settings_ui.config_loaded && wb.workspace.is_some()
                    });
                    if ready {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                }
                handle
                    .update(cx, |_, window, cx| {
                        wb.update(cx, |wb, cx| {
                            wb.settings_ui.config.lsp_auto_start = false;
                            if wb.is_workspace_trust_modal_open() {
                                wb.apply_workspace_trust_choice(
                                    pinara_core::WorkspaceTrustState::Trusted,
                                    false,
                                    window,
                                    cx,
                                );
                            }
                            wb.open_git_sidebar(window, cx);
                        });
                        window.render_frame(cx);
                    })
                    .unwrap();
                for _ in 0..200 {
                    let ready = cx.update(|cx| {
                        let wb = wb.read(cx);
                        wb.git_panel.snapshot.is_some() && !wb.git_panel.loading
                    });
                    if ready {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                }
                for (tag, rel) in [
                    (
                        "untracked",
                        ".pinara/derived/keil-uvprojx-AC5_Debug/pinara_ac5_clangd_shim.h",
                    ),
                    ("modified", "README_CN.md"),
                ] {
                    handle
                        .update(cx, |_, window, cx| {
                            wb.update(cx, |wb, cx| {
                                wb.open_git_file_diff(rel.into(), None, window, cx);
                            });
                            window.render_frame(cx);
                        })
                        .unwrap();
                    for _ in 0..200 {
                        let ready = cx.update(|cx| {
                            let wb = wb.read(cx);
                            wb.git_panel.comparison_cancel.is_none()
                                && wb
                                    .active_tab_id_live()
                                    .is_some_and(|id| wb.tabs[&id].comparison.result.is_some())
                        });
                        if ready {
                            break;
                        }
                        let _ = handle.update(cx, |_, window, cx| {
                            window.render_frame(cx);
                        });
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                    }
                    let img = handle
                        .update(cx, |_, window, cx| {
                            window.render_frame(cx);
                            window.render_frame(cx);
                            window.render_to_image().unwrap()
                        })
                        .unwrap();
                    img.save(out_dir.join(format!("diff-{tag}.png"))).unwrap();
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    let _ = std::fs::remove_dir_all(dir);
}
