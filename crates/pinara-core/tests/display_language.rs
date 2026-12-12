use pinara_core::i18n::{Language, set_language};
use pinara_core::{AutoSaveMode, tr};

// A separate test process owns the display language, just like the desktop application.
#[test]
fn switching_language_updates_plain_and_formatted_messages() {
    let detail = "probe#2 {port}";
    for (language, ready, auto_save, warning) in [
        (
            Language::Chinese,
            "就绪",
            "关闭",
            "[监听警告] probe#2 {port}",
        ),
        (
            Language::English,
            "Ready",
            "Off",
            "[Watcher Warning] probe#2 {port}",
        ),
    ] {
        set_language(language);
        assert_eq!(AutoSaveMode::Off.label(), auto_save);
        assert_eq!(tr!("workbench.interaction.status_ready"), ready);
        assert_eq!(
            tr!(
                "workbench.interaction.log_watcher_warning",
                message = detail
            ),
            warning
        );
    }

    set_language(Language::Chinese);
    assert_eq!(
        pinara_core::SvdReadSafety::SideEffectGuarded(pinara_core::SvdReadAction::Clear)
            .badge_label(),
        "含读取副作用 (读清零)"
    );
    assert_eq!(
        pinara_core::SvdReadSafety::HeuristicSideEffectGuarded.badge_label(),
        "潜在读取副作用 (需显式读取)"
    );
    assert_eq!(
        pinara_core::FaultCauseId::UfsrDivByZero.summary(),
        "整数除以零 (UFSR.DIVBYZERO)"
    );
    assert_eq!(tr!("devices.debug.section_watch"), "持久观察 (Watch)");

    set_language(Language::English);
    assert_eq!(
        pinara_core::SvdReadSafety::SideEffectGuarded(pinara_core::SvdReadAction::Clear)
            .badge_label(),
        "Read side effect (read-clear)"
    );
    assert_eq!(
        pinara_core::SvdReadSafety::HeuristicSideEffectGuarded.badge_label(),
        "Potential read side effect (explicit read)"
    );
    assert_eq!(
        pinara_core::FaultCauseId::UfsrDivByZero.summary(),
        "Divide by zero (UFSR.DIVBYZERO)"
    );
    assert_eq!(tr!("devices.debug.section_watch"), "Persistent Watch");
}
