use std::sync::{Arc, Mutex};

use pinara_core::{
    DeviceOperationKind, PinaraError, ProbeKind, ProbeSelector, TaskId, WorkspaceId,
};

use crate::persistence::current_unix_ms;

/// Snapshot of an active exclusive probe lease so the UI can explain why another operation is blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDeviceLease {
    pub lease_id: u64,
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub probe_kind: ProbeKind,
    pub probe_serial: Option<String>,
    pub operation_kind: DeviceOperationKind,
    pub operation_label: String,
    pub started_at_ms: u64,
}

impl ActiveDeviceLease {
    pub fn probe_label(&self) -> String {
        match &self.probe_serial {
            Some(sn) => format!("{} (SN: {sn})", self.probe_kind.label()),
            None => pinara_core::tr!(
                "core.flash.probe_default_label",
                probe = self.probe_kind.label()
            ),
        }
    }
}

#[derive(Debug, Default)]
struct RegistryState {
    next_lease_id: u64,
    active: Vec<ActiveDeviceLease>,
}

/// Process-wide mutual-exclusion registry guaranteeing at most one active probe check,
/// flash, or debug session per physical debug probe at any instant (Development Plan §3.4).
///
/// Conflict rules:
/// - A wildcard selector (`serial: None`) conflicts with ANY active lease of the same `ProbeKind`.
/// - A serial-specific selector (`serial: Some(sn)`) conflicts with either the same `(ProbeKind, sn)`
///   or a wildcard lease of the same `ProbeKind`.
/// - Two distinct serials of the same `ProbeKind`, or different `ProbeKind`s, may run concurrently.
#[derive(Debug, Default, Clone)]
pub struct DeviceLockRegistry {
    state: Arc<Mutex<RegistryState>>,
}

impl DeviceLockRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attempts to acquire exclusive ownership of the probe described by `selector`.
    /// Returns `PinaraError::DeviceBusy` immediately if a conflicting lease is held.
    pub fn try_acquire(
        &self,
        selector: &ProbeSelector,
        task_id: TaskId,
        workspace_id: WorkspaceId,
        operation_kind: DeviceOperationKind,
        operation_label: impl Into<String>,
    ) -> Result<DeviceLease, PinaraError> {
        selector.validate()?;
        let match_key = selector.match_key();
        let raw_serial = selector.raw_serial_str().map(str::to_owned);

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conflict) = guard.active.iter().find(|lease| {
            leases_conflict(
                lease,
                match_key.probe_kind,
                match_key.serial_lower.as_deref(),
            )
        }) {
            return Err(PinaraError::DeviceBusy {
                probe_label: conflict.probe_label(),
                active_task_id: conflict.task_id.0,
                active_operation: conflict.operation_label.clone(),
            });
        }

        guard.next_lease_id = guard.next_lease_id.saturating_add(1);
        let lease_id = guard.next_lease_id;
        let record = ActiveDeviceLease {
            lease_id,
            task_id,
            workspace_id,
            probe_kind: selector.probe_kind,
            probe_serial: raw_serial,
            operation_kind,
            operation_label: operation_label.into(),
            started_at_ms: current_unix_ms(),
        };
        guard.active.push(record.clone());

        Ok(DeviceLease {
            state: Arc::clone(&self.state),
            snapshot: record,
        })
    }

    /// Returns the conflicting active lease for `selector`, if any.
    pub fn conflicting_lease(&self, selector: &ProbeSelector) -> Option<ActiveDeviceLease> {
        let match_key = selector.match_key();
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .active
            .iter()
            .find(|lease| {
                leases_conflict(
                    lease,
                    match_key.probe_kind,
                    match_key.serial_lower.as_deref(),
                )
            })
            .cloned()
    }

    /// Lists all currently held probe leases (useful for status bar / device queue UI).
    pub fn active_leases(&self) -> Vec<ActiveDeviceLease> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.active.clone()
    }
}

fn leases_conflict(
    existing: &ActiveDeviceLease,
    requested_kind: ProbeKind,
    requested_serial_lower: Option<&str>,
) -> bool {
    if existing.probe_kind != requested_kind {
        return false;
    }
    match (existing.probe_serial.as_deref(), requested_serial_lower) {
        // Either side selects "any/default probe" of this kind -> conservative exclusion.
        (None, _) | (_, None) => true,
        // Both sides specify exact serials -> conflict case-insensitively (`match_key` semantics).
        (Some(a), Some(b_lower)) => a.trim().eq_ignore_ascii_case(b_lower),
    }
}

/// RAII probe lock released automatically on completion, cancel, error, or drop.
#[derive(Debug)]
pub struct DeviceLease {
    state: Arc<Mutex<RegistryState>>,
    snapshot: ActiveDeviceLease,
}

impl DeviceLease {
    pub fn info(&self) -> &ActiveDeviceLease {
        &self.snapshot
    }
}

impl Drop for DeviceLease {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .active
            .retain(|lease| lease.lease_id != self.snapshot.lease_id);
    }
}
