//! The system HTTP stack for extension `fetch` and Store downloads. Starting a
//! request only enqueues it; a worker polls or waits, AppKit never does.
//!
//! The host process has no sandbox, so a Store extension's fetch is held to the
//! shipped connect policy (HTTPS only) and may not reach this Mac or its network.
//! Trusted extensions and agents keep full freedom. A hostname is resolved and
//! checked at the request and at every redirect; a name that changes its answer
//! between that check and the system stack's own lookup (NSURLSession's,
//! WinHTTP's) is not caught.
use pm_runtime_v8::{Cancellation, Error, FetchRequest, FetchResponse, HostRequest, Result};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use url::{Host, Url};

const MAX_REDIRECTS: usize = 8;

/// Who a request is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    /// Trusted code and the app's own downloads.
    Open,
    /// Confined code: public HTTPS hosts only, also across redirects.
    Public,
    /// `assets.importUrl`, as the shipped app downloads media: public HTTPS
    /// only, across at most five redirects, without credentials.
    Media,
    /// The app's reads of one service (the Store): that origin only, at the
    /// request and before every redirect hop, so a foreign hop is never
    /// contacted and a scheme downgrade is refused.
    Origin(&'static str),
}
/// Media downloads follow at most this many redirects.
const MEDIA_REDIRECTS: usize = 5;

fn local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
}
fn local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || first & 0xfe00 == 0xfc00
        || first & 0xffc0 == 0xfe80
        || first & 0xffc0 == 0xfec0
        || ip.to_ipv4_mapped().is_some_and(local_v4)
}
fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => local_v4(ip),
        IpAddr::V6(ip) => local_v6(ip),
    }
}
/// Worker-only: a hostname is looked up here.
fn admit(url: &str, reach: Reach) -> Result<()> {
    if reach == Reach::Open {
        return Ok(());
    }
    if let Reach::Origin(origin) = reach {
        let origin = Url::parse(origin).map_err(|_| Error::Invalid("origin"))?;
        return match Url::parse(url) {
            Ok(url) if url.origin() == origin.origin() => Ok(()),
            _ => Err(Error::Host(format!(
                "A request to {} was sent elsewhere",
                origin.origin().ascii_serialization()
            ))),
        };
    }
    let refused = || Error::Host(format!("Extensions cannot reach {url}"));
    let parsed = Url::parse(url).map_err(|_| Error::Invalid("request URL"))?;
    if parsed.scheme() != "https" {
        return Err(refused());
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    match parsed.host().ok_or_else(refused)? {
        Host::Ipv4(ip) if local_v4(ip) => Err(refused()),
        Host::Ipv6(ip) if local_v6(ip) => Err(refused()),
        Host::Ipv4(_) | Host::Ipv6(_) => Ok(()),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if name == "localhost" || name.ends_with(".localhost") || name.ends_with(".local") {
                return Err(refused());
            }
            let found = (name.as_str(), port).to_socket_addrs();
            // An unresolvable name fails in NSURLSession with its own message.
            if found.is_ok_and(|mut found| found.any(|address| local(address.ip()))) {
                return Err(refused());
            }
            Ok(())
        }
    }
}

