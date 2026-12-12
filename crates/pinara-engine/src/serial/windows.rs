use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of, size_of_val, zeroed};
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::thread::JoinHandle;

use pinara_core::serial::SerialParity;
use windows_sys::Win32::Devices::Communication::*;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Ioctl::GUID_DEVINTERFACE_COMPORT;
use windows_sys::Win32::System::Registry::*;
use windows_sys::core::w;

use super::{SerialConfig, SerialError, SerialErrorKind as Kind, SerialPortInfo};

#[cfg(test)]
mod tests;

struct DeviceSet(HDEVINFO);

impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

pub(super) fn ports(
    stopped: impl Fn() -> bool,
) -> Result<Vec<(SerialPortInfo, PathBuf)>, SerialError> {
    let set = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_COMPORT,
            null(),
            null_mut(),
            DIGCF_DEVICEINTERFACE | DIGCF_PRESENT,
        )
    };
    if set == INVALID_HANDLE_VALUE as isize {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_enum_ports"
        )));
    }
    let set = DeviceSet(set);
    let mut ports = Vec::new();
    for index in 0.. {
        if stopped() {
            return Err(SerialError::new(
                Kind::Cancelled,
                pinara_core::tr!("engine.serial.enum_cancelled"),
            ));
        }
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..unsafe { zeroed() }
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(
                set.0,
                null(),
                &GUID_DEVINTERFACE_COMPORT,
                index,
                &mut interface,
            )
        } == 0
        {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                break;
            }
            return Err(io_error(
                pinara_core::tr!("engine.serial.action_enum_interface"),
                err,
                false,
            ));
        }
        match interface_info(set.0, &interface) {
            Ok(Some(port)) => ports.push(port),
            Ok(None) => {}
            Err(error) if error.kind == Kind::Disconnected => {} // removed during enumeration
            Err(error) => return Err(error),
        }
    }
    ports.sort_by_key(|(port, _)| com_number(&port.port_name));
    Ok(ports)
}

fn interface_info(
    set: HDEVINFO,
    interface: &SP_DEVICE_INTERFACE_DATA,
) -> Result<Option<(SerialPortInfo, PathBuf)>, SerialError> {
    let mut size = 0;
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(set, interface, null_mut(), 0, &mut size, null_mut())
    };
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(io_error(
            pinara_core::tr!("engine.serial.action_query_interface_len"),
            error,
            false,
        ));
    }
    type Detail = SP_DEVICE_INTERFACE_DETAIL_DATA_W;
    if (size as usize) < size_of::<Detail>() {
        return Err(SerialError::new(
            Kind::Io,
            pinara_core::tr!("engine.serial.invalid_interface_path_len"),
        ));
    }
    // SetupAPI writes a DWORD-aligned header followed by a variable-length UTF-16 path.
    let mut storage = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
    let detail = storage.as_mut_ptr().cast::<Detail>();
    let mut dev = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..unsafe { zeroed() }
    };
    unsafe {
        (*detail).cbSize = size_of::<Detail>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(set, interface, detail, size, null_mut(), &mut dev) == 0
        {
            return Err(last_error(pinara_core::tr!(
                "engine.serial.action_read_interface"
            )));
        }
    }
    let Some(name) = port_name(set, &dev)? else {
        return Ok(None);
    };
    let mut id = [0u16; MAX_DEVICE_ID_LEN as usize];
    if unsafe {
        SetupDiGetDeviceInstanceIdW(set, &dev, id.as_mut_ptr(), id.len() as u32, null_mut())
    } == 0
    {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_read_instance_id"
        )));
    }
    let offset = offset_of!(Detail, DevicePath);
    // Both the pointer and length refer to the full backing allocation, including the flexible array.
    let wide = unsafe {
        std::slice::from_raw_parts(
            storage.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
            (size as usize - offset) / 2,
        )
    };
    let path = PathBuf::from(OsString::from_wide(before_nul(wide)));
    let info = SerialPortInfo {
        port_name: name,
        device_id: String::from_utf16_lossy(before_nul(&id)),
        friendly_name: friendly_name(set, &dev),
    };
    Ok(Some((info, path)))
}

fn before_nul(value: &[u16]) -> &[u16] {
    &value[..value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len())]
}

fn com_number(name: &str) -> Option<u32> {
    let (prefix, digits) = name.split_at_checked(3)?;
    if !prefix.eq_ignore_ascii_case("COM") || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|number| *number > 0)
}

fn port_name(set: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Result<Option<String>, SerialError> {
    let key =
        unsafe { SetupDiOpenDevRegKey(set, dev, DICS_FLAG_GLOBAL, 0, DIREG_DEV, KEY_QUERY_VALUE) };
    if key == INVALID_HANDLE_VALUE {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_read_registry"
        )));
    }
    let mut value = [0u16; 256];
    let mut size = size_of_val(&value) as u32;
    let status = unsafe {
        let status = RegGetValueW(
            key,
            null(),
            w!("PortName"),
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        );
        RegCloseKey(key);
        status
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(io_error(
            pinara_core::tr!("engine.serial.action_read_com_name"),
            io::Error::from_raw_os_error(status as i32),
            false,
        ));
    }
    let name = String::from_utf16_lossy(before_nul(&value));
    Ok(com_number(&name).map(|_| name.to_ascii_uppercase()))
}

