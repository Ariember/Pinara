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
    assert_eq!(pinara_core::LineEnding::Mixed.label(), "混合");
    assert_eq!(
        pinara_core::ProcessExitStatus::Exited(7).label(),
        "退出码 7"
    );
    assert_eq!(
        pinara_core::parse_pyocd_probe_uids("{}").unwrap_err(),
        "pyocd json --probes 的输出缺少有效的 boards 或 probes 数组"
    );
    assert_eq!(
        tr!("engine.providers.ninja_user_script", hook = "BeforeMake"),
        "已启用 BeforeMake 用户脚本"
    );
    assert_eq!(
        tr!("engine.cmake.esp_modified", path = "flasher_args.json"),
        "flasher_args.json 已修改"
    );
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
    assert_eq!(tr!("devices.debug.section_watch"), "持久观察");

    set_language(Language::English);
    assert_eq!(pinara_core::LineEnding::Mixed.label(), "Mixed");
    assert_eq!(
        pinara_core::ProcessExitStatus::Exited(7).label(),
        "Exit code 7"
    );
    assert_eq!(
        pinara_core::parse_pyocd_probe_uids("{}").unwrap_err(),
        "pyocd json --probes output has no valid 'boards' or 'probes' array"
    );
    assert_eq!(
        tr!("engine.providers.ninja_user_script", hook = "BeforeMake"),
        "BeforeMake user script enabled"
    );
    assert_eq!(
        tr!("engine.cmake.esp_modified", path = "flasher_args.json"),
        "flasher_args.json modified"
    );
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
    assert_eq!(tr!("devices.debug.section_watch"), "Watch");
}
