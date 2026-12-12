use std::ffi::OsStr;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::RawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE};
use windows_sys::Win32::Globalization::{
    CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetExitCodeProcess, OpenProcess, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, THREAD_SUSPEND_RESUME,
};

pub const CHILD_CREATION_FLAGS: u32 = CREATE_SUSPENDED | CREATE_NO_WINDOW;

/// RAII wrapper around a Windows Job Object configured with `KILL_ON_JOB_CLOSE`.
///
/// Any child process assigned while suspended will place all of its own children
/// into the same Job Object, preventing grandchild escape on cancel or app exit.
pub struct WindowsJobGroup {
    handle: HANDLE,
}

// Win32 Job Object handles are kernel handles safe to transfer across threads.
unsafe impl Send for WindowsJobGroup {}
unsafe impl Sync for WindowsJobGroup {}

impl WindowsJobGroup {
    pub fn create() -> io::Result<Self> {
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(err);
        }

        Ok(Self { handle })
    }

    pub fn assign_process(&self, process_handle: RawHandle) -> io::Result<()> {
        let ok = unsafe { AssignProcessToJobObject(self.handle, process_handle as HANDLE) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate(&self) -> io::Result<()> {
        let ok = unsafe { TerminateJobObject(self.handle, 1) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for WindowsJobGroup {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = null_mut();
        }
    }
}

/// Resumes all threads belonging to `pid` after it was spawned with `CREATE_SUSPENDED`
/// and attached to its Job Object.
pub fn resume_process_threads(pid: u32) -> io::Result<usize> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    let mut resumed = 0usize;
    let mut entry: THREADENTRY32 = unsafe { zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;

    let mut has_entry = unsafe { Thread32First(snapshot, &raw mut entry) } != 0;
    while has_entry {
        if entry.th32OwnerProcessID == pid {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                let prev_count = unsafe { ResumeThread(thread) };
                unsafe { CloseHandle(thread) };
                if prev_count != u32::MAX {
                    resumed += 1;
                }
            }
        }
        has_entry = unsafe { Thread32Next(snapshot, &raw mut entry) } != 0;
    }

    unsafe { CloseHandle(snapshot) };
    if resumed == 0 {
        return Err(io::Error::other(format!(
            "failed to resume suspended main thread for pid {pid}"
        )));
    }
    Ok(resumed)
}

/// Atomically replaces `dest` with `src` on Windows using `MoveFileExW`.
pub fn replace_file_atomic(src: &Path, dest: &Path) -> io::Result<()> {
    move_file_atomic(src, dest, true)
}

pub fn move_file_atomic(src: &Path, dest: &Path, replace: bool) -> io::Result<()> {
    let src_wide = to_wide_null(src.as_os_str());
    let dest_wide = to_wide_null(dest.as_os_str());
    let ok = unsafe {
        MoveFileExW(
            src_wide.as_ptr(),
            dest_wide.as_ptr(),
            MOVEFILE_WRITE_THROUGH
                | if replace {
                    MOVEFILE_REPLACE_EXISTING
                } else {
                    0
                },
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Decodes raw bytes using the active Windows ANSI Code Page (`CP_ACP`, e.g., CP936/GBK on
/// Chinese Windows). Returns `None` if the byte slice contains invalid characters for `CP_ACP`.
pub fn decode_ansi_acp(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let wide_len = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            null_mut(),
            0,
        )
    };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            wide_len,
        )
    };
    if written <= 0 {
        return None;
    }
    String::from_utf16(&wide[..written as usize]).ok()
}

/// Losslessly encodes UTF-8 `text` into the active Windows ANSI Code Page (`CP_ACP`, e.g., CP936/GBK
/// on Chinese Windows, or CP65001 when Windows UTF-8 ACP is enabled) for MinGW tools such as
/// `arm-none-eabi-gdb.exe` that open narrow `char*` filesystem paths via Win32 `*A` APIs.
///
/// Returns `None` if any character cannot be represented in `CP_ACP` without substitution.
pub fn encode_ansi_acp(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    if text.is_ascii() {
        return Some(text.as_bytes().to_vec());
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let wide_len = i32::try_from(wide.len()).ok()?;
    let mut used_default: i32 = 0;
    // CP_UTF8 (65001) rejects `WC_NO_BEST_FIT_CHARS` and `lpUsedDefaultChar`; probe ACP first.
    let acp = unsafe { windows_sys::Win32::Globalization::GetACP() };
    if acp == 65001 {
        return Some(text.as_bytes().to_vec());
    }
    let byte_len = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide_len,
            null_mut(),
            0,
            null(),
            &raw mut used_default,
        )
    };
    if byte_len <= 0 || used_default != 0 {
        return None;
    }
    let mut out = vec![0u8; byte_len as usize];
    used_default = 0;
    let written = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide_len,
            out.as_mut_ptr(),
            byte_len,
            null(),
            &raw mut used_default,
        )
    };
    if written <= 0 || used_default != 0 {
        return None;
    }
    out.truncate(written as usize);
    Some(out)
}

/// Checks whether a process with `pid` is still active on Windows.
pub fn is_process_alive(pid: u32) -> bool {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut exit_code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &raw mut exit_code) };
    unsafe { CloseHandle(handle) };
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

fn to_wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}
