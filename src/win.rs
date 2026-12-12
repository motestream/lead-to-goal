use crate::common::{LtgError, LtgResult, hex_encode};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

#[derive(Debug, Clone)]
pub struct SpawnOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: i64,
    pub output_bytes: Vec<u8>,
    pub truncated: bool,
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut bytes = vec![0; num_bytes];
    if !bytes.is_empty() {
        os::fill_random(&mut bytes);
    }
    hex_encode(&bytes)
}

pub fn normalize_final_path(path: &Path) -> LtgResult<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    loop {
        match os::final_path(ancestor) {
            Ok(mut resolved) => {
                resolved.extend(suffix.into_iter().rev());
                return Ok(resolved);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (ancestor.parent(), ancestor.file_name()) else {
                    return Err(err.into());
                };
                suffix.push(name);
                ancestor = parent;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

pub fn to_git_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    let Some(unprefixed) = text.strip_prefix(r"\\?\") else {
        return text.replace('\\', "/");
    };
    let (short, unc) = match unprefixed.split_at_checked(4) {
        Some((prefix, tail)) if prefix.eq_ignore_ascii_case("UNC\\") => (tail, "//"),
        _ => (unprefixed, ""),
    };
    if unc.len() + short.encode_utf16().count() >= 248 {
        return text.into_owned();
    }
    format!("{unc}{}", short.replace('\\', "/"))
}

pub fn to_win_io_path(path: &Path) -> PathBuf {
    os::io_path(path)
}

pub fn to_win_child_cwd(path: &Path) -> PathBuf {
    os::child_cwd(path)
}

fn create_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub fn lock_file_exclusive(path: &Path) -> LtgResult<FileLock> {
    let path = to_win_io_path(path);
    create_parent(&path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    os::lock(&file)?;
    Ok(FileLock { _file: file })
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> LtgResult<()> {
    let path = to_win_io_path(path);
    create_parent(&path)?;
    let mut name = path
        .file_name()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination requires a file name",
            )
        })?
        .to_os_string();
    name.push(format!(
        ".tmp.{}.{}.{}",
        std::process::id(),
        os::thread_id(),
        random_hex(4)
    ));
    let temp = to_win_io_path(&path.with_file_name(name));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| os::replace(&temp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(result?)
}

/// Atomically claim a spent-ticket path. An existing claim returns false.
pub fn claim_ticket_atomic(spent_lock_path: &Path, content: &[u8]) -> LtgResult<bool> {
    let path = to_win_io_path(spent_lock_path);
    create_parent(&path)?;
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(content)?;
            file.sync_all()?;
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Allow regular files/directories and Microsoft cloud placeholders.
pub fn check_reparse_safe(path: &Path) -> LtgResult<bool> {
    Ok(os::reparse_safe(&to_win_io_path(path))?)
}

pub fn append_counter_tick(counter_path: &Path) -> LtgResult<u64> {
    let path = to_win_io_path(counter_path);
    create_parent(&path)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(b"1\n")?;
    Ok(file.metadata()?.len() / 2)
}

pub fn spawn_in_job_object(
    exe: &Path,
    args: &[String],
    cwd: &Path,
    extra_env: &[(&str, &str)],
    timeout_s: u64,
    max_capture_bytes: usize,
) -> LtgResult<SpawnOutput> {
    os::spawn(exe, args, cwd, extra_env, timeout_s, max_capture_bytes)
}

pub fn redirect_stdout_to_nul_and_dup() -> LtgResult<File> {
    os::redirect_stdout()
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::cmp::Ordering;
    use std::ffi::{OsStr, OsString};
    use std::io::Read;
    use std::mem::{size_of, size_of_val, zeroed};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::{Cryptography::*, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::{Console::*, IO::OVERLAPPED, JobObjects::*, Threading::*};

    const BACKSLASH: u16 = b'\\' as u16;
    const VERBATIM_PREFIX: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];

    pub(super) fn fill_random(bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(u32::MAX as usize) {
            let status = unsafe {
                BCryptGenRandom(
                    null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            assert!(
                status >= 0,
                "BCryptGenRandom failed with NTSTATUS {status:#x}"
            );
        }
    }

    pub(super) fn thread_id() -> u32 {
        unsafe { GetCurrentThreadId() }
    }

    fn nul_terminated(text: &OsStr) -> io::Result<Vec<u16>> {
        let mut wide: Vec<_> = text.encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
        }
        wide.push(0);
        Ok(wide)
    }

    fn open_handle(
        path: &[u16],
        access: u32,
        flags: u32,
        inherit: bool,
    ) -> io::Result<OwnedHandle> {
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: inherit.into(),
        };
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &security,
                OPEN_EXISTING,
                flags,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    pub(super) fn final_path(path: &Path) -> io::Result<PathBuf> {
        let name = nul_terminated(io_path(path).as_os_str())?;
        let file = open_handle(&name, 0, FILE_FLAG_BACKUP_SEMANTICS, false)?;
        let mut buffer = vec![0; 256];
        loop {
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
                )
            } as usize;
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            if len >= buffer.len() {
                buffer.resize(len + 1, 0);
                continue;
            }
            buffer.truncate(len);
            if buffer.starts_with(&VERBATIM_PREFIX)
                && let [drive, colon, BACKSLASH, ..] = &mut buffer[VERBATIM_PREFIX.len()..]
                && *colon == u16::from(b':')
                && (u16::from(b'a')..=u16::from(b'z')).contains(drive)
            {
                *drive -= u16::from(b'a' - b'A');
            }
            return Ok(OsString::from_wide(&buffer).into());
        }
    }

    pub(super) fn io_path(path: &Path) -> PathBuf {
        if !path.is_absolute() || path.as_os_str().encode_wide().count() < 248 {
            return path.to_owned();
        }
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        let unc_prefix = [BACKSLASH, BACKSLASH];
        let device_prefix = [BACKSLASH, BACKSLASH, u16::from(b'.'), BACKSLASH];
        if wide.starts_with(&VERBATIM_PREFIX) || wide.starts_with(&device_prefix) {
            return path.to_owned();
        }
        // Resolve dot components before applying the prefix, which disables Win32 path parsing.
        if let Ok(absolute) = std::path::absolute(path) {
            wide = absolute.as_os_str().encode_wide().collect();
        }
        for unit in &mut wide {
            if *unit == u16::from(b'/') {
                *unit = BACKSLASH;
            }
        }
        if wide.starts_with(&VERBATIM_PREFIX) || wide.starts_with(&device_prefix) {
            return OsString::from_wide(&wide).into();
        }
        let mut prefixed = VERBATIM_PREFIX.to_vec();
        if let Some(rest) = wide.strip_prefix(&unc_prefix) {
            prefixed.extend("UNC\\".encode_utf16());
            prefixed.extend(rest);
        } else {
            prefixed.extend(wide);
        }
        OsString::from_wide(&prefixed).into()
    }

    fn is_reserved_dos_device(segment: &[u16]) -> bool {
        let stem = segment
            .split(|&u| u == u16::from(b'.'))
            .next()
            .unwrap_or(segment);
        let len = stem.len();
        if !(3..=4).contains(&len) || !stem.iter().all(|&u| u <= 0x7f) {
            return false;
        }
        let mut ascii = [0u8; 4];
        for (slot, &unit) in ascii.iter_mut().zip(stem) {
            *slot = (unit as u8).to_ascii_uppercase();
        }
        match &ascii[..len] {
            b"CON" | b"PRN" | b"AUX" | b"NUL" => true,
            [b'C', b'O', b'M', d] | [b'L', b'P', b'T', d] => (b'1'..=b'9').contains(d),
            _ => false,
        }
    }

    fn is_win32_representable_tail(tail: &[u16], require_server_share: bool) -> bool {
        if tail.contains(&u16::from(b'/')) {
            return false;
        }
        let trimmed = tail.strip_suffix(&[BACKSLASH]).unwrap_or(tail);
        if trimmed.is_empty() {
            return !require_server_share;
        }
        let mut count = 0usize;
        for seg in trimmed.split(|&u| u == BACKSLASH) {
            if seg.is_empty()
                || seg == [u16::from(b'.')]
                || seg == [u16::from(b'.'), u16::from(b'.')]
                || matches!(
                    seg.last().copied(),
                    Some(u) if u == u16::from(b' ') || u == u16::from(b'.')
                )
                || is_reserved_dos_device(seg)
            {
                return false;
            }
            count += 1;
        }
        !require_server_share || count >= 2
    }

    pub(super) fn child_cwd(path: &Path) -> PathBuf {
        let wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if let Some(rest) = wide.strip_prefix(&VERBATIM_PREFIX) {
            if let [drive, colon, BACKSLASH, tail @ ..] = rest
                && *colon == u16::from(b':')
                && ((u16::from(b'A')..=u16::from(b'Z')).contains(drive)
                    || (u16::from(b'a')..=u16::from(b'z')).contains(drive))
                && rest.len() < 248
                && is_win32_representable_tail(tail, false)
            {
                return OsString::from_wide(rest).into();
            }
            if let [u, n, c, BACKSLASH, tail @ ..] = rest
                && (*u == u16::from(b'U') || *u == u16::from(b'u'))
                && (*n == u16::from(b'N') || *n == u16::from(b'n'))
                && (*c == u16::from(b'C') || *c == u16::from(b'c'))
                && 2 + tail.len() < 248
                && is_win32_representable_tail(tail, true)
            {
                let mut native = Vec::with_capacity(2 + tail.len());
                native.extend_from_slice(&[BACKSLASH, BACKSLASH]);
                native.extend_from_slice(tail);
                return OsString::from_wide(&native).into();
            }
            return path.to_owned();
        }
        io_path(path)
    }

    fn success(result: BOOL) -> io::Result<()> {
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn lock(file: &File) -> io::Result<()> {
        unsafe {
            let mut overlapped: OVERLAPPED = zeroed();
            success(LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                u32::MAX,
                u32::MAX,
                &mut overlapped,
            ))
        }
    }

    impl Drop for FileLock {
        fn drop(&mut self) {
            unsafe {
                UnlockFileEx(
                    self._file.as_raw_handle(),
                    0,
                    u32::MAX,
                    u32::MAX,
                    &mut zeroed(),
                );
            }
        }
    }

    pub(super) fn replace(from: &Path, to: &Path) -> io::Result<()> {
        let from = nul_terminated(from.as_os_str())?;
        let to = nul_terminated(to.as_os_str())?;
        let start = Instant::now();
        let budget = Duration::from_millis(500);
        loop {
            let result = unsafe {
                success(MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                ))
            };
            match result {
                Err(ref err)
                    if matches!(err.raw_os_error(), Some(5 | 32 | 33))
                        && start.elapsed() < budget =>
                {
                    let jitter = (start.elapsed().as_nanos() as u64 ^ u64::from(thread_id())) % 17;
                    std::thread::sleep(
                        Duration::from_millis(8 + jitter)
                            .min(budget.saturating_sub(start.elapsed())),
                    );
                }
                _ => return result,
            }
        }
    }

    pub(super) fn cloud_tag(tag: u32) -> bool {
        tag & 0xffff == 0x901a || tag & 0xffff_0fff == 0x9000_001a
    }

    pub(super) fn reparse_safe(path: &Path) -> io::Result<bool> {
        let path = nul_terminated(path.as_os_str())?;
        unsafe {
            let attrs = GetFileAttributesW(path.as_ptr());
            if attrs == INVALID_FILE_ATTRIBUTES {
                return Err(io::Error::last_os_error());
            }
            if attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                return Ok(true);
            }
            let mut data: WIN32_FIND_DATAW = zeroed();
            let find = FindFirstFileW(path.as_ptr(), &mut data);
            if find == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            FindClose(find);
            Ok(cloud_tag(data.dwReserved0))
        }
    }

    fn duplicate(handle: HANDLE, inherit: bool) -> io::Result<OwnedHandle> {
        let mut copy = null_mut();
        unsafe {
            let this = GetCurrentProcess();
            success(DuplicateHandle(
                this,
                handle,
                this,
                &mut copy,
                0,
                inherit.into(),
                DUPLICATE_SAME_ACCESS,
            ))?;
            Ok(OwnedHandle::from_raw_handle(copy))
        }
    }

    pub(super) fn redirect_stdout() -> LtgResult<File> {
        let original = duplicate(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }, false)?;
        let nul = open_handle(&nul_terminated(OsStr::new("NUL"))?, GENERIC_WRITE, 0, false)?;
        unsafe { success(SetStdHandle(STD_OUTPUT_HANDLE, nul.as_raw_handle()))? };
        // The process-wide standard handle must remain open after this call.
        let _ = nul.into_raw_handle();
        Ok(File::from(original))
    }

    fn push_quoted(line: &mut Vec<u16>, arg: &OsStr) -> io::Result<()> {
        const QUOTE: u16 = b'"' as u16;
        const SLASH: u16 = b'\\' as u16;
        line.push(QUOTE);
        let mut backslashes = 0;
        for unit in arg.encode_wide() {
            match unit {
                0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "embedded NUL in argument",
                    ));
                }
                SLASH => {
                    backslashes += 1;
                    continue;
                }
                QUOTE => line.extend(std::iter::repeat_n(SLASH, backslashes + 1)),
                _ => {}
            }
            line.extend(std::iter::repeat_n(SLASH, backslashes));
            line.push(unit);
            backslashes = 0;
        }
        line.extend(std::iter::repeat_n(SLASH, backslashes * 2));
        line.push(QUOTE);
        Ok(())
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CompareStringOrdinal(
            a: *const u16,
            a_len: i32,
            b: *const u16,
            b_len: i32,
            ignore_case: BOOL,
        ) -> i32;
    }

    fn environment(extra_env: &[(&str, &str)]) -> io::Result<Vec<u16>> {
        let compare = |a: &[u16], b: &[u16]| {
            if a.is_empty() || b.is_empty() {
                return a.len().cmp(&b.len());
            }
            match unsafe {
                CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
            } {
                1 => Ordering::Less,
                2 => Ordering::Equal,
                3 => Ordering::Greater,
                _ => a.cmp(b),
            }
        };
        let mut vars: Vec<(Vec<u16>, Vec<u16>)> = std::env::vars_os()
            .map(|(key, value)| (key.encode_wide().collect(), value.encode_wide().collect()))
            .collect();
        vars.sort_by(|a, b| compare(&a.0, &b.0));
        vars.dedup_by(|a, b| compare(&a.0, &b.0).is_eq());
        for &(key, value) in extra_env {
            if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid child environment entry",
                ));
            }
            let entry = (
                key.encode_utf16().collect::<Vec<_>>(),
                value.encode_utf16().collect(),
            );
            match vars.binary_search_by(|(existing, _)| compare(existing, &entry.0)) {
                Ok(index) => vars[index] = entry,
                Err(index) => vars.insert(index, entry),
            }
        }
        let mut block = Vec::new();
        for (key, value) in vars {
            block.extend(key);
            block.push(b'=' as u16);
            block.extend(value);
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    // The allocation outlives STARTUPINFOEXW and is pointer-aligned.
    struct Attributes(Vec<usize>);

    impl Attributes {
        fn new() -> io::Result<Self> {
            let mut bytes = 0;
            unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
            if bytes == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0; bytes.div_ceil(size_of::<usize>())];
            unsafe {
                success(InitializeProcThreadAttributeList(
                    buffer.as_mut_ptr().cast(),
                    1,
                    0,
                    &mut bytes,
                ))?
            };
            Ok(Self(buffer))
        }

        fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.0.as_mut_ptr().cast()
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
        }
    }

    pub(super) fn spawn(
        exe: &Path,
        args: &[String],
        cwd: &Path,
        extra_env: &[(&str, &str)],
        timeout_s: u64,
        max_capture_bytes: usize,
    ) -> LtgResult<SpawnOutput> {
        let start = Instant::now();
        if exe
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        {
            return Err(LtgError::new(
                "invalid_executable",
                "batch files require an explicit command interpreter",
            ));
        }
        let mut line = Vec::new();
        push_quoted(&mut line, exe.as_os_str())?;
        for arg in args {
            line.push(b' ' as u16);
            push_quoted(&mut line, OsStr::new(arg))?;
        }
        line.push(0);
        let app = nul_terminated(io_path(exe).as_os_str())?;
        let cwd = nul_terminated(child_cwd(cwd).as_os_str())?;
        let env = environment(extra_env)?;
        let (reader, pipe_writer) = io::pipe()?;
        let writer = duplicate(pipe_writer.as_raw_handle(), true)?;
        drop(pipe_writer);
        let stdin = open_handle(&nul_terminated(OsStr::new("NUL"))?, GENERIC_READ, 0, true)?;
        let inherited = [stdin.as_raw_handle(), writer.as_raw_handle()];
        let mut attributes = Attributes::new()?;
        let (job, process) = unsafe {
            success(UpdateProcThreadAttribute(
                attributes.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inherited.as_ptr().cast(),
                size_of_val(&inherited),
                null_mut(),
                null(),
            ))?;
            let mut startup: STARTUPINFOEXW = zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = inherited[0];
            startup.StartupInfo.hStdOutput = inherited[1];
            startup.StartupInfo.hStdError = inherited[1];
            startup.lpAttributeList = attributes.as_ptr();

            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            let job = OwnedHandle::from_raw_handle(handle);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            success(SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ))?;
            let mut info: PROCESS_INFORMATION = zeroed();
            let application = if exe.parent() == Some(Path::new("")) {
                null()
            } else {
                app.as_ptr()
            };
            success(CreateProcessW(
                application,
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_SUSPENDED
                    | CREATE_UNICODE_ENVIRONMENT
                    | CREATE_NO_WINDOW
                    | EXTENDED_STARTUPINFO_PRESENT,
                env.as_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut info,
            ))?;
            let process = OwnedHandle::from_raw_handle(info.hProcess);
            let thread = OwnedHandle::from_raw_handle(info.hThread);
            if let Err(err) = success(AssignProcessToJobObject(
                job.as_raw_handle(),
                process.as_raw_handle(),
            )) {
                TerminateProcess(process.as_raw_handle(), 1);
                return Err(LtgError::new("job_assignment_failed", err.to_string()));
            }
            if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                return Err(io::Error::last_os_error().into());
            }
            (job, process)
        };
        drop(writer);
        drop(stdin);
        let capture =
            std::thread::Builder::new().spawn(move || drain(reader, max_capture_bytes))?;
        let outcome = wait(&job, &process, Duration::from_secs(timeout_s));
        // Descendants can retain the write end after the original process has exited.
        drop(job);
        let (output_bytes, truncated) = capture
            .join()
            .map_err(|_| LtgError::new("capture_failed", "output reader panicked"))??;
        let exit_code = outcome?;
        Ok(SpawnOutput {
            exit_code,
            timed_out: exit_code.is_none(),
            duration_ms: start.elapsed().as_millis().min(i64::MAX as u128) as i64,
            output_bytes,
            truncated,
        })
    }

    fn wait(
        job: &OwnedHandle,
        process: &OwnedHandle,
        timeout: Duration,
    ) -> io::Result<Option<i32>> {
        let start = Instant::now();
        let handle = process.as_raw_handle();
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            let millis = remaining.as_nanos().div_ceil(1_000_000);
            let wait_ms = millis.min(u128::from(u32::MAX - 1)) as u32;
            unsafe {
                match WaitForSingleObject(handle, wait_ms) {
                    WAIT_OBJECT_0 => {
                        let mut code = 0;
                        success(GetExitCodeProcess(handle, &mut code))?;
                        return Ok(Some(code as i32));
                    }
                    WAIT_TIMEOUT if start.elapsed() < timeout => {}
                    WAIT_TIMEOUT => {
                        let terminated = success(TerminateJobObject(job.as_raw_handle(), 1));
                        TerminateProcess(handle, 1);
                        terminated?;
                        success((WaitForSingleObject(handle, INFINITE) == WAIT_OBJECT_0).into())?;
                        return Ok(None);
                    }
                    _ => return Err(io::Error::last_os_error()),
                }
            }
        }
    }

    fn drain(mut reader: io::PipeReader, cap: usize) -> io::Result<(Vec<u8>, bool)> {
        let mut output = Vec::new();
        let mut buffer = [0; 8192];
        let mut truncated = false;
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                return Ok((output, truncated));
            }
            let keep = n.min(cap - output.len());
            output.extend_from_slice(&buffer[..keep]);
            truncated |= keep < n;
        }
    }
}

