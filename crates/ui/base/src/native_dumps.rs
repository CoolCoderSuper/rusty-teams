use std::path::PathBuf;

#[cfg(windows)]
pub fn install(directory: PathBuf, crash_log: PathBuf) {
    windows_impl::install(directory, crash_log);
}

#[cfg(not(windows))]
pub fn install(_directory: PathBuf, _crash_log: PathBuf) {}

#[cfg(windows)]
pub fn heartbeat() {
    windows_impl::heartbeat();
}

#[cfg(not(windows))]
pub fn heartbeat() {}

#[cfg(windows)]
pub fn end_process_copy() -> bool {
    windows_impl::end_process_copy()
}

#[cfg(any(windows, test))]
mod policy {
    use std::time::{Duration, SystemTime};

    pub struct StallDetector {
        threshold: Duration,
        reported: bool,
    }

    impl StallDetector {
        pub fn new(threshold: Duration) -> Self {
            Self {
                threshold,
                reported: false,
            }
        }

        pub fn observe(&mut self, heartbeat_age: Option<Duration>) -> Option<Duration> {
            let age = heartbeat_age?;
            if age < self.threshold {
                self.reported = false;
                return None;
            }
            if self.reported {
                return None;
            }
            self.reported = true;
            Some(age)
        }

        pub fn ignore_current_stall(&mut self) {
            self.reported = true;
        }
    }

    pub fn dumps_to_delete(
        mut dumps: Vec<(String, SystemTime)>,
        maximum_after_write: usize,
    ) -> Vec<String> {
        let keep = maximum_after_write.saturating_sub(1);
        if dumps.len() <= keep {
            return Vec::new();
        }
        dumps.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
        let surplus = dumps.len() - keep;
        dumps.into_iter().take(surplus).map(|dump| dump.0).collect()
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime};