/// Credentials set for one origin never follow a redirect to another.
fn same_origin(a: &str, b: &str) -> bool {
    match (Url::parse(a), Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

type Slot = Arc<Mutex<Option<Result<FetchResponse>>>>;

/// WinHTTP, the Windows system stack (its trust store and proxy settings):
/// one session per request on its own thread, synchronous, with no cookies,
/// automatic logon or automatic redirects. Each hop is `admit`ted here before
/// it is contacted, as NSURLSession's redirect delegate does on macOS.
#[cfg(windows)]
mod system {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR};

    /// WINHTTP_DECOMPRESSION_FLAG_ALL: gzip and deflate, as NSURLSession decodes.
    const DECOMPRESS_ALL: u32 = 3;
    /// Headers WinHTTP writes itself, as NSURLSession reserves them.
    const RESERVED: [&str; 3] = ["Content-Length", "Host", "Connection"];
    const CREDENTIALS: [&str; 3] = ["Authorization", "Cookie", "Proxy-Authorization"];

    /// The request handle in flight; `cancel` closes it, which aborts the
    /// blocking WinHTTP call on the request's thread.
    #[derive(Default)]
    struct Live {
        handle: Mutex<usize>,
        cancelled: AtomicBool,
    }
    pub struct Task(Arc<Live>);
    impl Task {
        pub fn cancel(&self) {
            self.0.cancelled.store(true, Ordering::Release);
            close_live(&self.0);
        }
    }
    fn close_live(live: &Live) {
        let mut handle = live.handle.lock().unwrap();
        if *handle != 0 {
            // SAFETY: a request handle this module opened and has not closed.
            let _ = unsafe { WinHttpCloseHandle(*handle as *mut c_void) };
            *handle = 0;
        }
    }

    /// A session or connection handle, closed when dropped.
    struct Handle(*mut c_void);
    impl Handle {
        fn new(raw: *mut c_void) -> Result<Self> {
            if raw.is_null() {
                Err(failure(windows::core::Error::from_thread()))
            } else {
                Ok(Self(raw))
            }
        }
        fn set(&self, option: u32, value: u32) -> windows::core::Result<()> {
            // SAFETY: a live handle and a u32 option value.
            unsafe {
                WinHttpSetOption(
                    Some(self.0.cast_const()),
                    option,
                    Some(&value.to_ne_bytes()),
                )
            }
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle this module opened, closed once.
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    /// NSURLSession's wording for the common failures.
    fn failure(error: windows::core::Error) -> Error {
        let code = error.code().0 as u32 & 0xffff;
        Error::Host(match code {
            12002 => "The request timed out.".into(),
            12007 => "A server with the specified hostname could not be found.".into(),
            12029 | 12030 => "Could not connect to the server.".into(),
            12017 => "cancelled".into(),
            12037 | 12038 | 12044 | 12045 | 12169 | 12175 => {
                "An SSL error has occurred and a secure connection to the server cannot be made."
                    .into()
            }
            _ => format!("The network request failed (WinHTTP error {code})."),
        })
    }

    pub fn start(
        input: &FetchRequest,
        reach: Reach,
        result: Slot,
        chunks: Option<std::sync::mpsc::Sender<Streamed>>,
    ) -> Result<Task> {
        Url::parse(&input.url).map_err(|_| Error::Invalid("request URL"))?;
        let live = Arc::new(Live::default());
        let (input, task) = (input.clone(), live.clone());
        std::thread::spawn(move || {
            let outcome = run(&input, reach, &task, chunks.as_ref());
            let outcome = if task.cancelled.load(Ordering::Acquire) {
                Err(Error::Host("cancelled".into()))
            } else {
                outcome
            };
            *result.lock().unwrap() = Some(outcome);
        });
        Ok(Task(live))
    }

    fn field<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn run(
        input: &FetchRequest,
        reach: Reach,
        live: &Live,
        chunks: Option<&std::sync::mpsc::Sender<Streamed>>,
    ) -> Result<FetchResponse> {
        // SAFETY: a null-terminated agent name and no named proxy.
        let session = Handle::new(unsafe {
            WinHttpOpen(
                &HSTRING::from("Powermove"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        })?;
        let _ = session.set(WINHTTP_OPTION_DECOMPRESSION, DECOMPRESS_ALL);
        let limit = if reach == Reach::Media {
            MEDIA_REDIRECTS
        } else {
            MAX_REDIRECTS
        };
        let (mut url, mut method) = (input.url.clone(), input.method.clone());
        let (mut headers, mut body) = (input.headers.clone(), &input.body[..]);
        let mut redirects = 0;
        loop {
            let exchange = Exchange::send(&session, &url, &method, &headers, body, input, live)?;
            let status = exchange.status()?;
            let fields = exchange.headers()?;
            let location = matches!(status, 301 | 302 | 303 | 307 | 308)
                .then(|| field(&fields, "Location"))
                .flatten();
            let Some(location) = location else {
                if let Some(chunks) = chunks {
                    let _ = chunks.send(Streamed::Status(status));
                }
                // A declared size over the limit stops before any body arrives.
                let declared = field(&fields, "Content-Length").and_then(|v| v.trim().parse().ok());
                if declared.is_some_and(|size: u64| size > input.max_response_bytes as u64) {
                    return Err(Error::Quota("response bytes"));
                }
                let body = exchange.read(input.max_response_bytes, chunks)?;
                return Ok(FetchResponse {
                    status,
                    url,
                    headers: fields,
                    body,
                });
            };
            let next = Url::parse(&url)
                .and_then(|base| base.join(location))
                .map_err(|_| Error::Host("The redirect's location is invalid".into()))?
                .to_string();
            redirects += 1;
            if redirects > limit {
                return Err(Error::Host("Too many redirects".into()));
            }
            admit(&next, reach)?;
            if !same_origin(&url, &next) {
                headers
                    .retain(|(name, _)| !CREDENTIALS.iter().any(|c| name.eq_ignore_ascii_case(c)));
            }
            // As browsers and NSURLSession: 303, and POST across 301 or 302, become GET.
            if (status == 303 && method != "HEAD")
                || (matches!(status, 301 | 302) && method == "POST")
            {
                method = "GET".into();
                body = &[];
                headers.retain(|(name, _)| !name.eq_ignore_ascii_case("Content-Type"));
            }
            url = next;
        }
    }

    /// One request and its response on a connection of `session`.
    struct Exchange<'a> {
        _connect: Handle,
        request: *mut c_void,
        live: &'a Live,
    }
    impl Drop for Exchange<'_> {
        fn drop(&mut self) {
            close_live(self.live);
        }
    }
    impl<'a> Exchange<'a> {
        fn send(
            session: &Handle,
            url: &str,
            method: &str,
            headers: &[(String, String)],
            body: &[u8],
            input: &FetchRequest,
            live: &'a Live,
        ) -> Result<Self> {
            let parsed = Url::parse(url).map_err(|_| Error::Invalid("request URL"))?;
            let secure = match parsed.scheme() {
                "https" => true,
                "http" => false,
                _ => return Err(Error::Host(format!("Unsupported URL {url}"))),
            };
            let host = match parsed.host() {
                Some(Host::Ipv6(ip)) => ip.to_string(),
                Some(host) => host.to_string(),
                None => return Err(Error::Invalid("request URL")),
            };
            let port = parsed
                .port_or_known_default()
                .unwrap_or(if secure { 443 } else { 80 });
            let path = &parsed[url::Position::BeforePath..url::Position::AfterQuery];
            let mut lines = String::new();
            for (name, value) in headers {
                if [name, value].iter().any(|s| s.contains(['\r', '\n'])) {
                    return Err(Error::Invalid("request header"));
                }
                if !RESERVED.iter().any(|r| name.eq_ignore_ascii_case(r)) {
                    lines.push_str(&format!("{name}: {value}\r\n"));
                }
            }
            let lines: Vec<u16> = lines.encode_utf16().collect();
            let length = u32::try_from(body.len()).map_err(|_| Error::Invalid("request body"))?;
            let timeout = input
                .deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis();
            if timeout == 0 {
                return Err(Error::Host("Request timed out".into()));
            }
            let timeout = timeout.min(i32::MAX as u128) as i32;
            let flags =
                WINHTTP_FLAG_ESCAPE_DISABLE.0 | if secure { WINHTTP_FLAG_SECURE.0 } else { 0 };
            // SAFETY: live handles and null-terminated strings that outlive each call.
            unsafe {
                let connect =
                    Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
                let request = WinHttpOpenRequest(
                    connect.0,
                    &HSTRING::from(method),
                    &HSTRING::from(path),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_OPEN_REQUEST_FLAGS(flags),
                );
                let request = Handle::new(request)?;
                let raw = request.0;
                std::mem::forget(request);
                {
                    let mut handle = live.handle.lock().unwrap();
                    *handle = raw as usize;
                }
                let exchange = Self {
                    _connect: connect,
                    request: raw,
                    live,
                };
                if live.cancelled.load(Ordering::Acquire) {
                    return Err(Error::Host("cancelled".into()));
                }
                let set = |option: u32, value: u32| {
                    WinHttpSetOption(Some(raw.cast_const()), option, Some(&value.to_ne_bytes()))
                };
                set(
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS,
                )
                .map_err(failure)?;
                set(
                    WINHTTP_OPTION_AUTOLOGON_POLICY,
                    WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
                )
                .map_err(failure)?;
                WinHttpSetTimeouts(raw, timeout, timeout, timeout, timeout).map_err(failure)?;
                WinHttpSendRequest(
                    raw,
                    (!lines.is_empty()).then_some(&lines[..]),
                    (!body.is_empty()).then_some(body.as_ptr().cast()),
                    length,
                    length,
                    0,
                )
                .map_err(failure)?;
                WinHttpReceiveResponse(raw, std::ptr::null_mut()).map_err(failure)?;
                Ok(exchange)
            }
        }

        fn status(&self) -> Result<u16> {
            let (mut status, mut size) = (0u32, 4u32);
            // SAFETY: a u32 buffer of the size given.
            unsafe {
                WinHttpQueryHeaders(
                    self.request,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    PCWSTR::null(),
                    Some((&raw mut status).cast()),
                    &mut size,
                    std::ptr::null_mut(),
                )
            }
            .map_err(failure)?;
            Ok(status as u16)
        }

        /// The response's headers, repeated names joined with ", " as
        /// NSHTTPURLResponse's `allHeaderFields` does.
        fn headers(&self) -> Result<Vec<(String, String)>> {
            let query = |buffer: Option<&mut [u16]>, size: &mut u32| {
                // SAFETY: a buffer of `size` bytes, or none to ask for the size.
                unsafe {
                    WinHttpQueryHeaders(
                        self.request,
                        WINHTTP_QUERY_RAW_HEADERS_CRLF,
                        PCWSTR::null(),
                        buffer.map(|b| b.as_mut_ptr().cast()),
                        size,
                        std::ptr::null_mut(),
                    )
                }
            };
            let mut size = 0u32;
            let _ = query(None, &mut size);
            let mut buffer = vec![0u16; size as usize / 2 + 1];
            query(Some(&mut buffer), &mut size).map_err(failure)?;
            let raw = String::from_utf16_lossy(&buffer[..size as usize / 2]);
            let mut headers: Vec<(String, String)> = vec![];
            for line in raw.split("\r\n").skip(1) {
                let Some((name, value)) = line.split_once(':') else {
                    continue;
                };
                let (name, value) = (name.trim(), value.trim());
                match headers
                    .iter_mut()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                {
                    Some((_, existing)) => {
                        existing.push_str(", ");
                        existing.push_str(value);
                    }
                    None => headers.push((name.to_owned(), value.to_owned())),
                }
            }
            Ok(headers)
        }

        /// The body, refused once it passes `limit`; a streamed one goes to
        /// `chunks` as it arrives (counted against the limit, never kept).
        /// WinHTTP's synchronous `ReadData` waits for the requested size or
        /// the response's end, so streaming asks how much has arrived first.
        fn read(
            &self,
            limit: usize,
            chunks: Option<&std::sync::mpsc::Sender<Streamed>>,
        ) -> Result<Vec<u8>> {
            let mut buffer = vec![0u8; 64 * 1024];
            let (mut body, mut total) = (vec![], 0usize);
            loop {
                let mut available = 0u32;
                // SAFETY: a live request handle and a u32 out parameter.
                unsafe { WinHttpQueryDataAvailable(self.request, &mut available) }
                    .map_err(failure)?;
                if available == 0 {
                    return Ok(body);
                }
                let wanted = available.min(buffer.len() as u32);
                let mut read = 0u32;
                // SAFETY: a buffer at least `wanted` bytes long.
                unsafe {
                    WinHttpReadData(
                        self.request,
                        buffer.as_mut_ptr().cast(),
                        wanted,
                        &mut read,
                    )
                }
                .map_err(failure)?;
                if read == 0 {
                    return Ok(body);
                }
                let data = &buffer[..read as usize];
                total = total.saturating_add(data.len());
                if total > limit {
                    return Err(Error::Quota("response bytes"));
                }
                match chunks {
                    Some(chunks) => {
                        let _ = chunks.send(Streamed::Data(data.to_vec()));
                    }
                    None => body.extend_from_slice(data),
                }
            }
        }
    }
}

// Elsewhere there is no system network stack yet.
#[cfg(not(any(target_os = "macos", windows)))]
mod system {
    use super::*;

    pub struct Task;
    impl Task {
        pub fn cancel(&self) {}
    }

    pub fn start(
        _input: &FetchRequest,
        _reach: Reach,
        result: Slot,
        _chunks: Option<std::sync::mpsc::Sender<Streamed>>,
    ) -> Result<Task> {
        *result.lock().unwrap() = Some(Err(Error::Host(
            "the system network stack is macOS-only for now".into(),
        )));
        Ok(Task)
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use block2::DynBlock;
    use objc2::{
        AnyThread, DefinedClass, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject, ProtocolObject},
    };
    use objc2_foundation::{
        NSData, NSError, NSHTTPURLResponse, NSMutableCopying, NSMutableURLRequest,
        NSObjectProtocol, NSOperationQueue, NSString, NSTimeInterval, NSURL, NSURLRequest,
        NSURLResponse, NSURLSession, NSURLSessionConfiguration, NSURLSessionDataDelegate,
        NSURLSessionDataTask, NSURLSessionDelegate, NSURLSessionResponseDisposition,
        NSURLSessionTask, NSURLSessionTaskDelegate,
    };

    pub struct Task(Retained<NSURLSessionDataTask>);
    // SAFETY: NSURLSessionTask is documented thread-safe for resume and cancel.
    unsafe impl Send for Task {}
    impl Task {
        pub fn cancel(&self) {
            self.0.cancel();
        }
    }

    struct Delivery {
        limit: usize,
        reach: Reach,
        body: Mutex<Vec<u8>>,
        /// Why the task was cancelled from in here, ahead of its generic error.
        failure: Mutex<Option<Error>>,
        redirects: Mutex<usize>,
        fallback: String,
        result: Slot,
        /// Streamed requests: the status, then body bytes as they arrive.
        chunks: Option<std::sync::mpsc::Sender<Streamed>>,
        streamed: Mutex<usize>,
    }
    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "PMCompatFetchDelegate"]
        #[ivars = Delivery]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}
        unsafe impl NSURLSessionDelegate for Delegate {}
        unsafe impl NSURLSessionTaskDelegate for Delegate {
            #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
            unsafe fn redirected(
                &self,
                _: &NSURLSession,
                task: &NSURLSessionTask,
                _: &NSHTTPURLResponse,
                request: &NSURLRequest,
                done: &DynBlock<dyn Fn(*mut NSURLRequest)>,
            ) {
                let next = request.URL().and_then(|url| url.absoluteString());
                let next = next.map(|url| url.to_string()).unwrap_or_default();
                let delivery = self.ivars();
                let mut count = delivery.redirects.lock().unwrap();
                *count += 1;
                let limit = if delivery.reach == Reach::Media {
                    MEDIA_REDIRECTS
                } else {
                    MAX_REDIRECTS
                };
                let allowed = if *count > limit {
                    Err(Error::Host("Too many redirects".into()))
                } else {
                    admit(&next, delivery.reach)
                };
                drop(count);
                if let Err(error) = allowed {
                    *delivery.failure.lock().unwrap() = Some(error);
                    task.cancel();
                    done.call((std::ptr::null_mut(),));
                    return;
                }
                let previous = task
                    .currentRequest()
                    .and_then(|r| r.URL())
                    .and_then(|url| url.absoluteString())
                    .map(|url| url.to_string())
                    .unwrap_or_default();
                let next_request = request.mutableCopy();
                if !same_origin(&previous, &next) {
                    for name in ["Authorization", "Cookie", "Proxy-Authorization"] {
                        next_request.setValue_forHTTPHeaderField(None, &NSString::from_str(name));
                    }
                }
                done.call((Retained::as_ptr(&next_request) as *mut NSURLRequest,));
            }

            #[unsafe(method(URLSession:task:didCompleteWithError:))]
            fn completed(
                &self,
                session: &NSURLSession,
                task: &NSURLSessionTask,
                error: Option<&NSError>,
            ) {
                let delivery = self.ivars();
                let outcome = match (delivery.failure.lock().unwrap().take(), error) {
                    (Some(failure), _) => Err(failure),
                    (None, Some(error)) => {
                        Err(Error::Host(error.localizedDescription().to_string()))
                    }
                    (None, None) => {
                        let body = std::mem::take(&mut *delivery.body.lock().unwrap());
                        let response = task.response();
                        Ok(response_of(response.as_deref(), &delivery.fallback, body))
                    }
                };
                *delivery.result.lock().unwrap() = Some(outcome);
                session.finishTasksAndInvalidate();
            }
        }
        unsafe impl NSURLSessionDataDelegate for Delegate {
            #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
            unsafe fn responded(
                &self,
                _: &NSURLSession,
                task: &NSURLSessionDataTask,
                response: &NSURLResponse,
                done: &DynBlock<dyn Fn(NSURLSessionResponseDisposition)>,
            ) {
                // A declared size over the limit stops before any body arrives.
                let delivery = self.ivars();
                if let Some(chunks) = &delivery.chunks {
                    let object: &AnyObject = response.as_ref();
                    let status = object
                        .downcast_ref::<NSHTTPURLResponse>()
                        .map_or(200, |http| http.statusCode() as u16);
                    let _ = chunks.send(Streamed::Status(status));
                }
                if response.expectedContentLength() > delivery.limit as i64 {
                    *delivery.failure.lock().unwrap() = Some(Error::Quota("response bytes"));
                    task.cancel();
                    done.call((NSURLSessionResponseDisposition::Cancel,));
                } else {
                    done.call((NSURLSessionResponseDisposition::Allow,));
                }
            }

            #[unsafe(method(URLSession:dataTask:didReceiveData:))]
            fn received(&self, _: &NSURLSession, task: &NSURLSessionDataTask, data: &NSData) {
                let delivery = self.ivars();
                let mut body = delivery.body.lock().unwrap();
                let mut streamed = delivery.streamed.lock().unwrap();
                *streamed = streamed.saturating_add(data.len());
                if body.len().saturating_add(data.len()) > delivery.limit
                    || *streamed > delivery.limit
                {
                    body.clear();
                    *delivery.failure.lock().unwrap() = Some(Error::Quota("response bytes"));
                    task.cancel();
                } else if let Some(chunks) = &delivery.chunks {
                    // Counted against the limit, never kept.
                    let _ = chunks.send(Streamed::Data(data.to_vec()));
                } else {
                    body.extend_from_slice(&data.to_vec());
                }
            }
        }
    );

    fn response_of(
        response: Option<&NSURLResponse>,
        fallback: &str,
        body: Vec<u8>,
    ) -> FetchResponse {
        let http = response.and_then(|r| {
            let object: &AnyObject = r.as_ref();
            object.downcast_ref::<NSHTTPURLResponse>()
        });
        let Some(http) = http else {
            return FetchResponse {
                status: 200,
                url: fallback.to_owned(),
                headers: vec![],
                body,
            };
        };
        let fields = http.allHeaderFields();
        let mut headers = vec![];
        for key in fields.allKeys() {
            if let Some(value) = fields.objectForKey(&*key) {
                let name = key.downcast_ref::<NSString>().map(|s| s.to_string());
                let value = value.downcast_ref::<NSString>().map(|s| s.to_string());
                if let (Some(name), Some(value)) = (name, value) {
                    headers.push((name, value));
                }
            }
        }
        FetchResponse {
            status: http.statusCode() as u16,
            url: http
                .URL()
                .and_then(|u| u.absoluteString())
                .map_or(fallback.to_owned(), |u| u.to_string()),
            headers,
            body,
        }
    }

    /// One session per request: ephemeral, with nowhere to keep or find cookies,
    /// cached bodies or credentials. It is invalidated when its task completes.
    pub fn start(
        input: &FetchRequest,
        reach: Reach,
        result: Slot,
        chunks: Option<std::sync::mpsc::Sender<Streamed>>,
    ) -> Result<Task> {
        let url = NSURL::URLWithString(&NSString::from_str(&input.url))
            .ok_or(Error::Invalid("request URL"))?;
        let request = NSMutableURLRequest::requestWithURL(&url);
        request.setHTTPMethod(&NSString::from_str(&input.method));
        let timeout = input
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        request.setTimeoutInterval(timeout.as_secs_f64() as NSTimeInterval);
        for (name, value) in &input.headers {
            request.setValue_forHTTPHeaderField(
                Some(&NSString::from_str(value)),
                &NSString::from_str(name),
            );
        }
        if !input.body.is_empty() {
            request.setHTTPBody(Some(&NSData::with_bytes(&input.body)));
        }
        let configuration = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        configuration.setHTTPCookieStorage(None);
        configuration.setURLCredentialStorage(None);
        configuration.setURLCache(None);
        configuration.setHTTPShouldSetCookies(false);
        let delegate: Retained<Delegate> = {
            let this = Delegate::alloc().set_ivars(Delivery {
                limit: input.max_response_bytes,
                reach,
                body: Mutex::default(),
                failure: Mutex::default(),
                redirects: Mutex::default(),
                fallback: input.url.clone(),
                result,
                chunks,
                streamed: Mutex::default(),
            });
            // SAFETY: NSObject's designated initializer on a freshly allocated object.
            unsafe { msg_send![super(this), init] }
        };
        // SAFETY: the session retains its delegate until invalidated, and Delegate
        // only touches its own locked state, from the session's serial queue.
        let session = unsafe {
            NSURLSession::sessionWithConfiguration_delegate_delegateQueue(
                &configuration,
                Some(ProtocolObject::from_ref(&*delegate)),
                None::<&NSOperationQueue>,
            )
        };
        let task = session.dataTaskWithRequest(&request);
        task.resume();
        Ok(Task(task))
    }
}

struct Http {
    result: Slot,
    task: Arc<Mutex<Option<system::Task>>>,
    cancelled: Arc<AtomicBool>,
}
impl HostRequest for Http {
    fn poll(&mut self) -> Option<Result<FetchResponse>> {
        self.result.lock().unwrap().take()
    }
    fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(task) = &*self.task.lock().unwrap() {
            task.cancel();
        }
    }
}

