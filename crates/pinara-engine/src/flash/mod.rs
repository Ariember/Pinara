mod backends;
mod device_lock;
mod discovery;
pub mod usb_probes;
pub(crate) use backends::resolve_exact_pyocd_probe_uid;
pub use backends::{
    CubeProbeRequest, RoutedFlashRequest, StLinkMaintenanceInspectRequest,
    StLinkMaintenanceOutcome, StLinkMaintenanceRequest, StLinkMaintenanceSession,
    run_cube_probe_check, run_routed_flash_pipeline, run_stlink_maintenance,
};
pub use usb_probes::{
    ProbeInventory, ProbeResolution, RawUsbProbeCandidate, RusbProbeObservation, STLINK_PRODUCTS,
    decode_usb_serial, deduplicate_usb_probe_candidates, enumerate_probes, reconcile_usb_discovery,
};
mod openocd;
pub(crate) use openocd::verify_artifact_snapshot;

pub use device_lock::{ActiveDeviceLease, DeviceLease, DeviceLockRegistry};
pub use openocd::{
    DEFAULT_FLASH_LOG_BATCH_INTERVAL, DEFAULT_FLASH_LOG_BATCH_MAX_CHUNKS, FlashEvent,
    FlashLogBatch, FlashLogChunk, FlashRequest, FlashRunOutcome, ProbeCheckOutcome,
    ProbeCheckRequest, run_openocd_flash_pipeline, run_openocd_probe_check,
    run_openocd_probe_check_with_scripts,
};