    use windows::Win32::Foundation::{HANDLE, S_FALSE, WIN32_ERROR};
    #[cfg(target_arch = "x86_64")]
    use windows::Win32::System::Diagnostics::Debug::CONTEXT_ALL_AMD64 as CONTEXT_ALL;
    #[cfg(target_arch = "aarch64")]
    use windows::Win32::System::Diagnostics::Debug::CONTEXT_ALL_ARM64 as CONTEXT_ALL;
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, IsProcessSnapshotCallback, MINIDUMP_CALLBACK_INFORMATION,
        MINIDUMP_CALLBACK_INPUT, MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_EXCEPTION_INFORMATION,
        MINIDUMP_TYPE, MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithThreadInfo,
        MiniDumpWithUnloadedModules, MiniDumpWriteDump, SetUnhandledExceptionFilter,
    };
    use windows::Win32::System::Diagnostics::ProcessSnapshotting::{
        HPSS, PSS_CAPTURE_THREAD_CONTEXT, PSS_CAPTURE_THREADS, PSS_CAPTURE_VA_CLONE,
        PSS_CREATE_USE_VM_ALLOCATIONS, PSS_QUERY_VA_CLONE_INFORMATION, PSS_VA_CLONE_INFORMATION,
        PssCaptureSnapshot, PssFreeSnapshot, PssQuerySnapshot,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, TerminateProcess,
    };
    use windows::core::BOOL;

    use super::policy::{StallDetector, dumps_to_delete};

    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const HANG_THRESHOLD: Duration = Duration::from_secs(10);
    const MAX_DUMP_FILES: usize = 5;
    const WATCHDOG_INTERVAL: Duration = Duration::from_secs(1);
    const HANG_DUMP_STOP_TIMEOUT: Duration = Duration::from_secs(1);
    const DUMP_TYPE: MINIDUMP_TYPE = MINIDUMP_TYPE(
        MiniDumpWithThreadInfo.0
            | MiniDumpWithUnloadedModules.0
            | MiniDumpWithIndirectlyReferencedMemory.0,
    );

    struct Paths {
        directory: PathBuf,
        crash_log: PathBuf,
    }

    static PATHS: OnceLock<Paths> = OnceLock::new();
    static STARTED: OnceLock<Instant> = OnceLock::new();
    static LAST_HEARTBEAT_MILLIS: AtomicU64 = AtomicU64::new(0);
    static WRITING: AtomicBool = AtomicBool::new(false);
    static PROCESS_COPY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    pub fn install(directory: PathBuf, crash_log: PathBuf) {
        if fs::create_dir_all(&directory).is_err() {
            return;
        }
        if PATHS
            .set(Paths {
                directory,
                crash_log,
            })
            .is_err()
        {
            return;
        }
        STARTED.get_or_init(Instant::now);
        unsafe {
            SetUnhandledExceptionFilter(Some(exception_filter));
            libc::signal(libc::SIGABRT, abort_handler as *const () as usize);
        }
        let _ = std::thread::Builder::new()
            .name("hang-watchdog".to_owned())
            .spawn(watch_for_hangs);
    }

    pub fn heartbeat() {
        let elapsed = STARTED.get_or_init(Instant::now).elapsed();
        LAST_HEARTBEAT_MILLIS.store(elapsed.as_millis() as u64 + 1, Ordering::Relaxed);
    }

    fn heartbeat_age() -> Option<Duration> {
        let stored = LAST_HEARTBEAT_MILLIS.load(Ordering::Relaxed);
        if stored == 0 {
            return None;
        }
        let elapsed = STARTED.get()?.elapsed();
        Some(elapsed.saturating_sub(Duration::from_millis(stored - 1)))
    }

    fn watch_for_hangs() {
        let mut detector = StallDetector::new(HANG_THRESHOLD);
        loop {
            let sleep_started = Instant::now();
            std::thread::sleep(WATCHDOG_INTERVAL);
            if sleep_started.elapsed() >= HANG_THRESHOLD {
                detector.ignore_current_stall();
            }
            let Some(stalled_for) = detector.observe(heartbeat_age()) else {
                continue;
            };
            report_hang(stalled_for);
        }
    }

    fn report_hang(stalled_for: Duration) {
        let Some(paths) = PATHS.get() else {
            return;
        };
        if WRITING.swap(true, Ordering::SeqCst) {
            return;
        }
        let written = write_hang_dump(&paths.directory);
        WRITING.store(false, Ordering::SeqCst);
        let result = match written {
            Ok(file_name) => format!("dump {file_name}"),
            Err(error) => format!("no dump: {error}"),
        };
        append_crash_log(&format!("hang {}s {result}", stalled_for.as_secs()));
    }

    // Windows 10 keeps the copy of the process behind a snapshot alive, with all its memory, even
    // after the snapshot is freed and the app is gone. Whoever ends first has to end the copy.
    pub fn end_process_copy() -> bool {
        let process = PROCESS_COPY.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if process.is_null() {
            return false;
        }
        let _ = unsafe { TerminateProcess(HANDLE(process), 0) };
        true
    }

    struct Snapshot {
        handle: HPSS,
        process: HANDLE,
    }

    impl Snapshot {
        fn of_this_process() -> windows::core::Result<Self> {
            let mut handle = HPSS::default();
            // The stalled thread may hold the lock of the heap, so the capture must not use it.
            let status = unsafe {
                PssCaptureSnapshot(
                    GetCurrentProcess(),
                    PSS_CAPTURE_VA_CLONE
                        | PSS_CAPTURE_THREADS
                        | PSS_CAPTURE_THREAD_CONTEXT
                        | PSS_CREATE_USE_VM_ALLOCATIONS,
                    Some(CONTEXT_ALL.0),
                    &mut handle,
                )
            };
            WIN32_ERROR(status).ok()?;
            let mut copy = PSS_VA_CLONE_INFORMATION::default();
            let status = unsafe {
                PssQuerySnapshot(
                    handle,
                    PSS_QUERY_VA_CLONE_INFORMATION,
                    (&raw mut copy).cast(),
                    size_of::<PSS_VA_CLONE_INFORMATION>() as u32,
                )
            };
            let snapshot = Self {
                handle,
                process: copy.VaCloneHandle,
            };
            WIN32_ERROR(status).ok()?;
            PROCESS_COPY.store(snapshot.process.0, Ordering::SeqCst);
            Ok(snapshot)
        }

        fn is_intact(&self) -> bool {
            PROCESS_COPY.load(Ordering::SeqCst) == self.process.0
        }
    }

    impl Drop for Snapshot {
        fn drop(&mut self) {
            // The app is ending and another thread may still be using the handle to end the copy.
            if PROCESS_COPY.swap(std::ptr::null_mut(), Ordering::SeqCst) != self.process.0 {
                return;
            }
            unsafe {
                let _ = TerminateProcess(self.process, 0);
                PssFreeSnapshot(GetCurrentProcess(), self.handle);
            }
        }
    }

    // MiniDumpWriteDump suspends every other thread of the process it reads until the file is
    // written. The app may still recover from a hang, so the dump reads a snapshot instead.
    fn write_hang_dump(directory: &Path) -> std::io::Result<String> {
        let snapshot = Snapshot::of_this_process()?;
        let (file_name, file) = create_dump_file(directory, "hang")?;
        let callback = MINIDUMP_CALLBACK_INFORMATION {
            CallbackRoutine: Some(read_from_snapshot),
            CallbackParam: std::ptr::null_mut(),
        };
        let written = unsafe {
            MiniDumpWriteDump(
                HANDLE(snapshot.handle.0),
                GetCurrentProcessId(),
                HANDLE(file.as_raw_handle()),
                DUMP_TYPE,
                None,
                None,
                Some(&callback),
            )
        };
        // A dump of a copy that ended halfway can count as written.
        let written = match written {
            Ok(()) if !snapshot.is_intact() => Err(std::io::Error::other("the app is ending")),
            written => written.map_err(Into::into),
        };
        if written.is_err() {
            drop(file);
            let _ = fs::remove_file(directory.join(&file_name));
        }
        written.map(|()| file_name)
    }

    unsafe extern "system" fn read_from_snapshot(
        _parameter: *mut c_void,
        input: *const MINIDUMP_CALLBACK_INPUT,
        output: *mut MINIDUMP_CALLBACK_OUTPUT,
    ) -> BOOL {
        unsafe {
            if (*input).CallbackType == IsProcessSnapshotCallback.0 as u32 {
                (*output).Anonymous.Status = S_FALSE;
            }
        }
        BOOL(1)
    }

    unsafe extern "system" fn exception_filter(pointers: *const EXCEPTION_POINTERS) -> i32 {
        let code = unsafe {
            pointers
                .as_ref()
                .and_then(|pointers| pointers.ExceptionRecord.as_ref())
                .map(|record| record.ExceptionCode.0)
                .unwrap_or_default()
        };
        let result = describe(write_dump("crash", Some(pointers)));
        append_crash_log(&format!("native crash 0x{code:08x} {result}"));
        EXCEPTION_CONTINUE_SEARCH
    }

    extern "C" fn abort_handler(_signal: i32) {
        let result = describe(write_dump("abort", None));
        append_crash_log(&format!("abort {result}"));
        unsafe {
            libc::signal(libc::SIGABRT, libc::SIG_DFL);
            libc::abort();
        }
    }

    fn describe(file_name: Option<String>) -> String {
        file_name.map_or_else(|| "no dump".to_owned(), |name| format!("dump {name}"))
    }

    fn write_dump(prefix: &str, pointers: Option<*const EXCEPTION_POINTERS>) -> Option<String> {
        let paths = PATHS.get()?;
        // The app can crash while the dump of a hang is being written. Without the copy that
        // dump stops, and this one can start.
        let stopping = end_process_copy().then(Instant::now);
        while WRITING.swap(true, Ordering::SeqCst) {
            if stopping.is_none_or(|since| since.elapsed() >= HANG_DUMP_STOP_TIMEOUT) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let file_name = write_dump_file(paths, prefix, pointers);
        WRITING.store(false, Ordering::SeqCst);
        file_name
    }

    fn write_dump_file(
        paths: &Paths,
        prefix: &str,
        pointers: Option<*const EXCEPTION_POINTERS>,
    ) -> Option<String> {
        let (file_name, file) = create_dump_file(&paths.directory, prefix).ok()?;
        let mut exception_information = pointers.map(|pointers| MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: unsafe { GetCurrentThreadId() },
            ExceptionPointers: pointers as *mut EXCEPTION_POINTERS,
            ClientPointers: BOOL(0),
        });
        let exception_parameter = exception_information
            .as_mut()
            .map(|information| information as *const MINIDUMP_EXCEPTION_INFORMATION);
        let written = unsafe {
            MiniDumpWriteDump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                HANDLE(file.as_raw_handle()),
                DUMP_TYPE,
                exception_parameter,
                None,
                None,
            )
        };
        written.ok().map(|_| file_name)
    }

    fn create_dump_file(directory: &Path, prefix: &str) -> std::io::Result<(String, File)> {
        prune_dumps(directory);
        let file_name = format!(
            "{prefix}-{}.dmp",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        );
        let file = File::create(directory.join(&file_name))?;
        Ok((file_name, file))
    }

    fn prune_dumps(directory: &Path) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let dumps = entries
            .flatten()
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "dmp")
            })
            .map(|entry| {
                let modified = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (entry.file_name().to_string_lossy().into_owned(), modified)
            })
            .collect();
        for file_name in dumps_to_delete(dumps, MAX_DUMP_FILES) {
            let _ = fs::remove_file(directory.join(file_name));
        }
    }

    fn append_crash_log(detail: &str) {
        let Some(paths) = PATHS.get() else {
            return;
        };
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&paths.crash_log)
        {
            let _ = writeln!(
                file,
                "=== {} build {} {detail}",
                chrono::Utc::now().to_rfc3339(),
                crate::version::build_version(),
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::{Mutex, mpsc};

        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        use super::*;

        static ONE_SNAPSHOT: Mutex<()> = Mutex::new(());

        struct DumpedThread {
            id: u32,
            stack_size: u32,
            context_size: u32,
        }

        fn threads(dump: &[u8]) -> Vec<DumpedThread> {
            const THREAD_LIST_STREAM: u32 = 3;
            const THREAD_SIZE: usize = 48;
            let number = |offset: usize| {
                u32::from_le_bytes(dump[offset..offset + 4].try_into().expect("4 bytes"))
            };
            assert_eq!(&dump[..4], b"MDMP");
            let directory = number(12) as usize;
            let list = (0..number(8) as usize)
                .map(|index| directory + index * 12)
                .find(|entry| number(*entry) == THREAD_LIST_STREAM)
                .map(|entry| number(entry + 8) as usize)
                .expect("a list of threads");
            (0..number(list) as usize)
                .map(|index| list + 4 + index * THREAD_SIZE)
                .map(|thread| DumpedThread {
                    id: number(thread),
                    stack_size: number(thread + 32),
                    context_size: number(thread + 40),
                })
                .collect()
        }

        fn is_running(process_id: u32) -> bool {
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) };
            process.is_ok_and(|process| unsafe { CloseHandle(process) }.is_ok())
        }

        #[test]
        fn a_hang_dump_shows_the_other_threads() {
            let _alone = ONE_SNAPSHOT.lock();
            let directory = tempfile::tempdir().expect("temp dir");
            let (started, thread_id) = mpsc::channel();
            let (stop, stopped) = mpsc::channel::<()>();
            let stalled = std::thread::spawn(move || {
                let _ = started.send(unsafe { GetCurrentThreadId() });
                let _ = stopped.recv();
            });
            let stalled_id = thread_id.recv().expect("thread id");

            let file_name = write_hang_dump(directory.path()).expect("a dump");

            drop(stop);
            stalled.join().expect("thread");
            let dump = fs::read(directory.path().join(file_name)).expect("dump file");
            let thread = threads(&dump)
                .into_iter()
                .find(|thread| thread.id == stalled_id)
                .expect("the stalled thread");
            assert!(thread.stack_size > 0);
            assert!(thread.context_size > 0);
        }

        #[test]
        fn the_copy_of_the_process_is_gone_after_the_dump() {
            let _alone = ONE_SNAPSHOT.lock();
            let snapshot = Snapshot::of_this_process().expect("a snapshot");
            let process_id = unsafe { GetProcessId(snapshot.process) };
            assert!(is_running(process_id));

            drop(snapshot);

            let freed = Instant::now();
            while is_running(process_id) {
                assert!(freed.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::policy::{StallDetector, dumps_to_delete};

    fn seconds(value: u64) -> Option<Duration> {
        Some(Duration::from_secs(value))
    }

    #[test]
    fn no_report_before_first_heartbeat() {
        let mut detector = StallDetector::new(Duration::from_secs(10));
        assert_eq!(detector.observe(None), None);
    }

    #[test]
    fn reports_once_after_threshold() {
        let mut detector = StallDetector::new(Duration::from_secs(10));
        assert_eq!(detector.observe(seconds(9)), None);
        assert_eq!(detector.observe(seconds(10)), seconds(10));
        assert_eq!(detector.observe(seconds(11)), None);
        assert_eq!(detector.observe(seconds(30)), None);
    }

    #[test]
    fn rearms_after_heartbeats_resume() {
        let mut detector = StallDetector::new(Duration::from_secs(10));
        assert_eq!(detector.observe(seconds(12)), seconds(12));
        assert_eq!(detector.observe(seconds(1)), None);
        assert_eq!(detector.observe(seconds(15)), seconds(15));
    }

    #[test]
    fn a_stall_over_a_system_sleep_is_not_reported() {
        let mut detector = StallDetector::new(Duration::from_secs(10));
        detector.ignore_current_stall();
        assert_eq!(detector.observe(seconds(3600)), None);
        assert_eq!(detector.observe(seconds(1)), None);
        assert_eq!(detector.observe(seconds(15)), seconds(15));
    }

    fn dump(name: &str, age: u64) -> (String, SystemTime) {
        (
            name.to_owned(),
            SystemTime::UNIX_EPOCH + Duration::from_secs(age),
        )
    }

    #[test]
    fn keeps_room_for_the_new_dump() {
        let dumps = vec![
            dump("e.dmp", 5),
            dump("a.dmp", 1),
            dump("c.dmp", 3),
            dump("b.dmp", 2),
            dump("d.dmp", 4),
        ];
        assert_eq!(dumps_to_delete(dumps, 5), vec!["a.dmp".to_owned()]);
    }

    #[test]
    fn deletes_nothing_below_the_limit() {
        let dumps = vec![dump("a.dmp", 1), dump("b.dmp", 2)];
        assert!(dumps_to_delete(dumps, 5).is_empty());
    }

    #[test]
    fn deletes_all_surplus_oldest_first() {
        let dumps = (1..=8)
            .map(|age| dump(&format!("{age}.dmp"), age))
            .collect();
        assert_eq!(
            dumps_to_delete(dumps, 5),
            vec!["1.dmp", "2.dmp", "3.dmp", "4.dmp"]
        );
    }
}
