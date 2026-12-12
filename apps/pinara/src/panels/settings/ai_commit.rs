use super::*;
use gpui_kit::Task;
use pinara_core::settings::{AiEndpoint, CommitAiSettings};
use pinara_engine::git::ai_commit::endpoint_url;

pub(crate) struct AiForm {
    endpoint: AiEndpoint,
    url: Entity<InputState>,
    model: Entity<InputState>,
    key: Entity<InputState>,
    pending: Option<Task<()>>,
}

impl AiForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<PinaraWorkbench>) -> Self {
        Self {
            endpoint: AiEndpoint::default(),
            url: cx.new(|cx| InputState::new(window, cx).placeholder("https://api.openai.com/v1")),
            model: cx.new(|cx| InputState::new(window, cx).placeholder("gpt-4.1-mini")),
            key: Self::key_input(window, cx),
            pending: None,
        }
    }

    fn key_input(window: &mut Window, cx: &mut Context<PinaraWorkbench>) -> Entity<InputState> {
        cx.new(|cx| {
            crate::language::input(window, cx, || tr!("git.panel.ai_key_hint")).masked(true)
        })
    }

    pub(crate) fn clear_key_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        // Drop the input's undo history along with the secret.
        self.key = Self::key_input(window, cx);
    }

    fn values(&self, cx: &App) -> CommitAiSettings {
        CommitAiSettings {
            endpoint: self.endpoint,
            base_url: self
                .url
                .read(cx)
                .value()
                .trim()
                .trim_end_matches('/')
                .to_owned(),
            model: self.model.read(cx).value().trim().to_owned(),
        }
    }
}

impl SettingsModalState {
    pub(crate) fn sync_ai(&mut self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        let cfg = &self.config.commit_ai;
        self.ai.endpoint = cfg.endpoint;
        self.ai
            .url
            .update(cx, |i, cx| i.set_value(cfg.base_url.clone(), window, cx));
        self.ai
            .model
            .update(cx, |i, cx| i.set_value(cfg.model.clone(), window, cx));
    }
}

impl PinaraWorkbench {
    fn save_commit_ai(&mut self, delete: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_app_settings_writable(cx) || self.settings_ui.ai.pending.is_some() {
            return;
        }
        let form = &mut self.settings_ui.ai;
        let config = form.values(cx);
        if let Err(error) = endpoint_url(&config) {
            self.report_error(error.to_owned());
            cx.notify();
            return;
        }
        let key = form.key.read(cx).value();
        let target = config.credential_target();
        let operation = if delete {
            cx.delete_credentials(&target)
        } else if !key.trim().is_empty() {
            cx.write_credentials(&target, "Pinara", key.trim().as_bytes())
        } else {
            Task::ready(Ok(()))
        };
        let timeout = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(15));
        form.pending = Some(cx.spawn_in(window, async move |this, window| {
            let ok = tokio::select! {
                result = operation => result.is_ok(),
                _ = timeout => false,
            };
            let _ = this.update_in(window, |this, window, cx| {
                let form = &mut this.settings_ui.ai;
                form.pending = None;
                if !ok {
                    this.report_error(tr!("git.panel.ai_key_error").to_owned());
                } else {
                    form.clear_key_input(window, cx);
                    this.git_panel.cancel_ai();
                    if delete {
                        this.report_success(tr!("git.panel.ai_removed").to_owned());
                    } else {
                        this.update_app_settings(|s| s.commit_ai = config, window, cx);
                        this.report_success(tr!("git.panel.ai_saved").to_owned());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn label(endpoint: AiEndpoint) -> &'static str {
    match endpoint {
        AiEndpoint::ChatCompletions => "OpenAI Chat Completions",
        AiEndpoint::Responses => "OpenAI Responses",
        AiEndpoint::AnthropicMessages => "Anthropic Messages",
    }
}

#[inline(never)]
pub(super) fn render(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let form = &wb.settings_ui.ai;
    let busy = form.pending.is_some();
    let current = form.endpoint;
    let view = cx.entity();
    let select = settings_select_trigger("ai-endpoint", label(current))
        .disabled(busy)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            menu = ui::choice_menu(menu);
            for endpoint in [
                AiEndpoint::ChatCompletions,
                AiEndpoint::Responses,
                AiEndpoint::AnthropicMessages,
            ] {
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(label(endpoint))
                        .checked(current == endpoint)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |wb, cx| {
                                wb.settings_ui.ai.endpoint = endpoint;
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        });
    let muted = cx.theme().muted_foreground;
    let row = |title: &'static str, control: AnyElement| {
        h_flex()
            .gap_2()
            .w_full()
            .items_center()
            .child(div().w(px(90.)).text_sm().child(title))
            .child(div().flex_1().min_w_0().child(control))
    };
    v_flex()
        .w_full()
        .px(px(14.))
        .py(px(12.))
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(tr!("git.panel.ai_desc")),
        )
        .child(row(tr!("git.panel.ai_endpoint"), select.into_any_element()))
        .children(
            [
                ("Base URL", &form.url),
                (tr!("git.panel.ai_model"), &form.model),
                ("API Key", &form.key),
            ]
            .into_iter()
            .map(|(title, input)| {
                row(
                    title,
                    Input::new(input).small().disabled(busy).into_any_element(),
                )
            }),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(
                    Button::new("ai-save")
                        .primary()
                        .small()
                        .disabled(busy)
                        .label(tr!("git.panel.ai_save"))
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.save_commit_ai(false, window, cx)),
                        ),
                )
                .child(
                    Button::new("ai-delete-key")
                        .ghost()
                        .small()
                        .disabled(busy)
                        .label(tr!("git.panel.ai_clear"))
                        .on_click(
                            cx.listener(|wb, _, window, cx| wb.save_commit_ai(true, window, cx)),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
#[gpui_kit::test]
fn display_language_refreshes_existing_settings_hints(cx: &mut gpui_kit::TestAppContext) {
    cx.background_executor.allow_parking();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
        PinaraWorkbench::new_with_config(
            pinara_engine::EngineRuntime::new().unwrap(),
            None,
            None,
            crate::workbench::WorkbenchConfig {
                config_dir: Some(
                    std::env::temp_dir().join(format!("pinara-hints-{}", std::process::id())),
                ),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    // Simulate stale hints without changing the process-wide language of parallel tests.
    vcx.update(|window, cx| {
        wb.update(cx, |wb, cx| {
            let settings = &wb.settings_ui;
            settings
                .ai
                .key
                .update(cx, |input, cx| input.set_placeholder("", window, cx));
            settings.tree_exclude_input.update(cx, |input, cx| {
                input.set_value("*.o", window, cx);
                input.set_placeholder("", window, cx);
            });
            cx.set_global(crate::language::DisplayLanguage);
            settings.refresh_placeholders(window, cx);
        });
    });
    wb.read_with(vcx, |wb, cx| {
        let settings = &wb.settings_ui;
        let key = settings.ai.key.read(cx).presentation();
        assert!(key.is_masked());
        assert_eq!(key.placeholder().as_ref(), tr!("git.panel.ai_key_hint"));
        let rules = settings.tree_exclude_input.read(cx);
        assert_eq!(rules.value().as_ref(), "*.o");
        assert_eq!(
            rules.presentation().placeholder().as_ref(),
            tr!("workbench.file_preferences.exclude_placeholder")
        );
        assert_eq!(
            crate::editor::find_language_spec("plaintext").label(),
            tr!("editor.document.plain_text")
        );
        assert_eq!(crate::editor::find_language_spec("asm").label(), "Assembly");
    });
}