/// Starts `request` and returns at once. The body stops at the caller's limit
/// while it arrives; it is never buffered past it.
pub fn fetch(request: FetchRequest, reach: Reach, _: Cancellation) -> Result<Box<dyn HostRequest>> {
    begin(request, reach, None)
}
/// What a streamed request delivers before it completes.
#[derive(Debug)]
pub enum Streamed {
    Status(u16),
    Data(Vec<u8>),
}
/// Starts `request`, sending its status and then its body bytes to `chunks`
/// as they arrive (nothing is buffered); polling settles it with an empty body.
pub fn stream(
    request: FetchRequest,
    reach: Reach,
    chunks: std::sync::mpsc::Sender<Streamed>,
) -> Result<Box<dyn HostRequest>> {
    begin(request, reach, Some(chunks))
}
fn begin(
    request: FetchRequest,
    reach: Reach,
    chunks: Option<std::sync::mpsc::Sender<Streamed>>,
) -> Result<Box<dyn HostRequest>> {
    let http = Http {
        result: Arc::default(),
        task: Arc::default(),
        cancelled: Arc::default(),
    };
    let (result, task, cancelled) = (
        http.result.clone(),
        http.task.clone(),
        http.cancelled.clone(),
    );
    // Name resolution blocks, and the caller may be serving other requests.
    std::thread::spawn(move || {
        let started = admit(&request.url, reach)
            .and_then(|()| system::start(&request, reach, result.clone(), chunks));
        match started {
            Ok(started) => {
                let mut slot = task.lock().unwrap();
                if cancelled.load(Ordering::Acquire) {
                    started.cancel();
                }
                *slot = Some(started);
            }
            Err(error) => *result.lock().unwrap() = Some(Err(error)),
        }
    });
    Ok(Box::new(http))
}

