use super::*;

impl PinaraWorkbench {
    pub(super) fn quick_open_languages(&self, _cx: &App) -> Vec<Candidate> {
        let Some(tab) = self.active_tab() else {
            return Vec::new();
        };
        let document = tab.meta.id;
        let mut candidates = vec![Candidate {
            label: tr!("workbench.quick_open.language_auto").into(),
            detail: tab.meta.display_name(),
            search_path: "auto".into(),
            shortcut: None,
            badge: tab
                .editor
                .is_language_auto()
                .then(|| tr!("workbench.quick_open.language_current").into()),
            priority: 0,
            target: Target::Language { document, id: None },
        }];
        candidates.extend(
            crate::editor::ALL_LANGUAGES
                .iter()
                .enumerate()
                .map(|(index, spec)| Candidate {
                    label: spec.display.into(),
                    detail: spec.id.into(),
                    search_path: spec.id.into(),
                    shortcut: None,
                    badge: (!tab.editor.is_language_auto() && tab.editor.language_id() == spec.id)
                        .then(|| tr!("workbench.quick_open.language_current").into()),
                    priority: index + 1,
                    target: Target::Language {
                        document,
                        id: Some(spec.id),
                    },
                }),
        );
        candidates
    }
}
