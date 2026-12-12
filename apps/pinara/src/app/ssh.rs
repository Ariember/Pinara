//! Remote tabs share the editor and close prompts but never acquire a local filesystem path.
use super::*;
use gpui_kit::{ListAlignment, ListState, list};
use pinara_core::{LoadedDocument, decode_document_auto, encode_document_bytes, tr};
use pinara_engine::ssh::{Directory, HostKeyPrompt, SshHost};

mod dialog;

#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RemoteFile {
    pub host: SshHost,
    pub path: String,
}

pub(super) struct SshPanel {
    address: Entity<InputState>,
    port: Entity<InputState>,
    key: Entity<InputState>,
    pub(super) dialog: Option<dialog::ConnectionDialog>,
    path: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
    directory: Option<(SshHost, Directory)>,
    list: ListState,
    pending: Option<CancelToken>,
    saves: HashMap<DocumentId, CancelToken>,
    pub files: HashMap<DocumentId, RemoteFile>,
    error: Option<String>,
}

impl SshPanel {
    pub fn new(window: &mut Window, cx: &mut Context<PinaraWorkbench>) -> Self {
        let address =
            cx.new(|cx| crate::language::input(window, cx, || tr!("workbench.window.ssh_address")));
        let path =
            cx.new(|cx| crate::language::input(window, cx, || tr!("workbench.window.ssh_path")));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("22"));
        let key = cx
            .new(|cx| crate::language::input(window, cx, || tr!("workbench.window.ssh_key_hint")));
        let subscriptions = [&address, &port, &key, &path]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |wb, field, event, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        if *field == wb.ssh.key {
                            wb.ssh.reset_secret(window, cx);
                        }
                        cx.notify();
                    } else if matches!(event, InputEvent::PressEnter { .. })
                        && !field.read(cx).is_composing()
                        && wb.ssh.pending.is_none()
                    {
                        wb.connect_ssh(window, cx);
                    }
                })
            })
            .collect();
        Self {
            address,
            port,
            key,
            dialog: None,
            path,
            _subscriptions: subscriptions,
            directory: None,
            list: ListState::new(0, ListAlignment::Top, px(48.)),
            pending: None,
            saves: HashMap::new(),
            files: HashMap::new(),
            error: None,
        }
    }

    fn cancel(&mut self) {
        if let Some(cancel) = self.pending.take() {
            cancel.cancel();
        }
    }

    fn host(&self, cx: &App) -> Result<SshHost, String> {
        if let Some((host, _)) = &self.directory {
            Ok(host.clone())
        } else {
            SshHost::configured(
                &self.address.read(cx).value(),
                &self.port.read(cx).value(),
                &self.key.read(cx).value(),
                self.dialog
                    .as_ref()
                    .map(|d| d.secret.read(cx).value().to_string())
                    .unwrap_or_default(),
            )
        }
    }
}

impl Drop for SshPanel {
    fn drop(&mut self) {
        self.cancel();
        for cancel in self.saves.values() {
            cancel.cancel();
        }
    }
}

enum Response {
    Listing(Directory),
    File(Box<LoadedDocument>),
}

impl PinaraWorkbench {
    pub(super) fn show_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Ssh;
        if self.ssh.directory.is_none() {
            self.open_ssh_dialog(window, cx);
        } else {
            self.ssh.path.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn connect_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ssh.pending.is_some() {
            return;
        }
        if self.ssh.directory.is_none() && self.ssh.dialog.is_none() {
            self.open_ssh_dialog(window, cx);
            return;
        }
        let path = self.ssh.path.read(cx).value();
        self.browse_ssh(
            if path.is_empty() {
                "~".into()
            } else {
                path.to_string()
            },
            true,
            window,
            cx,
        );
    }