/// Worker-only: the whole response, or the first failure.
pub fn get(url: &str, max_bytes: usize, seconds: u64) -> Result<FetchResponse> {
    request(url, max_bytes, seconds, Reach::Open)
}
/// Worker-only: a read that may not leave `origin`, even by redirect.
pub fn get_within(
    origin: &'static str,
    url: &str,
    max_bytes: usize,
    seconds: u64,
) -> Result<FetchResponse> {
    request(url, max_bytes, seconds, Reach::Origin(origin))
}
/// Worker-only: `assets.importUrl`'s download (`Reach::Media`).
pub fn download(url: &str, max_bytes: usize, seconds: u64) -> Result<FetchResponse> {
    request(url, max_bytes, seconds, Reach::Media)
}
fn request(url: &str, max_bytes: usize, seconds: u64, reach: Reach) -> Result<FetchResponse> {
    send(
        FetchRequest {
            url: url.to_owned(),
            method: "GET".into(),
            headers: vec![],
            body: vec![],
            max_response_bytes: max_bytes,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(seconds),
        },
        reach,
    )
}
/// Worker-only: any method, headers and body, waited for until its deadline.
pub fn send(request: FetchRequest, reach: Reach) -> Result<FetchResponse> {
    let deadline = request.deadline;
    let mut request = fetch(request, reach, Cancellation::default())?;
    loop {
        if let Some(result) = request.poll() {
            return result;
        }
        if std::time::Instant::now() >= deadline {
            request.cancel();
            return Err(Error::Host("Request timed out".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    fn serve(replies: Vec<Vec<u8>>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0; 2048];
                let read = stream.read(&mut buffer).unwrap_or(0);
                seen.push(String::from_utf8_lossy(&buffer[..read]).into_owned());
                let _ = stream.write_all(&reply);
            }
            seen
        });
        (port, server)
    }
    #[test]
    fn the_system_stack_returns_status_headers_and_body_and_enforces_the_limit() {
        let reply = b"HTTP/1.1 201 Created\r\nX-Synthetic: yes\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec();
        let (port, server) = serve(vec![reply.clone(), reply]);
        let url = format!("http://127.0.0.1:{port}/synthetic");
        let reply = get(&url, 1024, 10).unwrap();
        assert_eq!((reply.status, &reply.body[..]), (201, &b"hello"[..]));
        assert!(
            reply
                .headers
                .iter()
                .any(|(k, v)| k == "X-Synthetic" && v == "yes")
        );
        assert!(matches!(
            get(&url, 2, 10),
            Err(Error::Quota("response bytes"))
        ));
        server.join().unwrap();
    }
    #[test]
    fn a_body_without_a_declared_size_stops_at_the_limit_while_it_arrives() {
        let mut reply =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for _ in 0..64 {
            reply.extend_from_slice(b"1000\r\n");
            reply.extend_from_slice(&[b'x'; 4096]);
            reply.extend_from_slice(b"\r\n");
        }
        reply.extend_from_slice(b"0\r\n\r\n");
        let (port, server) = serve(vec![reply]);
        let url = format!("http://127.0.0.1:{port}/chunked");
        assert!(matches!(
            get(&url, 8192, 10),
            Err(Error::Quota("response bytes"))
        ));
        server.join().unwrap();
    }
    #[test]
    fn a_redirect_drops_credentials_across_origins() {
        let (target, target_server) = serve(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
        ]);
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target}/end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (port, server) = serve(vec![redirect.into_bytes()]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut request = fetch(
            FetchRequest {
                url: format!("http://127.0.0.1:{port}/start"),
                method: "GET".into(),
                headers: vec![("Authorization".into(), "Bearer synthetic".into())],
                body: vec![],
                max_response_bytes: 1024,
                deadline,
            },
            Reach::Open,
            Cancellation::default(),
        )
        .unwrap();
        let reply = loop {
            if let Some(result) = request.poll() {
                break result.unwrap();
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(reply.body, b"ok");
        assert!(server.join().unwrap()[0].contains("Bearer synthetic"));
        assert!(!target_server.join().unwrap()[0].contains("Bearer synthetic"));
    }
    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }
    #[test]
    fn origin_reads_follow_redirects_only_within_the_origin() {
        // A hop to another origin is refused before it is contacted.
        let (foreign, foreign_server) = serve(vec![]);
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{foreign}/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (port, server) = serve(vec![redirect.into_bytes()]);
        let origin = leak(format!("http://127.0.0.1:{port}"));
        let refused = get_within(origin, &format!("{origin}/v1/store/a"), 1024, 10);
        assert!(
            matches!(&refused, Err(Error::Host(m)) if m.contains("sent elsewhere")),
            "{refused:?}"
        );
        server.join().unwrap();
        drop(foreign_server);
        // A chain that stays on the origin is followed.
        let (port, server) = serve(vec![
            b"HTTP/1.1 302 Found\r\nLocation: /v1/store/b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
        ]);
        let origin = leak(format!("http://127.0.0.1:{port}"));
        let reply = get_within(origin, &format!("{origin}/v1/store/a"), 1024, 10).unwrap();
        assert_eq!(reply.body, b"ok");
        server.join().unwrap();
        // A start elsewhere, or the same host on another scheme or port, is refused.
        let store = "https://store.example";
        for url in [
            "http://store.example/v1/store/a",
            "https://store.example:8443/v1/store/a",
            "https://other.example/v1/store/a",
            "https://store.example.evil/v1/store/a",
        ] {
            assert!(admit(url, Reach::Origin(store)).is_err(), "{url}");
        }
        assert!(admit("https://store.example/v1/store/a", Reach::Origin(store)).is_ok());
    }
    #[test]
    fn confined_requests_stay_on_public_https() {
        for url in [
            "http://example.com/",
            "file:///etc/hosts",
            "https://localhost/",
            "https://printer.local/",
            "https://127.0.0.1:8443/",
            "https://[::1]/",
            "https://[::ffff:10.0.0.1]/",
            "https://10.0.0.1/",
            "https://172.16.0.1/",
            "https://192.168.1.1/",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/",
            "https://[fd00::1]/",
            "https://[fe80::1]/",
        ] {
            assert!(admit(url, Reach::Public).is_err(), "{url}");
        }
        assert!(admit("https://93.184.216.34/", Reach::Public).is_ok());
        assert!(admit("http://127.0.0.1/", Reach::Open).is_ok());
    }
}
