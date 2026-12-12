use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::ffi::{OsStr, c_void};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pinara_core::{PinaraError, TerminalSize};
use tokio::sync::mpsc::{Receiver, Sender, error::TrySendError};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, GetLastError, HANDLE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{COORD, HPCON};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::{TerminalEvent, TerminalSpawnRequest};
use crate::platform::windows::WindowsJobGroup;

const POLL: Duration = Duration::from_millis(20);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const OUTPUT_CHUNK: usize = 8192;
const OUTPUT_SLOTS: usize = 256;
const INPUT_SLOTS: usize = 256;

pub struct TerminalSession {
    pid: u32,
    input: SyncSender<Box<[u8]>>,
    shared: Arc<Shared>,
}

struct Shared {
    stopped: AtomicBool,
    size: AtomicU32,
    write_started: AtomicU64,
    epoch: Instant,
}

impl Shared {
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

impl TerminalSession {
    /// Call on a background thread. Success includes Job assignment and ready I/O workers.
    pub fn spawn(
        request: TerminalSpawnRequest,
    ) -> Result<(Self, Receiver<TerminalEvent>), PinaraError> {
        if request.command.contains('\0') {
            return Err(invalid(pinara_core::tr!("engine.io.terminal_command_nul")));
        }
        let words = pinara_core::command_words(&request.command);
        let first = words
            .first()
            .filter(|word| !word.is_empty())
            .ok_or_else(|| invalid(pinara_core::tr!("engine.io.terminal_empty_command")))?;
        let program = crate::terminal::shells::resolve_shell_executable(first);
        if program.is_empty() || program.contains(['\0', '"']) {
            return Err(invalid(pinara_core::tr!(
                "engine.io.terminal_invalid_executable"
            )));
        }
        let mut command = format!("\"{program}\"");
        for word in &words[1..] {
            command.push(' ');
            command.push_str(&quote_argument(word));
        }
        let mut command = wide(OsStr::new(&command));
        if command.len() > 32767 {
            return Err(invalid(pinara_core::tr!(
                "engine.io.terminal_command_too_long"
            )));
        }
        let environment = environment_block(&request.environment)?;
        let cwd = working_directory(request.cwd)?;
        let api = ConsoleApi::load()?;
        let initial_size = pack_size(request.size);
        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            size: AtomicU32::new(initial_size),
            write_started: AtomicU64::new(0),
            epoch: Instant::now(),
        });
        let (events, receiver) = tokio::sync::mpsc::channel(OUTPUT_SLOTS + 1);
        // Keep the final event deliverable even when the output queue is full.
        let exit = events.clone().try_reserve_owned().map_err(|_| {
            invalid(pinara_core::tr!(
                "engine.io.terminal_exit_reservation_failed"
            ))
        })?;
        let (input, input_rx) = mpsc::sync_channel(INPUT_SLOTS);
        let job = WindowsJobGroup::create().map_err(|error| PinaraError::ProcessJobObject {
            message: error.to_string(),
        })?;
        let (input_read, input_write) = pipe().map_err(|error| {
            invalid(pinara_core::tr!(
                "engine.io.terminal_input_pipe_failed",
                err = error
            ))
        })?;
        let (output_read, output_write) = pipe().map_err(|error| {
            invalid(pinara_core::tr!(
                "engine.io.terminal_output_pipe_failed",
                err = error
            ))
        })?;
        let mut console = 0;
        let result = unsafe {
            (api.create)(
                unpack_size(shared.size.load(Ordering::Relaxed)),
                raw(&input_read),
                raw(&output_write),
                0,
                &mut console,
            )
        };
        if result < 0 {
            return Err(invalid(pinara_core::tr!(
                "engine.io.conpty_create_failed",
                code = format!("{:08X}", result as u32)
            )));
        }
        let mut owner = SessionOwner {
            initial_size,
            shared: Arc::clone(&shared),
            job: Some(job),
            process: None,
            console: Some(PseudoConsole {
                handle: console,
                api,
            }),
            output: Some(output_read),
            reader: None,
            writer: None,
        };
        let attributes = Attributes::new(console).map_err(|error| launch_error(&program, error))?;
        let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Null standard handles let console attachment populate them instead of copying host redirections.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attributes.pointer();
        let mut info: PROCESS_INFORMATION = unsafe { zeroed() };
        let created = unsafe {
            CreateProcessW(
                null(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut info,
            )
        };
        let create_error = (created == 0).then(io::Error::last_os_error);
        // ConPTY keeps its own copies. Local copies would hide EOF from the reader.
        drop(input_read);
        drop(output_write);
        if let Some(error) = create_error {
            return Err(launch_error(&program, error));
        }
        owner.process = Some(unsafe { OwnedHandle::from_raw_handle(info.hProcess) });
        let primary_thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
        owner
            .job
            .as_ref()
            .unwrap()
            .assign_process(info.hProcess)
            .map_err(|error| PinaraError::ProcessJobObject {
                message: error.to_string(),
            })?;

        let (ready, ready_rx) = mpsc::sync_channel(2);
        let output = owner.output.take().unwrap();
        let output_events = events.clone();
        let output_shared = Arc::clone(&shared);
        let reader_ready = ready.clone();
        owner.reader = Some(
            thread::Builder::new()
                .name("conpty-output".into())
                .spawn(move || {
                    let _ = reader_ready.send(());
                    read_output(output, output_events, &output_shared);
                    output_shared.stop();
                })
                .map_err(|error| launch_error(&program, error))?,
        );
        let input_shared = Arc::clone(&shared);
        owner.writer = Some(
            thread::Builder::new()
                .name("conpty-input".into())
                .spawn(move || {
                    let _ = ready.send(());
                    write_input(input_write, input_rx, &input_shared);
                    input_shared.stop();
                })
                .map_err(|error| launch_error(&program, error))?,
        );
        for _ in 0..2 {
            ready_rx.recv_timeout(IO_TIMEOUT).map_err(|_| {
                PinaraError::TimedOut(pinara_core::tr!("engine.io.terminal_io_startup").into())
            })?;
        }
        let (started, started_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("conpty-session".into())
            .spawn(move || {
                if owner.shared.stopped() {
                    let _ = started.send(Err(io::Error::other(
                        pinara_core::tr!("engine.io.terminal_io_closed_during_startup").to_owned(),
                    )));
                    return;
                }
                if unsafe { ResumeThread(raw(&primary_thread)) } == u32::MAX {
                    let _ = started.send(Err(io::Error::last_os_error()));
                    return;
                }
                drop(primary_thread);
                if started.send(Ok(())).is_err() {
                    return;
                }
                let code = owner.wait(&events);
                owner.shutdown();
                if let Some(code) = code {
                    drop(exit.send(TerminalEvent::Exited(code as i32)));
                }
            })
            .map_err(|error| launch_error(&program, error))?;
        match started_rx.recv_timeout(IO_TIMEOUT) {
            Ok(Ok(())) => Ok((
                Self {
                    pid: info.dwProcessId,
                    input,
                    shared,
                },
                receiver,
            )),
            Ok(Err(error)) => Err(launch_error(&program, error)),
            Err(_) => {
                shared.stop();
                Err(PinaraError::TimedOut(
                    pinara_core::tr!("engine.io.terminal_process_startup").into(),
                ))
            }
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Enqueues the whole write without a size cutoff. False means closed, empty, or queue full.
    pub fn write(&self, data: Vec<u8>) -> bool {
        !self.shared.stopped()
            && !data.is_empty()
            && self.input.try_send(data.into_boxed_slice()).is_ok()
    }

    pub fn resize(&self, size: TerminalSize) {
        if !self.shared.stopped() {
            self.shared.size.store(pack_size(size), Ordering::Release);
        }
    }

    pub fn terminate(&self) {
        self.shared.stop();
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.terminate();
    }
}

struct SessionOwner {
    initial_size: u32,
    shared: Arc<Shared>,
    job: Option<WindowsJobGroup>,
    process: Option<OwnedHandle>,
    console: Option<PseudoConsole>,
    output: Option<OwnedHandle>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

impl SessionOwner {
    fn wait(&mut self, events: &Sender<TerminalEvent>) -> Option<u32> {
        let process = raw(self.process.as_ref().unwrap());
        let mut size = self.initial_size;
        let mut termination_started = None;
        loop {
            match unsafe { WaitForSingleObject(process, POLL.as_millis() as u32) } {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    if unsafe { GetExitCodeProcess(process, &mut code) } != 0 {
                        return Some(code);
                    }
                    tracing::error!(error = %io::Error::last_os_error(), "Cannot read terminal exit code");
                    return None;
                }
                WAIT_TIMEOUT => {}
                _ => {
                    tracing::error!(error = %io::Error::last_os_error(), "Cannot wait for terminal process");
                    return None;
                }
            }
            let writing = self.shared.write_started.load(Ordering::Acquire);
            if events.is_closed()
                || self.reader.as_ref().is_some_and(JoinHandle::is_finished)
                || self.writer.as_ref().is_some_and(JoinHandle::is_finished)
                || (writing != 0
                    && self
                        .shared
                        .epoch
                        .elapsed()
                        .as_millis()
                        .saturating_sub((writing - 1) as u128)
                        >= IO_TIMEOUT.as_millis())
            {
                self.shared.stop();
            }
            if self.shared.stopped() {
                if termination_started.is_none() {
                    self.kill();
                    termination_started = Some(Instant::now());
                }
                if termination_started.unwrap().elapsed() >= IO_TIMEOUT {
                    tracing::error!("Terminal process did not signal exit after termination");
                    return None;
                }
            } else {
                let next = self.shared.size.load(Ordering::Acquire);
                if next != size {
                    let console = self.console.as_ref().unwrap();
                    let result = unsafe { (console.api.resize)(console.handle, unpack_size(next)) };
                    if result < 0 {
                        tracing::warn!(hresult = result, "Cannot resize terminal");
                        self.shared.stop();
                    }
                    size = next;
                }
            }
        }
    }

    fn kill(&self) {
        if let Some(job) = &self.job
            && let Err(error) = job.terminate()
        {
            tracing::warn!(%error, "Cannot terminate terminal Job");
        }
        if let Some(process) = &self.process
            && unsafe { WaitForSingleObject(raw(process), 0) } == WAIT_TIMEOUT
            && unsafe { TerminateProcess(raw(process), 1) } == 0
        {
            tracing::warn!(error = %io::Error::last_os_error(), "Cannot terminate terminal process");
        }
    }

    fn shutdown(&mut self) {
        self.shared.stop();
        self.kill();
        drop(self.job.take());
        // On startup failure there may be no reader to drain a closing ConPTY.
        drop(self.output.take());
        if let Some(writer) = &self.writer {
            unsafe {
                CancelSynchronousIo(writer.as_raw_handle());
            }
        }
        // Older Windows waits here, so the output worker must remain alive and draining.
        drop(self.console.take());
        finish_worker(self.writer.take(), Duration::ZERO);
        finish_worker(self.reader.take(), IO_TIMEOUT);
        drop(self.process.take());
    }
}

impl Drop for SessionOwner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn finish_worker(worker: Option<JoinHandle<()>>, drain: Duration) {
    if let Some(worker) = worker {
        let deadline = Instant::now() + drain;
        while !worker.is_finished() {
            if Instant::now() >= deadline {
                // Repeat to cover cancellation racing with entry into ReadFile/WriteFile.
                unsafe {
                    CancelSynchronousIo(worker.as_raw_handle());
                }
            }
            thread::sleep(POLL);
        }
        if worker.join().is_err() {
            tracing::error!("Terminal I/O worker panicked");
        }
    }
}

fn write_input(pipe: OwnedHandle, input: mpsc::Receiver<Box<[u8]>>, shared: &Shared) {
    while !shared.stopped() {
        let data = match input.recv_timeout(POLL) {
            Ok(data) => data,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut remaining = data.as_ref();
        while !remaining.is_empty() && !shared.stopped() {
            shared.write_started.store(
                shared.epoch.elapsed().as_millis() as u64 + 1,
                Ordering::Release,
            );
            let mut written = 0;
            let ok = unsafe {
                WriteFile(
                    raw(&pipe),
                    remaining.as_ptr(),
                    remaining.len().min(OUTPUT_CHUNK) as u32,
                    &mut written,
                    null_mut(),
                )
            };
            shared.write_started.store(0, Ordering::Release);
            if ok == 0 {
                report_pipe_error("write");
                return;
            }
            if written == 0 {
                tracing::warn!("Terminal input pipe made no write progress");
                return;
            }
            remaining = &remaining[written as usize..];
        }
    }
}

fn read_output(pipe: OwnedHandle, events: Sender<TerminalEvent>, shared: &Shared) {
    let mut buffer = [0; OUTPUT_CHUNK];
    loop {
        let mut count = 0;
        if unsafe {
            ReadFile(
                raw(&pipe),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut count,
                null_mut(),
            )
        } == 0
        {
            report_pipe_error("read");
            return;
        }
        if count == 0 {
            return;
        }
        let mut event = TerminalEvent::Output(buffer[..count as usize].to_vec());
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            match events.try_send(event) {
                Ok(()) => break,
                Err(TrySendError::Closed(_)) => return,
                Err(TrySendError::Full(pending)) => {
                    if Instant::now() >= deadline {
                        tracing::warn!(
                            "Terminal output consumer stalled for five seconds; terminating session with truncated output"
                        );
                        shared.stop();
                        return;
                    }
                    event = pending;
                    thread::sleep(POLL);
                }
            }
        }
    }
}

fn report_pipe_error(operation: &str) {
    let error = unsafe { GetLastError() };
    if !matches!(
        error,
        ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_OPERATION_ABORTED
    ) {
        tracing::warn!(operation, win32_error = error, "Terminal pipe I/O failed");
    }
}

type CreateConsole = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type ResizeConsole = unsafe extern "system" fn(HPCON, COORD) -> i32;
type CloseConsole = unsafe extern "system" fn(HPCON);

#[derive(Clone, Copy)]
struct ConsoleApi {
    create: CreateConsole,
    resize: ResizeConsole,
    close: CloseConsole,
}

impl ConsoleApi {
    fn load() -> Result<Self, PinaraError> {
        let unsupported = || invalid(pinara_core::tr!("engine.io.conpty_unsupported"));
        let module = unsafe { GetModuleHandleW(wide(OsStr::new("kernel32.dll")).as_ptr()) };
        if module.is_null() {
            return Err(unsupported());
        }
        // kernel32 remains loaded for the process lifetime. These signatures match windows-sys 0.59.
        unsafe {
            let create = GetProcAddress(module, c"CreatePseudoConsole".as_ptr().cast())
                .ok_or_else(unsupported)?;
            let resize = GetProcAddress(module, c"ResizePseudoConsole".as_ptr().cast())
                .ok_or_else(unsupported)?;
            let close = GetProcAddress(module, c"ClosePseudoConsole".as_ptr().cast())
                .ok_or_else(unsupported)?;
            Ok(Self {
                create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateConsole>(
                    create,
                ),
                resize: std::mem::transmute::<unsafe extern "system" fn() -> isize, ResizeConsole>(
                    resize,
                ),
                close: std::mem::transmute::<unsafe extern "system" fn() -> isize, CloseConsole>(
                    close,
                ),
            })
        }
    }
}

struct PseudoConsole {
    handle: HPCON,
    api: ConsoleApi,
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        unsafe {
            (self.api.close)(self.handle);
        }
    }
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new(console: HPCON) -> io::Result<Self> {
        let mut bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes);
        }
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let pointer = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(pointer, 1, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let attributes = Self(storage);
        if unsafe {
            UpdateProcThreadAttribute(
                attributes.pointer(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console as *const c_void,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(attributes)
    }

    fn pointer(&self) -> *mut c_void {
        self.0.as_ptr().cast_mut().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.pointer());
        }
    }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

fn invalid(message: impl Into<String>) -> PinaraError {
    PinaraError::InvalidState(message.into())
}

fn launch_error(program: &str, error: io::Error) -> PinaraError {
    PinaraError::ProcessSpawn {
        executable: program.into(),
        message: error.to_string(),
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

fn pack_size(size: TerminalSize) -> u32 {
    u32::from(size.cols.clamp(1, i16::MAX as u16))
        | (u32::from(size.rows.clamp(1, i16::MAX as u16)) << 16)
}

fn unpack_size(size: u32) -> COORD {
    COORD {
        X: size as i16,
        Y: (size >> 16) as i16,
    }
}

fn quote_argument(argument: &str) -> String {
    if !argument.is_empty() && !argument.contains([' ', '\t', '\n', '\r', '"']) {
        return argument.to_owned();
    }
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for character in argument.chars() {
        if character == '\\' {
            slashes += 1;
        } else {
            quoted.extend(std::iter::repeat_n(
                '\\',
                if character == '"' {
                    slashes * 2 + 1
                } else {
                    slashes
                },
            ));
            slashes = 0;
            quoted.push(character);
        }
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

fn compare_names(left: &[u16], right: &[u16]) -> CmpOrdering {
    // Both slices include a terminator, including inherited non-UTF-8 Windows names.
    unsafe { CompareStringOrdinal(left.as_ptr(), -1, right.as_ptr(), -1, 1) }.cmp(&CSTR_EQUAL)
}

fn environment_block(overrides: &BTreeMap<String, String>) -> Result<Vec<u16>, PinaraError> {
    for (name, value) in overrides {
        if name.is_empty() || name.contains(['\0', '=']) || value.contains('\0') {
            return Err(invalid(pinara_core::tr!(
                "engine.io.terminal_invalid_environment"
            )));
        }
    }
    let mut entries: Vec<_> = std::env::vars_os()
        .map(|(name, value)| (wide(&name), wide(&value)))
        .collect();
    let defaults = [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "Pinara"),
    ];
    for (name, value) in overrides
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .chain(defaults)
    {
        let name = wide(OsStr::new(name));
        entries.retain(|(existing, _)| compare_names(existing, &name) != CmpOrdering::Equal);
        entries.push((name, wide(OsStr::new(value))));
    }
    entries.sort_by(|left, right| compare_names(&left.0, &right.0));
    let mut block = Vec::new();
    for (name, value) in entries {
        block.extend_from_slice(&name[..name.len() - 1]);
        block.push('=' as u16);
        block.extend(value);
    }
    block.push(0);
    Ok(block)
}

fn working_directory(requested: Option<PathBuf>) -> Result<Vec<u16>, PinaraError> {
    let directory = requested
        .into_iter()
        .chain(std::iter::once_with(|| std::env::current_dir().ok()).flatten())
        .chain(std::iter::once_with(dirs::home_dir).flatten())
        .filter_map(|path| std::path::absolute(path).ok())
        .find(|path| !path.as_os_str().encode_wide().any(|unit| unit == 0) && path.is_dir())
        .ok_or_else(|| invalid(pinara_core::tr!("engine.io.terminal_no_working_directory")))?;
    Ok(wide(directory.as_os_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_is_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<TerminalSession>();
    }

    #[test]
    fn large_paste_is_queued_whole_and_backpressure_is_explicit() {
        let (session, receiver) = input_session(1);
        for length in [128 * 1024, 2 * 1024 * 1024] {
            let paste = vec![b'x'; length];
            assert!(session.write(paste.clone()));
            assert!(!session.write(vec![b'y']));
            assert_eq!(receiver.try_recv().unwrap().as_ref(), paste.as_slice());
        }
        assert!(!session.write(Vec::new()));
        assert!(receiver.try_recv().is_err());
        session.terminate();
        session.terminate();
        assert!(!session.write(vec![b'x'; 128 * 1024]));
    }

    #[test]
    fn burst_of_256_keystrokes_preserves_every_byte_and_reports_saturation() {
        let (session, receiver) = input_session(INPUT_SLOTS);
        for key in 0..256 {
            assert!(session.write(vec![key as u8]));
        }
        assert!(!session.write(vec![b'x']));
        for key in 0..256 {
            assert_eq!(receiver.try_recv().unwrap().as_ref(), &[key as u8]);
        }
        assert!(receiver.try_recv().is_err());
        assert!(session.write(vec![b'y']));
        assert_eq!(receiver.try_recv().unwrap().as_ref(), b"y");
    }

    fn input_session(capacity: usize) -> (TerminalSession, mpsc::Receiver<Box<[u8]>>) {
        let (input, receiver) = mpsc::sync_channel(capacity);
        (
            TerminalSession {
                pid: 0,
                input,
                shared: Arc::new(Shared {
                    stopped: AtomicBool::new(false),
                    size: AtomicU32::new(0),
                    write_started: AtomicU64::new(0),
                    epoch: Instant::now(),
                }),
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn termination_reports_real_exit_and_reaps_descendants_with_redirected_host_stdio() {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };

        let (session, mut events) = TerminalSession::spawn(TerminalSpawnRequest {
            command: concat!(
                "powershell.exe -NoLogo -NoProfile -NonInteractive -Command \"",
                "$si = New-Object System.Diagnostics.ProcessStartInfo; ",
                "$si.FileName = 'powershell.exe'; ",
                "$si.Arguments = '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 60'; ",
                "$si.UseShellExecute = $false; $si.CreateNoWindow = $true; ",
                "$p = [System.Diagnostics.Process]::Start($si); ",
                "[Console]::WriteLine('PINARA_DESCENDANT_' + $p.Id + '_END'); ",
                "Start-Sleep -Seconds 60\"",
            )
            .into(),
            environment: Default::default(),
            cwd: std::env::current_dir().ok(),
            size: TerminalSize {
                cols: 120,
                rows: 24,
            },
        })
        .unwrap();
        let root = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                session.pid(),
            )
        };
        assert!(!root.is_null());
        let root = unsafe { OwnedHandle::from_raw_handle(root) };
        let descendant = tokio::time::timeout(Duration::from_secs(15), async {
            let mut output = String::new();
            loop {
                match events.recv().await.expect("terminal output before exit") {
                    TerminalEvent::Output(bytes) => {
                        output.push_str(&String::from_utf8_lossy(&bytes))
                    }
                    TerminalEvent::Exited(code) => {
                        panic!("terminal exited before descendant marker, code {code}")
                    }
                }
                if let Some((_, suffix)) = output.split_once("PINARA_DESCENDANT_")
                    && let Some((pid, _)) = suffix.split_once("_END")
                {
                    break pid.parse::<u32>().unwrap();
                }
            }
        })
        .await
        .expect("descendant marker through ConPTY");
        let descendant = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, descendant) };
        assert!(!descendant.is_null());
        let descendant = unsafe { OwnedHandle::from_raw_handle(descendant) };
        session.terminate();
        let reported = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let TerminalEvent::Exited(code) =
                    events.recv().await.expect("terminal exit event")
                {
                    break code;
                }
            }
        })
        .await
        .expect("terminal termination");
        let mut actual = 0;
        assert_ne!(unsafe { GetExitCodeProcess(raw(&root), &mut actual) }, 0);
        assert_eq!(reported as u32, actual);
        assert_eq!(
            unsafe { WaitForSingleObject(raw(&descendant), 5000) },
            WAIT_OBJECT_0
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn arguments_follow_windows_backslash_and_quote_rules() {
        for (argument, expected) in [
            ("", "\"\""),
            ("plain", "plain"),
            ("a b", "\"a b\""),
            ("a\tb", "\"a\tb\""),
            ("a\"b", "\"a\\\"b\""),
            ("a\\\"b", "\"a\\\\\\\"b\""),
            ("C:\\plain\\", "C:\\plain\\"),
            ("C:\\含 空格\\", "\"C:\\含 空格\\\\\""),
            ("a b\\\\", "\"a b\\\\\\\\\""),
        ] {
            assert_eq!(quote_argument(argument), expected, "{argument:?}");
        }
    }

    #[test]
    fn size_fits_positive_signed_console_coordinates() {
        for (cols, rows, x, y) in [
            (0, 0, 1, 1),
            (80, 24, 80, 24),
            (u16::MAX, u16::MAX, i16::MAX, i16::MAX),
        ] {
            let coordinate = unpack_size(pack_size(TerminalSize { cols, rows }));
            assert_eq!((coordinate.X, coordinate.Y), (x, y));
        }
    }

    #[test]
    fn environment_rejects_injection_without_echoing_values() {
        for (name, value) in [
            ("", "secret"),
            ("bad=name", "secret"),
            ("bad\0name", "secret"),
            ("valid", "secret\0extra=value"),
        ] {
            let error =
                environment_block(&BTreeMap::from([(name.into(), value.into())])).unwrap_err();
            assert!(!error.to_string().contains("secret"));
        }
    }

    #[test]
    fn environment_overrides_case_insensitively_and_preserves_unicode() {
        let block = environment_block(&BTreeMap::from([
            ("PINARA_CONPTY_CASE_TEST".into(), "old".into()),
            ("pinara_conpty_case_test".into(), "中文\\=value".into()),
            ("term".into(), "overridden".into()),
        ]))
        .unwrap();
        assert_eq!(&block[block.len() - 2..], &[0, 0]);
        let entries: Vec<_> = block
            .split(|unit| *unit == 0)
            .filter(|entry| !entry.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        let matching: Vec<_> = entries
            .iter()
            .filter(|entry| {
                entry
                    .to_ascii_lowercase()
                    .starts_with("pinara_conpty_case_test=")
            })
            .collect();
        assert_eq!(
            matching,
            [&"pinara_conpty_case_test=中文\\=value".to_owned()]
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.to_ascii_lowercase().starts_with("term="))
                .count(),
            1
        );
        assert!(entries.iter().any(|entry| entry == "TERM=xterm-256color"));
    }

    #[test]
    fn invalid_directory_falls_back_to_current_directory() {
        let current = std::env::current_dir().unwrap();
        assert_eq!(
            working_directory(Some(PathBuf::from("invalid\0directory"))).unwrap(),
            wide(current.as_os_str())
        );
    }
}
