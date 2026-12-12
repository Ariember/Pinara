use super::*;
use crate::process::CancelToken;
use crate::serial::{enumerate_serial_ports, open_serial};

#[test]
fn parses_multidigit_aliases_and_rejects_paths() {
    assert_eq!(com_number("COM10"), Some(10));
    assert_eq!(com_number("com256"), Some(256));
    for name in [
        "COM",
        "COM0",
        "LPT1",
        r"\\.\COM10",
        "COM+1",
        "COM10/other",
        "COM💡",
    ] {
        assert_eq!(com_number(name), None);
    }
}

#[test]
fn configures_binary_7e2_even_if_driver_had_flow_control_or_byte_filtering() {
    let mut dcb: DCB = unsafe { zeroed() };
    dcb._bitfield = u32::MAX;
    configure_dcb(
        &mut dcb,
        SerialConfig {
            baud_rate: 19200,
            data_bits: 7,
            parity: SerialParity::Even,
            stop_bits: 2,
        },
    );
    assert_eq!(
        (dcb.BaudRate, dcb.ByteSize, dcb.Parity, dcb.StopBits),
        (19200, 7, EVENPARITY, TWOSTOPBITS)
    );
    assert_eq!(dcb._bitfield, 3);
    configure_dcb(&mut dcb, SerialConfig::default());
    assert_eq!(
        (dcb.BaudRate, dcb.ByteSize, dcb.Parity, dcb.StopBits),
        (115200, 8, NOPARITY, ONESTOPBIT)
    );
    assert_eq!(dcb._bitfield, 1);
}

#[test]
fn classifies_exclusive_open_and_unplug_errors_with_os_detail() {
    for (code, opening, expected) in [
        (ERROR_SHARING_VIOLATION, true, Kind::Busy),
        (ERROR_ACCESS_DENIED, true, Kind::Busy),
        (ERROR_ACCESS_DENIED, false, Kind::Io),
        (ERROR_DEVICE_NOT_CONNECTED, false, Kind::Disconnected),
        (ERROR_FILE_NOT_FOUND, true, Kind::Disconnected),
        (ERROR_SEM_TIMEOUT, false, Kind::Timeout),
    ] {
        let os = io::Error::from_raw_os_error(code as i32);
        let detail = os.to_string();
        let error = io_error("test", os, opening);
        assert_eq!(error.kind, expected);
        assert!(error.message.contains(&detail));
    }
}

#[tokio::test]
async fn enumerates_host_metadata_and_rejects_absent_identity_before_device_io() {
    let ports = enumerate_serial_ports(CancelToken::new()).await.unwrap();
    assert!(
        ports
            .iter()
            .all(|p| !p.device_id.is_empty() && com_number(&p.port_name).is_some())
    );
    assert!(
        ports
            .windows(2)
            .all(|p| com_number(&p[0].port_name) <= com_number(&p[1].port_name))
    );
    // NUL cannot occur in a PnP instance ID. Even a currently present COM10 must be rejected.
    let alias = ports.first().map_or("COM10", |p| &p.port_name);
    let port = SerialPortInfo {
        port_name: alias.into(),
        device_id: "\0".into(),
        friendly_name: None,
    };
    let error = open_serial(port, SerialConfig::default(), CancelToken::new())
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind, Kind::Disconnected);
}

#[tokio::test]
async fn cancelled_open_and_scan_return_without_enumerating() {
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        enumerate_serial_ports(cancel.clone())
            .await
            .unwrap_err()
            .kind,
        Kind::Cancelled
    );
    let port = SerialPortInfo {
        port_name: "COM10".into(),
        device_id: "\0".into(),
        friendly_name: None,
    };
    assert_eq!(
        open_serial(port, SerialConfig::default(), cancel)
            .await
            .err()
            .unwrap()
            .kind,
        Kind::Cancelled
    );
}
