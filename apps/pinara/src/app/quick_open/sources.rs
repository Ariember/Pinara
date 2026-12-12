use std::collections::HashSet;

use pinara_core::extract_document_outline;

use super::*;

impl PinaraWorkbench {
    fn quick_open_tabs(&self) -> Vec<Candidate> {
        self.tab_strip
            .tabs()
            .iter()
            .enumerate()
            .filter_map(|(index, record)| {
                let tab = self.tabs.get(&record.doc_id)?;
                let label = tab.meta.display_name();
                let detail = if tab.meta.is_untitled {
                    tr!("workbench.quick_open.unsaved_document").to_string()
                } else {
                    display_path(
                        &tab.meta.path,
                        self.workspace.as_ref().map(|ws| ws.root_path.as_path()),
                    )
                };
                let badge = if tab.meta.is_dirty() {
                    Some(tr!("workbench.quick_open.modified").to_string())
                } else if tab.is_readonly() {
                    Some(tr!("workbench.quick_open.read_only").to_string())
                } else {
                    Some(tr!("workbench.quick_open.open_tab").to_string())
                };
                Some(Candidate {
                    label,
                    detail,
                    search_path: tab.meta.path.to_string_lossy().into_owned(),
                    shortcut: None,
                    badge,
                    priority: if self.tab_strip.active_id() == Some(record.doc_id) {
                        0
                    } else {
                        index + 1
                    },
                    target: Target::Tab(record.doc_id),
                })
            })
            .collect()
    }

    pub(super) fn prepare_quick_open_source(&mut self, cx: &mut Context<Self>) {
        self.quick_open.cancel_workers();
        self.quick_open.epoch = Some(self.workspace_epoch);
        self.quick_open.notice = None;
        let mode = self.quick_open.query.mode;
        let candidates = match mode {
            Mode::Languages => self.quick_open_languages(cx),
            Mode::Files | Mode::Tabs => self.quick_open_tabs(),
            Mode::Commands => Command::all()
                .into_iter()
                .enumerate()
                .map(|(index, command)| Candidate {
                    label: command.label().to_string(),
                    detail: String::new(),
                    search_path: command.effective_key(cx).unwrap_or_default().to_string(),
                    shortcut: command
                        .effective_key(cx)
                        .map(super::super::commands::display_key),
                    badge: None,
                    priority: index,
                    target: Target::Command(command),
                })
                .collect(),
            Mode::Line => self
                .active_tab()
                .map(|tab| {
                    vec![Candidate {
                        label: tr!("workbench.quick_open.current_document").to_string(),
                        detail: tab.meta.display_name(),
                        search_path: String::new(),
                        shortcut: None,
                        badge: None,
                        priority: 0,
                        target: Target::Line(tab.meta.id),
                    }]
                })
                .unwrap_or_default(),
            Mode::Symbols => Vec::new(),
        };
        self.quick_open.candidates = Arc::new(candidates);
        match mode {
            Mode::Files => self.scan_quick_open_files(cx),
            Mode::Symbols => self.scan_quick_open_symbols(cx),
            _ => {}
        }
        self.filter_quick_open(cx);
    }

