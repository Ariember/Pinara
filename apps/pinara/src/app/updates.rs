use gpui_kit::{Context, Window};
use pinara_core::tr;
use pinara_engine::{
    process::CancelToken,
    update::{self, Update, UpdateError},
};

use super::PinaraWorkbench;

#[derive(Default)]
pub(crate) enum UpdateState {
    #[default]
    Idle,
    Checking(CancelToken),
    Installing(CancelToken),
    Done(Result<Update, UpdateError>),
}

impl UpdateState {
    pub(crate) fn cancel(&self) {
        if let Self::Checking(token) | Self::Installing(token) = self {
            token.cancel();
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::Idle => tr!("settings.general.about_channel").into(),
            Self::Checking(_) => tr!("settings.general.about_checking").into(),
            Self::Installing(_) => tr!("settings.general.about_installing").into(),
            Self::Done(Ok(Update::Current)) => tr!("settings.general.about_current").into(),
            Self::Done(Ok(Update::NoRelease)) => tr!("settings.general.about_no_release").into(),
            Self::Done(Ok(Update::Available(package))) => tr!(
                "settings.general.about_available",
                version = package.version()
            ),
            Self::Done(Ok(Update::Installed(version))) => {
                tr!("settings.general.about_installed", version = version)
            }
            Self::Done(Err(error)) => match error {
                UpdateError::Check => tr!("settings.general.about_check_failed"),
                UpdateError::MissingPackage => tr!("settings.general.about_missing"),
                UpdateError::NotPortable => tr!("settings.general.about_not_portable"),
                UpdateError::Download => tr!("settings.general.about_download_failed"),
                UpdateError::Verify => tr!("settings.general.about_verify_failed"),
                UpdateError::Install => tr!("settings.general.about_install_failed"),
                UpdateError::Rollback => tr!("settings.general.about_rollback_failed"),
                UpdateError::Cancelled => tr!("settings.general.about_cancelled"),
            }
            .into(),
        }
    }
}

impl PinaraWorkbench {
    pub(crate) fn auto_update_enabled(&self) -> bool {
        if self.installed_by_setup {
            self.settings_ui.config.installer_auto_update
        } else {
            self.settings_ui.config.auto_update
        }
    }

    pub(crate) fn start_update(
        &mut self,
        automatic: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only one operation can own the state, including while cancellation is pending.
        if matches!(
            self.updates,
            UpdateState::Checking(_)
                | UpdateState::Installing(_)
                | UpdateState::Done(Ok(Update::Installed(_)))
        ) {
            return;
        }
        let cancel = CancelToken::new();
        let previous = std::mem::replace(&mut self.updates, UpdateState::Checking(cancel.clone()));
        let package = if let UpdateState::Done(Ok(Update::Available(package))) = previous {
            self.updates = UpdateState::Installing(cancel.clone());
            Some(package)
        } else {
            None
        };
        let job = self.runtime.handle().spawn(async move {
            match package {
                Some(package) => update::install(package, &cancel).await,
                None => update::check(&cancel).await,
            }
        });
        let id = self.alloc_io_task_id();
        let task = cx.spawn_in(window, async move |this, window| {
            let result = job.await;
            let _ = this.update_in(window, |this, window, cx| {
                this.io_tasks.remove(&id);
                let result = result.unwrap_or_else(|_| Err(if matches!(this.updates, UpdateState::Installing(_)) {
                    UpdateError::Install
                } else {
                    UpdateError::Check
                }));
                let proceed = automatic && this.auto_update_enabled()
                    && matches!(&this.updates, UpdateState::Checking(token) if !token.is_cancelled())
                    && matches!(result, Ok(Update::Available(_)));
                let notify = !automatic || matches!(result, Ok(Update::Installed(_)) | Err(_));
                let failed = result.is_err();
                this.updates = UpdateState::Done(result);
                if proceed {
                    this.start_update(true, window, cx);
                } else if notify {
                    if failed {
                        this.report_error(this.updates.message());
                    } else {
                        this.report_success(this.updates.message());
                    }
                }
                cx.notify();
            });
        });
        self.io_tasks.insert(id, task);
        cx.notify();
    }
}
