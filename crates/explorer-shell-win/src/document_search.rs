use std::{
    io::{self, Read as _, Write as _},
    os::windows::io::AsRawHandle as _,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use explorer_model::CancellationToken;
use explorer_search::{ContentMatch, ContentQuery};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::IndexServer::{
            CHUNK_NO_BREAK, CHUNK_TEXT, FILTER_E_END_OF_CHUNKS, FILTER_E_NO_MORE_TEXT,
            FILTER_E_NO_TEXT, FILTER_S_LAST_TEXT, IFILTER_INIT_CANON_HYPHENS,
            IFILTER_INIT_CANON_PARAGRAPHS, IFILTER_INIT_CANON_SPACES,
            IFILTER_INIT_DISABLE_EMBEDDED, IFilter, LoadIFilter, STAT_CHUNK,
        },
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STGM_SHARE_DENY_NONE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT,
            JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        },
        UI::Shell::{PropertiesSystem::IInitializeWithStream, SHCreateStreamOnFileEx},
    },
    core::{GUID, HRESULT, HSTRING, IUnknown, Interface as _, PWSTR},
};

mod office;

const WORKER_MODE: &str = "--document-search-worker";
const MAX_PHRASE_BYTES: usize = 4096;
const MAX_DOCUMENT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_TEXT_UNITS: usize = 4 * 1024 * 1024;
const WORKER_MEMORY_BYTES: usize = 256 * 1024 * 1024;
const WORKER_JOB_FLAGS: JOB_OBJECT_LIMIT = JOB_OBJECT_LIMIT(
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.0
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS.0
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY.0,
);
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(3);
const MATCH: i32 = 0;
const NO_MATCH: i32 = 1;
const TOO_LARGE: i32 = 2;
const UNAVAILABLE: i32 = 3;
const JOB_UNAVAILABLE: i32 = 4;

pub(crate) fn supports(path: &Path) -> bool {
    is_pdf(path) || office::supports(path)
}

fn is_pdf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}
pub(crate) fn matches_document(
    path: &Path,
    query: &ContentQuery,
    cancellation: &CancellationToken,
) -> io::Result<ContentMatch> {
    if cancellation.is_cancelled() {
        return Ok(ContentMatch::Cancelled);
    }
    if query.phrase().len() > MAX_PHRASE_BYTES
        || std::fs::metadata(path)?.len() > MAX_DOCUMENT_BYTES
    {
        return Ok(ContentMatch::TooLarge);
    }
    match_with_worker(
        &std::env::current_exe()?,
        path,
        query.phrase(),
        cancellation,
    )
}

fn match_with_worker(
    executable: &Path,
    path: &Path,
    phrase: &str,
    cancellation: &CancellationToken,
) -> io::Result<ContentMatch> {
    let mut command = Command::new(executable);
    explorer_common::configure_background_command(&mut command);
    let mut child = command
        .arg(WORKER_MODE)
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let outcome = wait_for_document(&mut child, phrase, cancellation);
    // Reap on timeout, cancellation and setup errors as well as normal exit.
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a built SuperExplorer executable and an installed document filter"]
    fn built_document_worker_matches_fixture_and_rejects_unbounded_invocation() {
        let executable = std::env::var_os("SUPEREXPLORER_DOCUMENT_WORKER_EXE")
            .expect("set SUPEREXPLORER_DOCUMENT_WORKER_EXE");
        let fixture = std::env::var_os("SUPEREXPLORER_DOCUMENT_WORKER_FIXTURE")
            .expect("set SUPEREXPLORER_DOCUMENT_WORKER_FIXTURE");
        let fixture = std::fs::canonicalize(fixture).unwrap();
        let cancellation = CancellationToken::default();
        assert_eq!(
            match_with_worker(
                Path::new(&executable),
                &fixture,
                "searchworkerfixturealpha",
                &cancellation
            )
            .unwrap(),
            ContentMatch::Match
        );
        assert_eq!(
            match_with_worker(
                Path::new(&executable),
                &fixture,
                "no-relevant-match-907",
                &cancellation
            )
            .unwrap(),
            ContentMatch::NoMatch
        );
        let mut command = Command::new(executable);
        let mut child = explorer_common::configure_background_command(&mut command)
            .arg(WORKER_MODE)
            .arg(fixture)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"searchworkerfixturealpha")
            .unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(JOB_UNAVAILABLE));
    }
}

