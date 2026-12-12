use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
pub(crate) fn create_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}
#[cfg(unix)]
pub(crate) fn create_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::mem::{size_of, zeroed};
    use std::os::windows::{
        ffi::OsStrExt as _,
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE,
            GetLengthSid, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
            OBJECT_INHERIT_ACE, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
            SetSecurityDescriptorControl, SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ, GetDriveTypeW, GetVolumeInformationByHandleW, GetVolumePathNameW,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    fn with_attributes<T>(
        operation: impl FnOnce(&SECURITY_ATTRIBUTES) -> io::Result<T>,
    ) -> io::Result<T> {
        // The token, SID, ACL and descriptor buffers remain alive throughout the OS call.
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _token = OwnedHandle::from_raw_handle(token);
            let mut len = 0;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut user = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
            if GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), len, &mut len) == 0 {
                return Err(io::Error::last_os_error());
            }
            let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let acl_len = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>()
                + GetLengthSid(sid) as usize;
            let mut acl = vec![0usize; acl_len.div_ceil(size_of::<usize>())];
            let acl_ptr = acl.as_mut_ptr().cast::<ACL>();
            let mut descriptor: SECURITY_DESCRIPTOR = zeroed();
            let descriptor_ptr = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
            if InitializeAcl(acl_ptr, acl_len as u32, ACL_REVISION) == 0
                || AddAccessAllowedAceEx(
                    acl_ptr,
                    ACL_REVISION,
                    CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE,
                    FILE_ALL_ACCESS,
                    sid,
                ) == 0
                || InitializeSecurityDescriptor(descriptor_ptr, 1) == 0
                || SetSecurityDescriptorDacl(descriptor_ptr, 1, acl_ptr, 0) == 0
                || SetSecurityDescriptorControl(
                    descriptor_ptr,
                    SE_DACL_PROTECTED,
                    SE_DACL_PROTECTED,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            operation(&SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor_ptr,
                bInheritHandle: 0,
            })
        }
    }
    pub(crate) fn create_dir(path: &Path) -> io::Result<()> {
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut volume = vec![0u16; 32768];
        if unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        // Exit consent covers a local copy, including when configuration lives on a mapped drive.
        if unsafe { GetDriveTypeW(volume.as_ptr()) } == 4 {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        with_attributes(|attributes| {
            if unsafe { CreateDirectoryW(path.as_ptr(), attributes) } == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    }
    pub(crate) fn create_file(path: &Path) -> io::Result<File> {
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        with_attributes(|attributes| {
            let handle = unsafe {
                CreateFileW(
                    path.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ,
                    attributes,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                let file = unsafe { File::from_raw_handle(handle) };
                let mut flags = 0;
                if unsafe {
                    GetVolumeInformationByHandleW(
                        file.as_raw_handle(),
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut flags,
                        std::ptr::null_mut(),
                        0,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                // FILE_PERSISTENT_ACLS and FILE_SUPPORTS_HARD_LINKS are needed before any text is written.
                if flags & (0x8 | 0x0040_0000) != (0x8 | 0x0040_0000) {
                    return Err(io::Error::from(io::ErrorKind::Unsupported));
                }
                Ok(file)
            }
        })
    }
}
#[cfg(windows)]
pub(super) use windows::{create_dir, create_file};