    fn browse_ssh(
        &mut self,
        path: String,
        folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ssh.cancel();
        self.ssh.error = None;
        cx.notify();
        let host = match self.ssh.host(cx) {
            Ok(host) => host,
            Err(error) => {
                self.notices.error(error.clone());
                self.ssh.error = Some(error);
                return;
            }
        };
        if !folder
            && let Some((&id, _)) = self
                .ssh
                .files
                .iter()
                .find(|(_, f)| f.host == host && f.path == path)
        {
            self.activate_tab(id, window, cx);
            return;
        }

        let cancel = CancelToken::new();
        self.ssh.pending = Some(cancel.clone());
        let remote = host.clone();
        let target = path.clone();
        let token = cancel.clone();
        let confirm = if self.ssh.dialog.is_some() && folder {
            let (tx, rx) = tokio::sync::oneshot::channel::<HostKeyPrompt>();
            let guard = cancel.clone();
            cx.spawn_in(window, async move |this, window| {
                if let Ok(prompt) = rx.await {
                    let _ = this.update_in(window, |wb, window, cx| {
                        if !guard.is_cancelled()
                            && let Some(dialog) = &mut wb.ssh.dialog
                        {
                            dialog.prompt = Some(prompt);
                            window.focus(&wb.workbench_focus, cx);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
            Some(tx)
        } else {
            None
        };
        let id = DocumentId(self.next_doc_id);
        if !folder {
            self.next_doc_id += 1;
        }
        let job = self.runtime.handle().spawn(async move {
            if let Some(confirm) = confirm {
                return remote
                    .connect(&target, token, confirm)
                    .await
                    .map(Response::Listing);
            }
            if folder {
                return remote.list(&target, token).await.map(Response::Listing);
            }
            let bytes = remote.read(&target, token).await?;
            let doc = decode_document_auto(id, PathBuf::from(target), &bytes)
                .map_err(|e| e.to_string())?;
            if doc.normalized_text.contains('\0') {
                return Err(tr!("workbench.window.ssh_binary").to_string());
            }
            Ok(Response::File(Box::new(doc)))
        });
        cx.spawn_in(window, async move |this, window| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(window, |wb, window, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                wb.ssh.pending = None;
                if let Some(dialog) = &mut wb.ssh.dialog {
                    dialog.prompt = None;
                }
                match result {
                    Ok(Response::Listing(dir)) => {
                        if wb.ssh.dialog.take().is_some() {
                            for file in wb.ssh.files.values_mut().filter(|f| f.host == host) {
                                file.host = host.clone();
                            }
                            wb.ssh.path.update(cx, |i, cx| i.focus(window, cx));
                        }
                        wb.ssh
                            .path
                            .update(cx, |i, cx| i.set_value(dir.path.clone(), window, cx));
                        wb.ssh.list.reset(dir.entries.len());
                        wb.ssh.directory = Some((host, dir));
                    }
                    Ok(Response::File(doc)) => {
                        wb.open_ssh_tab(RemoteFile { host, path }, *doc, window, cx)
                    }
                    Err(error) => {
                        wb.notices.error(error.clone());
                        wb.ssh.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_ssh_tab(
        &mut self,
        file: RemoteFile,
        doc: LoadedDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tool_settings(window, cx);
        let id = doc.meta.id;
        let name = format!("[SSH {}] {}", file.host.address(), doc.meta.display_name());
        let mut meta = DocumentMeta::new_untitled(id, name, doc.meta.line_ending);
        meta.encoding = doc.meta.encoding;
        meta.disk_fingerprint = doc.meta.disk_fingerprint;
        self.open_memory_tab(
            meta,
            doc.normalized_text,
            Some(Path::new(&file.path)),
            window,
            cx,
        );
        self.report_success(format!("SSH {} · {}", file.host.address(), file.path));
        self.ssh.files.insert(id, file);
    }

    pub(super) fn save_ssh_file(
        &mut self,
        id: DocumentId,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SaveStart {
        let file = self.ssh.files[&id].clone();
        let tab = self.tabs.get_mut(&id).unwrap();
        let (text, version) =
            Self::normalized_save_snapshot(tab, &self.settings_ui.config, window, cx);
        let encoding = tab.meta.encoding;
        let ending = tab.meta.line_ending;
        let expected = tab.meta.disk_fingerprint.clone();
        tab.is_saving = true;
        self.status_notice = tr!("workbench.window.ssh_saving", path = &file.path);
        let cancel = CancelToken::new();
        self.ssh.saves.insert(id, cancel.clone());
        let job = self.runtime.handle().spawn(async move {
            let bytes =
                encode_document_bytes(&text, encoding, ending).map_err(|e| e.to_string())?;
            file.host.save(&file.path, &expected, &bytes, cancel).await
        });
        cx.spawn_in(window, async move |this, window| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(window, |wb, window, cx| {
                wb.ssh.saves.remove(&id);
                let Some(tab) = wb.tabs.get_mut(&id) else {
                    return;
                };
                tab.is_saving = false;
                match result {
                    Ok(fp) => {
                        let clean = tab.meta.record_save_completed(version, fp);
                        wb.tab_strip.set_dirty(id, !clean);
                        let msg = if clean {
                            tr!("workbench.window.ssh_saved", path = &wb.ssh.files[&id].path)
                        } else {
                            tr!(
                                "workbench.interaction.status_saved_stale_snapshot",
                                version = version,
                                current_version = tab.meta.version
                            )
                        };
                        wb.report_success(msg);
                        if clean && close {
                            wb.force_close_tab(id, window, cx);
                        }
                        if !clean {
                            wb.pending_window_close_after_saves = false;
                        }
                    }
                    Err(err) => {
                        wb.pending_window_close_after_saves = false;
                        wb.report_error(tr!(
                            "workbench.interaction.status_save_failed",
                            err = &err
                        ));
                        wb.ssh.error = Some(wb.status_notice.clone());
                        wb.push_log(wb.status_notice.clone());
                    }
                }
                wb.maybe_finalize_pending_window_close(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        SaveStart::Started
    }

    #[inline(never)]
    pub(super) fn render_ssh_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let st = &self.ssh;
        let busy = st.pending.is_some();
        let connected = st.directory.is_some();
        let muted = cx.theme().muted_foreground;
        let rows = list(
            st.list.clone(),
            cx.processor(move |wb, ix: usize, _, cx| {
                let Some((host, dir)) = &wb.ssh.directory else {
                    return div().into_any_element();
                };
                let entry = &dir.entries[ix];
                let folder = entry.folder;
                let path = format!("{}/{}", dir.path.trim_end_matches('/'), entry.name);
                let active = wb
                    .tab_strip
                    .active_id()
                    .and_then(|id| wb.ssh.files.get(&id))
                    .is_some_and(|f| &f.host == host && f.path == path);
                h_flex()
                    .id(("ssh-entry", ix))
                    .h(px(25.))
                    .w_full()
                    .px_2()
                    .gap_2()
                    .cursor_pointer()
                    .when(active, |row| row.bg(cx.theme().sidebar_accent))
                    .hover(|row| row.bg(cx.theme().sidebar_accent))
                    .child(if folder {
                        PinaraIcon::Folder
                            .sized(15.)
                            .text_color(muted)
                            .into_any_element()
                    } else {
                        ui::file_type_icon(&entry.name, cx).into_any_element()
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .child(entry.name.clone()),
                    )
                    .on_click(cx.listener(move |wb, _, window, cx| {
                        wb.browse_ssh(path.clone(), folder, window, cx)
                    }))
                    .into_any_element()
            }),
        )
        .size_full();
        let title = st.directory.as_ref().map_or_else(
            || tr!("workbench.window.ssh_title").to_string(),
            |(host, _)| format!("SSH · {}", host.address()),
        );
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .p_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().truncate().text_sm().child(title))
                    .when(connected || busy, |bar| {
                        bar.child(
                            Button::new("ssh-close")
                                .ghost()
                                .xsmall()
                                .icon(if busy {
                                    PinaraIcon::Stop
                                } else {
                                    PinaraIcon::Close
                                })
                                .tooltip(if busy {
                                    tr!("workbench.window.ssh_cancel")
                                } else {
                                    tr!("workbench.window.ssh_close")
                                })
                                .on_click(cx.listener(|wb, _, window, cx| {
                                    if wb.ssh.pending.is_some() {
                                        wb.ssh.cancel();
                                    } else {
                                        wb.ssh.list.reset(0);
                                        wb.ssh.directory = None;
                                        wb.ssh.path.update(cx, |i, cx| i.set_value("", window, cx));
                                    }
                                    wb.ssh.error = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(Input::new(&st.path).small().disabled(busy))
            .child(
                h_flex()
                    .gap_1()
                    .when(connected, |bar| {
                        bar.child(
                            Button::new("ssh-up")
                                .ghost()
                                .small()
                                .icon(PinaraIcon::ArrowUp)
                                .tooltip(tr!("workbench.window.breadcrumb_parent_dir"))
                                .on_click(cx.listener(|wb, _, window, cx| {
                                    if let Some((_, dir)) = &wb.ssh.directory {
                                        wb.browse_ssh(
                                            format!("{}/..", dir.path.trim_end_matches('/')),
                                            true,
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("ssh-open")
                            .primary()
                            .small()
                            .disabled(busy)
                            .label(if busy {
                                tr!("workbench.window.ssh_busy")
                            } else if connected {
                                tr!("workbench.window.ssh_refresh")
                            } else {
                                tr!("workbench.window.ssh_connect")
                            })
                            .on_click(cx.listener(|wb, _, window, cx| wb.connect_ssh(window, cx))),
                    )
                    .child(
                        Button::new("ssh-terminal")
                            .ghost()
                            .small()
                            .icon(PinaraIcon::Terminal)
                            .disabled(!self.settings_ui.config.terminal_enabled || busy)
                            .tooltip(tr!("workbench.window.ssh_terminal"))
                            .on_click(cx.listener(|wb, _, window, cx| {
                                if let Some((host, dir)) = &wb.ssh.directory {
                                    wb.spawn_ssh_terminal(
                                        host.clone(),
                                        &dir.path.clone(),
                                        window,
                                        cx,
                                    );
                                } else {
                                    wb.open_ssh_dialog(window, cx);
                                }
                            })),
                    ),
            )
            .when(!connected, |view| {
                view.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("workbench.window.ssh_hint")),
                )
            })
            .child(div().flex_1().min_h_0().child(rows))
            .into_any_element()
    }
}
