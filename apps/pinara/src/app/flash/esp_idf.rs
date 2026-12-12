use std::sync::atomic::Ordering;

use super::super::serial::{SerialReleaseError, SerialState, await_serial_release, find_device};
use super::*;
use pinara_core::{
    ProcessExitStatus, ProcessRequest, SerialDeviceConflictTarget, WorkflowAbortReason,
    WorkflowRunId, serial::SerialPortInfo,
};
use pinara_engine::{
    cmake::{
        DEFAULT_CMAKE_BUILD_TIMEOUT,
        esp_idf::{EspFlashManifest, EspIdf},
    },
    process::ProcessRunner,
    serial::enumerate_serial_ports,
};

impl PinaraWorkbench {
    pub(in crate::app) fn esp_flash_running(&self) -> bool {
        self.cmake_project.project_config.build.is_esp_idf() && self.flash_panel.cancel.is_some()
    }

    fn esp_selected_port(&self) -> Result<&SerialPortInfo, &'static str> {
        if !self.cmake_project.trust_state.is_trusted() {
            return Err(tr!("devices.flash.err_trust_workspace"));
        }
        if self.is_building() || self.cmake_project.configuring || self.cmake_project.inspecting {
            return Err(tr!("devices.flash.err_wait_configure_or_build"));
        }
        if self.serial_panel.state == SerialState::Closing {
            return Err(tr!("devices.flash.esp_disconnect"));
        }
        self.serial_panel
            .selected
            .as_ref()
            .filter(|p| {
                self.serial_panel.ports.contains(p)
                    || self.serial_panel.state != SerialState::Disconnected
            })
            .ok_or(tr!("devices.serial.err_select_port_first"))
    }

    fn esp_flash_inputs(&self) -> Result<(EspIdf, &SerialPortInfo), &'static str> {
        let sdk = self.selected_esp_sdk()?;
        let port = self.esp_selected_port()?;
        Ok((sdk, port))
    }

    /// Standalone ESP-IDF Flash panel entrypoint (`idf.py -p <port> flash`).
    fn start_esp_flash(&mut self, cx: &mut Context<Self>) {
        if self.esp_flash_running() {
            return;
        }
        let Ok((sdk, port)) = self.esp_flash_inputs() else {
            return;
        };
        let Some(ws) = &self.workspace else {
            return;
        };
        let port = port.clone();
        let ws_id = ws.workspace_id;
        let root = pinara_core::strip_windows_verbatim_prefix(&ws.root_path);
        let build_dir = sdk.build_dir(&root);
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        let epoch = self.workspace_epoch;

        let conflict_target = SerialDeviceConflictTarget::DirectPort(port.clone());
        let suspended = self.suspend_serial_if_conflicting(&conflict_target, task_id, cx);
        let (suspended_lease, serial_wait) = match suspended {
            Some((lease, waiting)) => (Some(lease), waiting),
            None => (None, Vec::new()),
        };

        let mut request = ProcessRequest::new(task_id, sdk.python(), root)
            .args(sdk.args(&build_dir, &["-p", &port.port_name, "flash"]))
            .timeout(Some(DEFAULT_CMAKE_BUILD_TIMEOUT));
        sdk.apply_environment(&mut request);
        request.workspace_id = ws_id;
        request.workspace_epoch = epoch;

        let cancel = CancelToken::new();
        self.flash_panel.cancel = Some(cancel.clone());
        self.flash_panel.workflow_run_id = None;
        self.flash_panel.live_log = format!("idf.py -p {} flash\n", port.port_name);
        self.success_notice = None;
        self.flash_panel.esp_result = None;
        let locks = self.runtime.build_dir_locks();
        let serial_release_timeout = self.serial_release_timeout;
        #[cfg(test)]
        let ports_override = self.serial_panel.ports_enumerator_override.clone();
        let (logs, mut log_rx) = mpsc::channel(64);
        let job = self.runtime.handle().spawn(async move {
            if !serial_wait.is_empty() {
                match await_serial_release(serial_wait, &cancel, serial_release_timeout).await {
                    Ok(()) => {}
                    Err(SerialReleaseError::Cancelled) => {
                        return Ok(ProcessExitStatus::Cancelled);
                    }
                    Err(SerialReleaseError::TimedOut) => {
                        return Err(
                            tr!("workbench.workflow.err_serial_release_timeout").to_string()
                        );
                    }
                }
            }
            if cancel.is_cancelled() {
                return Ok(ProcessExitStatus::Cancelled);
            }
            let _guard = locks
                .try_acquire(&build_dir, task_id, "idf.py flash")
                .map_err(|e| e.to_string())?;
            // COM aliases can be reassigned since the user picked a board.
            #[cfg(test)]
            let ports = match ports_override {
                Some(ov) => ov()?,
                None => enumerate_serial_ports(cancel.clone())
                    .await
                    .map_err(|e| e.to_string())?,
            };
            #[cfg(not(test))]
            let ports = enumerate_serial_ports(cancel.clone())
                .await
                .map_err(|e| e.to_string())?;
            let target_port = find_device(&ports, &port)?
                .ok_or_else(|| tr!("devices.flash.esp_port_changed").to_owned())?;
            if target_port.port_name != port.port_name {
                return Err(tr!("devices.flash.esp_port_changed").to_owned());
            }
            Ok::<_, String>(
                ProcessRunner::new()
                    .run(request, cancel, Some(logs))
                    .await
                    .status,
            )
        });
        self.flash_panel.task = Some(cx.spawn(async move |this, cx| {
            while let Some(chunk) = log_rx.recv().await {
                if this
                    .update(cx, |this, cx| {
                        if this.workspace_epoch == epoch {
                            this.flash_panel.live_log.push_str(&chunk.text_lossy);
                            this.flash_panel.trim_log();
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let error = match job.await {
                Ok(Ok(ProcessExitStatus::Exited(0))) => None,
                Ok(Ok(ProcessExitStatus::Cancelled)) => {
                    Some(tr!("devices.flash.status_cancelled").into())
                }
                Ok(Ok(ProcessExitStatus::TimedOut)) => {
                    Some(tr!("devices.flash.status_timed_out").into())
                }
                Ok(Ok(other)) => Some(format!(
                    "{} ({other:?})",
                    tr!("devices.flash.status_failed")
                )),
                Ok(Err(err)) => Some(err),
                Err(err) => Some(tr!("devices.flash.task_exited_abnormally", err = err)),
            };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch == epoch {
                    if let Some(error) = error {
                        this.flash_panel.esp_result = Some(error);
                    } else {
                        this.show_success_notice(tr!("devices.flash.esp_done").to_owned(), cx);
                    }
                    this.flash_panel.cancel = None;
                    this.flash_panel.workflow_run_id = None;
                    if let Some(lease) = &suspended_lease {
                        this.resume_suspended_serial(lease, cx);
                    }
                    this.drain_deferred_cubemx_regeneration_headless(cx);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Top-bar workflow ESP-IDF flash entrypoint (`W2-01` / Item 5):
    /// Consumes the pinned, SHA-256-verified [`EspFlashManifest`] bound to the workflow's own SDK
    /// and build directory via `esptool` directly, never running `idf.py flash` (which could
    /// invoke Ninja/CMake and build unverified post-build changes).
    pub(in crate::app) fn start_esp_flash_with_manifest_for_workflow(
        &mut self,
        workflow_run_id: WorkflowRunId,
        manifest: EspFlashManifest,
        expected_input_version: Option<u64>,
        workflow_cancel: CancelToken,
        cx: &mut Context<Self>,
    ) -> Result<(), WorkflowAbortReason> {
        if self.esp_flash_running() {
            return Err(WorkflowAbortReason::DevicePreflightFailed {
                detail: tr!("workbench.workflow.status_workflow_busy").to_string(),
            });
        }
        let live_sdk =
            self.selected_esp_sdk()
                .map_err(|e| WorkflowAbortReason::DevicePreflightFailed {
                    detail: e.to_string(),
                })?;
        if live_sdk != manifest.sdk {
            return Err(WorkflowAbortReason::TargetChangedMidRun);
        }
        let port = self
            .esp_selected_port()
            .map_err(|e| WorkflowAbortReason::DevicePreflightFailed {
                detail: e.to_string(),
            })?
            .clone();
        let Some(ws) = &self.workspace else {
            return Err(WorkflowAbortReason::WorkspaceClosedOrSwitched);
        };
        let ws_id = ws.workspace_id;
        let root = pinara_core::strip_windows_verbatim_prefix(&ws.root_path);
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        let epoch = self.workspace_epoch;

        let conflict_target = SerialDeviceConflictTarget::DirectPort(port.clone());
        let suspended = self.suspend_serial_if_conflicting(&conflict_target, task_id, cx);
        let (suspended_lease, serial_wait) = match suspended {
            Some((lease, waiting)) => (Some(lease), waiting),
            None => (None, Vec::new()),
        };

        let request = manifest.build_esptool_process_request(
            task_id,
            ws_id,
            epoch,
            root,
            &port.port_name,
            Some(DEFAULT_CMAKE_BUILD_TIMEOUT),
        );
        let artifact_id_for_wf = manifest.artifact_id.clone();

        let cancel = workflow_cancel;
        self.flash_panel.cancel = Some(cancel.clone());
        self.flash_panel.workflow_run_id = Some(workflow_run_id);
        self.flash_panel.live_log = format!(
            "esptool --chip {} -p {} write_flash ({} verified image(s))\n",
            manifest.spec.chip,
            port.port_name,
            manifest.entries.len()
        );
        self.success_notice = None;
        self.flash_panel.esp_result = None;
        let locks = self.runtime.build_dir_locks();
        let serial_release_timeout = self.serial_release_timeout;
        let input_version_counter = self.workspace_input_version.clone();
        #[cfg(test)]
        let ports_override = self.serial_panel.ports_enumerator_override.clone();
        let (logs, mut log_rx) = mpsc::channel(64);
        let job = self.runtime.handle().spawn(async move {
            if !serial_wait.is_empty() {
                match await_serial_release(serial_wait, &cancel, serial_release_timeout).await {
                    Ok(()) => {}
                    Err(SerialReleaseError::Cancelled) => {
                        return Err(WorkflowAbortReason::CancelledByUser);
                    }
                    Err(SerialReleaseError::TimedOut) => {
                        return Err(WorkflowAbortReason::FlashFailed {
                            detail: tr!("workbench.workflow.err_serial_release_timeout")
                                .to_string(),
                        });
                    }
                }
            }
            if cancel.is_cancelled() {
                return Err(WorkflowAbortReason::CancelledByUser);
            }
            let _guard = locks
                .try_acquire(&manifest.build_dir, task_id, "esptool write_flash")
                .map_err(|e| WorkflowAbortReason::FlashFailed {
                    detail: e.to_string(),
                })?;
            if let Some(expected_ver) = expected_input_version
                && input_version_counter.load(Ordering::SeqCst) != expected_ver
            {
                return Err(WorkflowAbortReason::SourceModifiedDuringBuild);
            }
            if let Err(detail) = manifest.verify_before_flash().await {
                return Err(WorkflowAbortReason::StaleOrMissingArtifact {
                    detail: tr!(
                        "workbench.workflow.err_esp_flash_manifest_modified",
                        detail = detail
                    ),
                });
            }
            if cancel.is_cancelled() {
                return Err(WorkflowAbortReason::CancelledByUser);
            }
            // COM aliases can be reassigned since the user picked a board.
            #[cfg(test)]
            let ports = match ports_override {
                Some(ov) => ov().map_err(|detail| WorkflowAbortReason::FlashFailed { detail })?,
                None => enumerate_serial_ports(cancel.clone()).await.map_err(|e| {
                    WorkflowAbortReason::FlashFailed {
                        detail: e.to_string(),
                    }
                })?,
            };
            #[cfg(not(test))]
            let ports = enumerate_serial_ports(cancel.clone()).await.map_err(|e| {
                WorkflowAbortReason::FlashFailed {
                    detail: e.to_string(),
                }
            })?;
            let target_port = find_device(&ports, &port)
                .map_err(|e| WorkflowAbortReason::FlashFailed {
                    detail: e.to_string(),
                })?
                .ok_or_else(|| WorkflowAbortReason::FlashFailed {
                    detail: tr!("devices.flash.esp_port_changed").to_owned(),
                })?;
            if target_port.port_name != port.port_name {
                return Err(WorkflowAbortReason::FlashFailed {
                    detail: tr!("devices.flash.esp_port_changed").to_owned(),
                });
            }
            Ok::<_, WorkflowAbortReason>(
                ProcessRunner::new()
                    .run(request, cancel, Some(logs))
                    .await
                    .status,
            )
        });
        self.flash_panel.task = Some(cx.spawn(async move |this, cx| {
            while let Some(chunk) = log_rx.recv().await {
                if this
                    .update(cx, |this, cx| {
                        if this.workspace_epoch == epoch {
                            this.flash_panel.live_log.push_str(&chunk.text_lossy);
                            this.flash_panel.trim_log();
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let (wf_res, display_status): (Result<(), WorkflowAbortReason>, String) =
                match job.await {
                    Ok(Ok(ProcessExitStatus::Exited(0))) => {
                        (Ok(()), tr!("devices.flash.esp_done").to_owned())
                    }
                    Ok(Ok(ProcessExitStatus::Cancelled)) => (
                        Err(WorkflowAbortReason::CancelledByUser),
                        tr!("devices.flash.status_cancelled").into(),
                    ),
                    Ok(Ok(ProcessExitStatus::TimedOut)) => {
                        let msg: String = tr!("devices.flash.status_timed_out").into();
                        (
                            Err(WorkflowAbortReason::FlashFailed {
                                detail: msg.clone(),
                            }),
                            msg,
                        )
                    }
                    Ok(Ok(other)) => {
                        let msg = format!("{} ({other:?})", tr!("devices.flash.status_failed"));
                        (
                            Err(WorkflowAbortReason::FlashFailed {
                                detail: msg.clone(),
                            }),
                            msg,
                        )
                    }
                    Ok(Err(abort_reason)) => {
                        let msg = abort_reason.message();
                        (Err(abort_reason), msg)
                    }
                    Err(err) => {
                        let msg = tr!("devices.flash.task_exited_abnormally", err = err);
                        (
                            Err(WorkflowAbortReason::FlashFailed {
                                detail: msg.clone(),
                            }),
                            msg,
                        )
                    }
                };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch == epoch {
                    if wf_res.is_ok() {
                        this.show_success_notice(display_status, cx);
                    } else {
                        this.flash_panel.esp_result = Some(display_status);
                    }
                    // Clear cancel first so `esp_flash_running()` is false before resuming serial!
                    this.flash_panel.cancel = None;
                    this.flash_panel.workflow_run_id = None;
                    if let Some(lease) = &suspended_lease {
                        this.resume_suspended_serial(lease, cx);
                    }
                    this.on_workflow_flash_finished(
                        workflow_run_id,
                        artifact_id_for_wf,
                        wf_res,
                        cx,
                    );
                    this.drain_deferred_cubemx_regeneration_headless(cx);
                    cx.notify();
                }
            });
        }));
        cx.notify();
        Ok(())
    }

    #[inline(never)]
    pub(super) fn render_esp_flash_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let (ports, refresh) = self.serial_port_buttons(cx);
        let inputs = self.esp_flash_inputs();
        let running = self.esp_flash_running();
        let action = if running {
            Button::new("esp-flash-stop")
                .danger()
                .small()
                .label(tr!("devices.flash.action_cancel_flash"))
                .on_click(cx.listener(|this, _, _, _| this.flash_panel.cancel()))
        } else {
            Button::new("esp-flash-start")
                .primary()
                .small()
                .label(tr!("devices.flash.esp_action"))
                .disabled(inputs.is_err())
                .on_click(cx.listener(|this, _, _, cx| this.start_esp_flash(cx)))
        };
        v_flex()
            .id("esp-flash-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_2()
            .gap_1()
            .text_sm()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .when_some(
                        self.cmake_project
                            .file_api
                            .as_ref()
                            .and_then(|s| s.cache_summary.get("IDF_TARGET")),
                        |row, chip| row.child(chip.clone()),
                    )
                    .child(ports)
                    .child(refresh)
                    .child(action),
            )
            .when_some(inputs.err(), |body, reason| body.child(reason))
            .when_some(self.flash_panel.esp_result.clone(), |body, status| {
                body.child(status)
            })
            .child(super::log::render_log(
                &self.flash_panel.live_log,
                false,
                cx,
            ))
            .into_any_element()
    }
}