fn wait_for_document(
    child: &mut Child,
    phrase: &str,
    cancellation: &CancellationToken,
) -> io::Result<ContentMatch> {
    let _job = limit_worker(child)?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("document worker stdin unavailable"))?;
    let phrase = phrase.as_bytes().to_vec();
    // The child cannot start filtering until it receives EOF. A separate
    // writer keeps a stalled startup within the parent's wall-clock limit.
    let _writer = thread::Builder::new()
        .name("document-search-request".to_owned())
        .spawn(move || {
            let _ = stdin.write_all(&phrase);
        })?;
    let deadline = Instant::now() + DOCUMENT_TIMEOUT;
    loop {
        if cancellation.is_cancelled() {
            return Ok(ContentMatch::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            return match status.code() {
                Some(MATCH) => Ok(ContentMatch::Match),
                Some(NO_MATCH) => Ok(ContentMatch::NoMatch),
                Some(TOO_LARGE) => Ok(ContentMatch::TooLarge),
                Some(JOB_UNAVAILABLE) => Err(io::Error::other(
                    "document worker could not verify its job limits",
                )),
                Some(code) => Err(io::Error::other(format!(
                    "document filter unavailable ({code:#010x})"
                ))),
                None => Err(io::Error::other("document filter unavailable")),
            };
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "document filter timed out",
            ));
        }
        thread::sleep(Duration::from_millis(15));
    }
}

#[allow(
    unsafe_code,
    reason = "Windows Job Objects require native handles and a Win32 limit struct"
)]
fn limit_worker(child: &Child) -> io::Result<crate::native::OwnedHandle> {
    // SAFETY: null inheritance and name create a new unnamed Job Object.
    let raw = unsafe { CreateJobObjectW(None, None) }.map_err(io::Error::other)?;
    // SAFETY: creation succeeded and transferred the only owner of the returned handle.
    let job = unsafe { crate::native::OwnedHandle::from_raw(raw) }
        .ok_or_else(|| io::Error::other("document filter job unavailable"))?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = WORKER_JOB_FLAGS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    limits.ProcessMemoryLimit = WORKER_MEMORY_BYTES;
    // SAFETY: the limit record and both handles remain valid across their synchronous calls.
    unsafe {
        SetInformationJobObject(
            job.get(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            u32::try_from(size_of_val(&limits)).map_err(io::Error::other)?,
        )
        .map_err(io::Error::other)?;
        AssignProcessToJobObject(job.get(), HANDLE(child.as_raw_handle()))
            .map_err(io::Error::other)?;
    }
    Ok(job)
}

#[allow(
    unsafe_code,
    reason = "Windows exposes the process's current job limits through Win32"
)]
fn worker_is_bounded() -> bool {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let Ok(bytes) = u32::try_from(size_of_val(&limits)) else {
        return false;
    };
    // SAFETY: a null job selects the current process's job and limits is writable.
    let queried = unsafe {
        QueryInformationJobObject(
            None,
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            bytes,
            None,
        )
    };
    queried.is_ok()
        && limits.BasicLimitInformation.LimitFlags & WORKER_JOB_FLAGS == WORKER_JOB_FLAGS
        && limits.BasicLimitInformation.ActiveProcessLimit == 1
        && (1..=WORKER_MEMORY_BYTES).contains(&limits.ProcessMemoryLimit)
}

/// Called before app initialization so a filter never runs inside the UI process.
pub fn document_search_worker() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != WORKER_MODE {
        return None;
    }
    let Some(path) = args.next() else {
        return Some(UNAVAILABLE);
    };
    let path = Path::new(&path);
    if args.next().is_some() || !path.is_absolute() || !supports(path) {
        return Some(UNAVAILABLE);
    }
    let mut phrase = String::new();
    if io::stdin()
        .lock()
        .take((MAX_PHRASE_BYTES + 1) as u64)
        .read_to_string(&mut phrase)
        .is_err()
        || phrase.is_empty()
        || phrase.len() > MAX_PHRASE_BYTES
    {
        return Some(UNAVAILABLE);
    }
    // The parent assigns the job before writing or closing the request pipe.
    if !worker_is_bounded() {
        return Some(JOB_UNAVAILABLE);
    }
    let Ok(metadata) = std::fs::metadata(path) else {
        return Some(UNAVAILABLE);
    };
    if !metadata.is_file() {
        return Some(UNAVAILABLE);
    }
    if metadata.len() > MAX_DOCUMENT_BYTES {
        return Some(TOO_LARGE);
    }
    if office::supports(path) {
        return Some(match office::extract(path) {
            Ok(Some(text)) if text.to_lowercase().contains(&phrase) => MATCH,
            Ok(Some(_)) => NO_MATCH,
            Ok(None) => TOO_LARGE,
            Err(_) => UNAVAILABLE,
        });
    }
    Some(match extract_text(path) {
        Ok(Some(text)) if text.to_lowercase().contains(&phrase) => MATCH,
        Ok(Some(_)) => NO_MATCH,
        Ok(None) => TOO_LARGE,
        Err(error) => error.code().0,
    })
}