    fn scan_quick_open_files(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        let root = workspace.root_path.clone();
        let epoch = self.workspace_epoch;
        let generation = self.quick_open.source_generation;
        let filter = self.directory_filter.clone();
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let result = tokio::select! {
                _ = worker_cancel.cancelled() => return,
                result = tokio::time::timeout(SOURCE_TIMEOUT, scan::scan_files(&root, filter, &worker_cancel, scan::MAX_FILES)) => {
                    match result {
                        Ok(result) => result.map_err(|error| error.to_string()),
                        Err(_) => {
                            worker_cancel.cancel();
                            Err(tr!("workbench.quick_open.scan_timeout").to_string())
                        }
                    }
                }
            };
            let _ = tx.send((root, result));
        });
        self.quick_open.source_loading = true;
        let task = cx.spawn(async move |this, cx| {
            let Ok((root, result)) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch
                    || !this.quick_open.accepts(epoch, generation, None)
                {
                    return;
                }
                this.quick_open.source_loading = false;
                this.quick_open.source_worker = None;
                match result {
                    Ok(result) => {
                        let mut candidates = this.quick_open_tabs();
                        let opened: HashSet<_> = this
                            .tab_strip
                            .tabs()
                            .iter()
                            .filter(|tab| !tab.is_untitled)
                            .map(|tab| tab.key.clone())
                            .collect();
                        for path in result.files {
                            if opened.contains(&FilePathKey::from_path(&path)) {
                                continue;
                            }
                            candidates.push(Candidate {
                                label: path
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string()),
                                detail: display_path(&path, Some(&root)),
                                search_path: path.to_string_lossy().into_owned(),
                                shortcut: None,
                                badge: None,
                                priority: usize::MAX,
                                target: Target::File(path),
                            });
                        }
                        this.quick_open.candidates = Arc::new(candidates);
                        if result.truncated {
                            this.quick_open.notice = Some(tr!(
                                "workbench.quick_open.scan_limited",
                                count = scan::MAX_FILES
                            ));
                        } else if result.skipped > 0 {
                            this.quick_open.notice = Some(tr!(
                                "workbench.quick_open.scan_skipped",
                                count = result.skipped
                            ));
                        }
                    }
                    Err(error) => {
                        this.quick_open.notice =
                            Some(tr!("workbench.quick_open.scan_failed", error = error))
                    }
                }
                this.filter_quick_open(cx);
            });
        });
        self.quick_open.source_worker = Some(Worker {
            cancel,
            _task: task,
        });
    }

    fn scan_quick_open_symbols(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        if tab.editor.entity().read(cx).text().len() > pinara_core::outline::MAX_OUTLINE_BYTES {
            self.quick_open.notice =
                Some(tr!("workbench.quick_open.symbol_large_file").to_string());
            return;
        }
        let document = tab.meta.id;
        let version = tab.meta.version;
        let text = tab.editor.snapshot_text(cx);
        let language = tab.editor.language_id();
        let epoch = self.workspace_epoch;
        let generation = self.quick_open.source_generation;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let job =
                tokio::task::spawn_blocking(move || extract_document_outline(&text, language));
            let result = tokio::select! {
                _ = worker_cancel.cancelled() => return,
                result = tokio::time::timeout(SOURCE_TIMEOUT, job) => result,
            };
            let _ = tx.send(result);
        });
        self.quick_open.source_loading = true;
        let task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch
                    || !this.quick_open.accepts(epoch, generation, None)
                {
                    return;
                }
                this.quick_open.source_worker = None;
                this.quick_open.source_loading = false;
                if !this
                    .tabs
                    .get(&document)
                    .is_some_and(|tab| tab.meta.version == version)
                    || this.tab_strip.active_id() != Some(document)
                {
                    this.prepare_quick_open_source(cx);
                    this.quick_open.notice =
                        Some(tr!("workbench.quick_open.symbol_stale").to_string());
                    return;
                }
                match result {
                    Ok(Ok(symbols)) => {
                        this.quick_open.candidates = Arc::new(
                            symbols
                                .into_iter()
                                .enumerate()
                                .map(|(index, symbol)| Candidate {
                                    label: symbol.name,
                                    detail: tr!(
                                        "workbench.quick_open.symbol_location",
                                        kind = symbol.kind.label(),
                                        line = symbol.line_1based
                                    ),
                                    search_path: symbol.detail.unwrap_or_default(),
                                    shortcut: None,
                                    badge: Some(symbol.kind.badge().to_string()),
                                    priority: index,
                                    target: Target::Symbol {
                                        document,
                                        version,
                                        line: symbol.line_1based,
                                    },
                                })
                                .collect(),
                        );
                    }
                    Ok(Err(error)) => {
                        this.quick_open.notice =
                            Some(tr!("workbench.quick_open.symbol_failed", error = error))
                    }
                    Err(_) => {
                        this.quick_open.notice =
                            Some(tr!("workbench.quick_open.scan_timeout").to_string())
                    }
                }
                this.filter_quick_open(cx);
            });
        });
        self.quick_open.source_worker = Some(Worker {
            cancel,
            _task: task,
        });
    }
}