fn friendly_name(set: HDEVINFO, dev: &SP_DEVINFO_DATA) -> Option<String> {
    let mut value = [0u16; 256];
    for property in [SPDRP_FRIENDLYNAME, SPDRP_DEVICEDESC] {
        if unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                set,
                dev,
                property,
                null_mut(),
                value.as_mut_ptr().cast(),
                size_of_val(&value) as u32,
                null_mut(),
            )
        } != 0
        {
            return Some(String::from_utf16_lossy(before_nul(&value)));
        }
    }
    None
}

pub(super) fn open(
    port: &SerialPortInfo,
    config: SerialConfig,
    stopped: &impl Fn() -> bool,
) -> Result<File, SerialError> {
    // Open the freshly enumerated interface path. A reused COM alias (including COM10+)
    // cannot redirect a request to the device that replaced the selected instance.
    let (_, path) = ports(stopped)?
        .into_iter()
        .find(|(info, _)| {
            info.device_id.eq_ignore_ascii_case(&port.device_id)
                && info.port_name.eq_ignore_ascii_case(&port.port_name)
        })
        .ok_or_else(|| {
            SerialError::new(
                Kind::Disconnected,
                pinara_core::tr!(
                    "engine.serial.port_disconnected_or_replaced",
                    port = port.port_name
                ),
            )
        })?;
    if stopped() {
        return Err(SerialError::new(
            Kind::Cancelled,
            pinara_core::tr!("engine.serial.open_cancelled"),
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .map_err(|e| {
            io_error(
                pinara_core::tr!("engine.serial.action_open_exclusive"),
                e,
                true,
            )
        })?;
    if stopped() {
        return Err(SerialError::new(
            Kind::Cancelled,
            pinara_core::tr!("engine.serial.open_cancelled"),
        ));
    }
    let handle = file.as_raw_handle();
    let mut dcb = DCB {
        DCBlength: size_of::<DCB>() as u32,
        ..unsafe { zeroed() }
    };
    if unsafe { GetCommState(handle, &mut dcb) } == 0 {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_get_config"
        )));
    }
    configure_dcb(&mut dcb, config);
    if unsafe { SetCommState(handle, &dcb) } == 0 {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_set_config"
        )));
    }
    let timeouts = COMMTIMEOUTS {
        // Return queued bytes immediately or wait at most 25 ms for the first byte.
        ReadIntervalTimeout: u32::MAX,
        ReadTotalTimeoutMultiplier: u32::MAX,
        ReadTotalTimeoutConstant: 25,
        WriteTotalTimeoutMultiplier: 0,
        WriteTotalTimeoutConstant: 250,
    };
    if unsafe { SetCommTimeouts(handle, &timeouts) } == 0 {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_set_timeouts"
        )));
    }
    Ok(file)
}

fn configure_dcb(dcb: &mut DCB, config: SerialConfig) {
    dcb.BaudRate = config.baud_rate;
    dcb.ByteSize = config.data_bits;
    dcb.StopBits = if config.stop_bits == 2 {
        TWOSTOPBITS
    } else {
        ONESTOPBIT
    };
    dcb.Parity = match config.parity {
        SerialParity::None => NOPARITY,
        SerialParity::Odd => ODDPARITY,
        SerialParity::Even => EVENPARITY,
        SerialParity::Mark => MARKPARITY,
        SerialParity::Space => SPACEPARITY,
    };
    // fBinary, plus fParity when requested. Disable XON/XOFF, hardware handshake,
    // byte substitution and NUL stripping inherited from the previous user of the port.
    dcb._bitfield = 1 | (u32::from(config.parity != SerialParity::None) << 1);
}

pub(super) fn interrupt(worker: &JoinHandle<()>) {
    unsafe { CancelSynchronousIo(worker.as_raw_handle()) };
}

pub(super) fn discard_pending_output(file: &File) -> Result<(), SerialError> {
    if unsafe { PurgeComm(file.as_raw_handle(), PURGE_TXABORT | PURGE_TXCLEAR) } == 0 {
        return Err(last_error(pinara_core::tr!(
            "engine.serial.action_purge_tx"
        )));
    }
    Ok(())
}

fn last_error(action: &str) -> SerialError {
    io_error(action, io::Error::last_os_error(), false)
}

pub(super) fn io_error(action: &str, error: io::Error, opening: bool) -> SerialError {
    let kind = match error.raw_os_error().map(|e| e as u32) {
        Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED) if opening => Kind::Busy,
        Some(
            ERROR_DEVICE_NOT_CONNECTED
            | ERROR_DEV_NOT_EXIST
            | ERROR_DEVICE_REMOVED
            | ERROR_NO_SUCH_DEVICE
            | ERROR_NO_SUCH_DEVINST
            | ERROR_FILE_NOT_FOUND
            | ERROR_PATH_NOT_FOUND
            | ERROR_INVALID_HANDLE
            | ERROR_GEN_FAILURE
            | ERROR_IO_DEVICE
            | ERROR_BAD_COMMAND
            | ERROR_SERIAL_NO_DEVICE,
        ) => Kind::Disconnected,
        Some(ERROR_SEM_TIMEOUT | ERROR_TIMEOUT) => Kind::Timeout,
        _ => Kind::Io,
    };
    SerialError::new(kind, format!("{action}: {error}"))
}