#[allow(
    unsafe_code,
    reason = "IFilter is a native COM interface and is only used in the bounded worker"
)]
fn extract_text(path: &Path) -> Result<Option<String>, windows::core::Error> {
    let _apartment = crate::sta::ApartmentGuard::initialize()
        .map_err(|_| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
    let filter = load_document_filter(path)?;
    let flags = IFILTER_INIT_CANON_PARAGRAPHS.0
        | IFILTER_INIT_CANON_HYPHENS.0
        | IFILTER_INIT_CANON_SPACES.0
        | IFILTER_INIT_DISABLE_EMBEDDED.0;
    let mut properties = 0;
    // SAFETY: the filter is initialized on this apartment and writes one u32.
    HRESULT(unsafe { filter.Init(flags.cast_unsigned(), &[], &mut properties) }).ok()?;
    let mut text = Vec::new();
    for _ in 0..MAX_TEXT_UNITS {
        let mut chunk = STAT_CHUNK::default();
        // SAFETY: chunk is initialized writable storage for one descriptor.
        let status = HRESULT(unsafe { filter.GetChunk(&mut chunk) });
        if status == FILTER_E_END_OF_CHUNKS {
            return Ok(Some(String::from_utf16_lossy(&text)));
        }
        status.ok()?;
        if chunk.flags.0 & CHUNK_TEXT.0 == 0 {
            continue;
        }
        if chunk.breakType != CHUNK_NO_BREAK && !text.is_empty() {
            text.push(u16::from(b' '));
        }
        let mut buffer = [0_u16; 4096];
        loop {
            let mut count = u32::try_from(buffer.len()).unwrap_or_default();
            // SAFETY: buffer and count are writable and count advertises the actual capacity.
            let status = HRESULT(unsafe { filter.GetText(&mut count, PWSTR(buffer.as_mut_ptr())) });
            if status == FILTER_E_NO_MORE_TEXT || status == FILTER_E_NO_TEXT {
                break;
            }
            status.ok()?;
            let Some(written) = buffer.get(..count as usize) else {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_FAIL,
                ));
            };
            if text.len().saturating_add(written.len()) > MAX_TEXT_UNITS {
                return Ok(None);
            }
            text.extend_from_slice(written);
            if status == FILTER_S_LAST_TEXT || written.is_empty() {
                break;
            }
        }
    }
    Ok(None)
}

#[allow(
    unsafe_code,
    reason = "registered filters are activated and initialized on the worker STA"
)]
fn load_document_filter(path: &Path) -> windows::core::Result<IFilter> {
    let name = HSTRING::from(path.as_os_str());
    let mut raw = std::ptr::null_mut();
    // SAFETY: the path remains live and the output transfers the selected filter interface.
    let result = unsafe { LoadIFilter(&name, None::<&IUnknown>, &raw mut raw) };
    if result.is_ok() && !raw.is_null() {
        // SAFETY: LoadIFilter succeeded and supplied a non-null owned IFilter.
        return Ok(unsafe { IFilter::from_raw(raw) });
    }
    if is_pdf(path) {
        // The Windows PDF filter initializes from a stream, while LoadIFilter
        // only initializes from a path.
        const WINDOWS_PDF_FILTER: GUID = GUID::from_u128(0x6c337b26_3e38_4f98_813b_fba18bab64f5);
        // SAFETY: this runs in the initialized worker apartment. The known PDF
        // class and the read-only stream are kept alive through initialization.
        unsafe {
            let object: IUnknown =
                CoCreateInstance(&WINDOWS_PDF_FILTER, None, CLSCTX_INPROC_SERVER)?;
            let initializer = object.cast::<IInitializeWithStream>()?;
            let stream = SHCreateStreamOnFileEx(&name, STGM_SHARE_DENY_NONE.0, 0, false, None)?;
            initializer.Initialize(&stream, 0)?;
            return object.cast();
        }
    }
    result?;
    Err(windows::core::Error::from_hresult(
        windows::Win32::Foundation::E_FAIL,
    ))
}