#[cfg(not(windows))]
mod os {
    use super::*;
    use std::io::Read;

    pub(super) fn fill_random(bytes: &mut [u8]) {
        File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(bytes))
            .expect("could not obtain system randomness");
    }

    pub(super) fn thread_id() -> String {
        format!("{:?}", std::thread::current().id())
    }

    pub(super) fn final_path(path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }

    pub(super) fn io_path(path: &Path) -> PathBuf {
        path.to_owned()
    }

    pub(super) fn child_cwd(path: &Path) -> PathBuf {
        path.to_owned()
    }

    pub(super) fn lock(file: &File) -> io::Result<()> {
        file.lock()
    }

    pub(super) fn replace(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    pub(super) fn reparse_safe(path: &Path) -> io::Result<bool> {
        Ok(!fs::symlink_metadata(path)?.is_symlink())
    }

    pub(super) fn spawn(
        _: &Path,
        _: &[String],
        _: &Path,
        _: &[(&str, &str)],
        _: u64,
        _: usize,
    ) -> LtgResult<SpawnOutput> {
        Err(LtgError::new(
            "unsupported_platform",
            "process jobs require Windows",
        ))
    }

    pub(super) fn redirect_stdout() -> LtgResult<File> {
        Err(LtgError::new(
            "unsupported_platform",
            "standard handle redirection requires Windows",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("ltg-win-{}", random_hex(12)));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn random_hex_shape_and_uniqueness() {
        assert_eq!(random_hex(0), "");
        let random = random_hex(32);
        assert_eq!(random.len(), 64);
        assert!(
            random
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(random, random_hex(32));
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_file() {
        let dir = TempDir::new();
        let path = dir.0.join("state");
        atomic_write_bytes(&path, b"old value").unwrap();
        atomic_write_bytes(&path, b"new").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn only_one_thread_claims_ticket() {
        let dir = TempDir::new();
        let path = dir.0.join("spent").join("a0001.lock");
        let barrier = std::sync::Barrier::new(4);
        let claims = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        claim_ticket_atomic(&path, b"claimed").unwrap()
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| usize::from(thread.join().unwrap()))
                .sum::<usize>()
        });
        assert_eq!(claims, 1);
        assert!(!claim_ticket_atomic(&path, b"overwrite").unwrap());
        assert_eq!(fs::read(path).unwrap(), b"claimed");
    }

    #[test]
    fn git_paths_use_utf16_length_and_preserve_long_verbatim_paths() {
        assert_eq!(to_git_path(Path::new(r"\\?\C:\repo\test")), "C:/repo/test");
        assert_eq!(
            to_git_path(Path::new(r"\\?\UNC\server\share")),
            "//server/share"
        );
        let prefix = r"\\?\C:\";
        let short = format!("{prefix}{}", "😀".repeat(122));
        assert_eq!(
            to_git_path(Path::new(&short)),
            format!("C:/{}", "😀".repeat(122))
        );
        let long = format!("{short}x");
        assert_eq!(to_git_path(Path::new(&long)), long);
        let long_unc = format!(r"\\?\UNC\server\share\{}", "x".repeat(233));
        assert_eq!(to_git_path(Path::new(&long_unc)), long_unc);
    }

    #[cfg(windows)]
    #[test]
    fn windows_io_paths_prefix_long_absolute_paths() {
        let short = Path::new(r"C:\repo");
        assert_eq!(to_win_io_path(short), short);
        let long = format!(r"C:\{}", "x".repeat(245));
        assert_eq!(
            to_win_io_path(Path::new(&long)),
            PathBuf::from(format!(r"\\?\{long}"))
        );
        let tail = format!(r"server\share\{}", "x".repeat(233));
        assert_eq!(
            to_win_io_path(Path::new(&format!(r"\\{tail}"))),
            PathBuf::from(format!(r"\\?\UNC\{tail}"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_child_cwd_strips_representable_verbatim_paths_only() {
        assert_eq!(
            to_win_child_cwd(Path::new(r"\\?\C:\repo\test")),
            PathBuf::from(r"C:\repo\test")
        );
        assert_eq!(
            to_win_child_cwd(Path::new(r"\\?\C:\")),
            PathBuf::from(r"C:\")
        );
        assert_eq!(
            to_win_child_cwd(Path::new(r"\\?\UNC\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            to_win_child_cwd(Path::new(r"C:\repo\test")),
            PathBuf::from(r"C:\repo\test")
        );
        let long_drive = format!(r"\\?\C:\{}", "x".repeat(245));
        assert_eq!(
            to_win_child_cwd(Path::new(&long_drive)),
            PathBuf::from(&long_drive)
        );
        let long_unc = format!(r"\\?\UNC\server\share\{}", "x".repeat(233));
        assert_eq!(
            to_win_child_cwd(Path::new(&long_unc)),
            PathBuf::from(&long_unc)
        );
        for keep in [
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\repo",
            r"\\?\C:\repo\..\other",
            r"\\?\C:\repo.",
            r"\\?\C:\repo ",
            r"\\?\C:\NUL\repo",
            r"\\?\C:\repo/sub",
            r"\\?\C:\repo\\sub",
        ] {
            assert_eq!(
                to_win_child_cwd(Path::new(keep)),
                PathBuf::from(keep),
                "should preserve verbatim path: {keep}"
            );
        }
    }

    #[test]
    fn normalizes_existing_ancestor_and_keeps_missing_suffix() {
        let dir = TempDir::new();
        let normalized = normalize_final_path(&dir.0).unwrap();
        assert_eq!(
            normalize_final_path(&dir.0.join("new").join("file")).unwrap(),
            normalized.join("new").join("file"),
        );
        #[cfg(windows)]
        if let std::path::Component::Prefix(prefix) = normalized.components().next().unwrap()
            && let std::path::Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            assert!(drive.is_ascii_uppercase());
        }
    }

    #[test]
    fn regular_paths_are_reparse_safe() {
        let dir = TempDir::new();
        let file = dir.0.join("file");
        File::create(&file).unwrap();
        assert!(check_reparse_safe(&dir.0).unwrap());
        assert!(check_reparse_safe(&file).unwrap());
        assert!(check_reparse_safe(&dir.0.join("missing")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn cloud_tag_allowlist() {
        for variant in 0..16 {
            assert!(os::cloud_tag(0x9000_001a | (variant << 12)));
        }
        assert!(os::cloud_tag(0x9000_901a));
        for tag in [
            0xa000_000c,
            0xa000_0003,
            0x8000_001b,
            0xa000_001d,
            0x9001_001a,
            0,
        ] {
            assert!(!os::cloud_tag(tag));
        }
    }

    #[test]
    fn counter_ticks_are_stored_as_pairs() {
        let dir = TempDir::new();
        let path = dir.0.join("counters").join("session.cnt");
        assert_eq!(append_counter_tick(&path).unwrap(), 1);
        assert_eq!(append_counter_tick(&path).unwrap(), 2);
        assert_eq!(fs::read(path).unwrap(), b"1\n1\n");
    }

    #[test]
    fn exclusive_lock_is_released_on_drop() {
        let dir = TempDir::new();
        let path = dir.0.join("locks").join("land.lock");
        let lock = lock_file_exclusive(&path).unwrap();
        let other = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        assert!(other.try_lock().is_err());
        drop(lock);
        other.try_lock().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn job_child() {
        match std::env::var("LTG_TEST_JOB_MODE").as_deref() {
            Ok("capture") => {
                println!("child stdout");
                eprintln!("child stderr");
                std::io::stdout()
                    .write_all(&vec![b'a'; 128 * 1024])
                    .unwrap();
            }
            Ok("timeout") => {
                let mut descendant = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "win::tests::job_child", "--nocapture"])
                    .env("LTG_TEST_JOB_MODE", "sleep")
                    .spawn()
                    .unwrap();
                println!("descendant spawned");
                assert!(descendant.wait().unwrap().success());
            }
            Ok("sleep") => std::thread::sleep(std::time::Duration::from_secs(30)),
            _ => {}
        }
    }

    #[cfg(windows)]
    fn run_job(mode: &str, timeout: u64, cap: usize) -> SpawnOutput {
        let dir = TempDir::new();
        spawn_in_job_object(
            &std::env::current_exe().unwrap(),
            &[
                "--exact".into(),
                "win::tests::job_child".into(),
                "--nocapture".into(),
            ],
            &dir.0,
            &[
                ("ltg_test_job_mode", "overridden"),
                ("LTG_TEST_JOB_MODE", mode),
            ],
            timeout,
            cap,
        )
        .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn job_captures_both_streams_and_keeps_draining_past_cap() {
        let output = run_job("capture", 10, 1024);
        assert_eq!(output.exit_code, Some(0));
        assert!(!output.timed_out);
        assert!(output.truncated);
        assert_eq!(output.output_bytes.len(), 1024);
        let text = String::from_utf8_lossy(&output.output_bytes);
        assert!(text.contains("child stdout"));
        assert!(text.contains("child stderr"));
    }

    #[cfg(windows)]
    #[test]
    fn job_kills_child_on_timeout() {
        let output = run_job("timeout", 2, 1024);
        assert!(output.timed_out);
        assert_eq!(output.exit_code, None);
        assert!(String::from_utf8_lossy(&output.output_bytes).contains("descendant spawned"));
        assert!(output.duration_ms < 10_000);
    }

    #[cfg(windows)]
    #[test]
    fn job_uses_non_verbatim_drive_cwd_for_powershell() {
        let dir = TempDir::new();
        let src_dir = dir.0.join("src");
        fs::create_dir(&src_dir).unwrap();
        let canonical = normalize_final_path(&dir.0).unwrap();
        assert!(
            canonical.to_string_lossy().starts_with(r"\\?\"),
            "expected verbatim canonical path, got {canonical:?}"
        );
        let output = spawn_in_job_object(
            Path::new("powershell.exe"),
            &[
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                "(Resolve-Path .\\src).Path".into(),
            ],
            &canonical,
            &[],
            15,
            4096,
        )
        .unwrap();
        assert_eq!(output.exit_code, Some(0));
        let resolved = String::from_utf8_lossy(&output.output_bytes)
            .trim()
            .to_string();
        assert!(
            !resolved.contains(r"\\?\"),
            "PowerShell Resolve-Path should receive a non-verbatim drive cwd, got: {resolved}"
        );
        assert!(
            !resolved.contains("Microsoft.PowerShell.Core\\FileSystem::"),
            "PowerShell Resolve-Path should not return a provider-qualified verbatim path, got: {resolved}"
        );
        assert_eq!(
            normalize_final_path(Path::new(&resolved)).unwrap(),
            normalize_final_path(&src_dir).unwrap()
        );
    }
}
