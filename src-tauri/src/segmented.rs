//! Downloads one file with N parallel HTTP `Range` requests, falling back to a single stream when the
//! server does not support ranges. Connection count adapts to 429/503 throttling.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, RequestBuilder, Url};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::i18n::t;
use crate::models::SegmentInfo;
use crate::tf;

/// Answers that refuse or throttle a segment (403, 429, 503…), in a row.
const MAX_ATTEMPTS: u32 = 12;
/// Connections of one segment that broke without a byte, in a row: a server that stopped answering is given up on
/// after about a minute and a half; the download stays resumable.
const MAX_BROKEN: u32 = 6;
/// The probe: answers saying "busy" (429, 503…) and connections that failed.
const PROBE_BUSY_ATTEMPTS: u32 = 5;
const PROBE_BROKEN_ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Progress goes to the app at most this often (the download window shows it as it comes).
const REPORT_INTERVAL: Duration = Duration::from_millis(25);

/// Shared HTTP client. HTTP/1.1 only, so every Range request gets its own TCP connection
/// (HTTP/2 would multiplex all segments onto one connection and defeat the acceleration).
/// No cookie store; reqwest drops Cookie/Authorization headers on cross-host redirects.
pub static CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .http1_only()
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_max_idle_per_host(32)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .expect("HTTP client")
});

#[derive(Clone, Debug)]
pub struct ProbeResult {
    pub total_bytes: i64,
    pub supports_ranges: bool,
    pub suggested_file_name: Option<String>,
    pub content_type: Option<String>,
    pub final_url: Option<String>,
    /// What tells this version of the file from another one (a strong ETag, Last-Modified): checked on resume.
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

pub enum Event {
    Probe(ProbeResult),
    /// Bytes received so far and the per-segment state (empty in single-stream mode).
    Progress(i64, Vec<SegmentInfo>),
    /// No connection is receiving data: the downloader waits and tries again.
    Reconnecting,
}

#[derive(Debug)]
pub enum DlError {
    Cancelled,
    Failed(String),
    /// The server answered with a bot check (Cloudflare "Just a moment…") instead of the file: only the browser
    /// that passed the check can download it.
    BrowserOnly,
}

impl std::fmt::Display for DlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlError::Cancelled => write!(f, "cancelled"),
            DlError::Failed(m) => f.write_str(m),
            DlError::BrowserOnly => f.write_str(&t("The site's bot check lets only the browser download this file.")),
        }
    }
}

/// A bot-check page instead of the file. Cloudflare marks its challenges with "cf-mitigated"; without that header
/// a 403/503 HTML page from Cloudflare or DDoS-Guard is taken as one too.
fn bot_check(resp: &reqwest::Response) -> bool {
    let h = resp.headers();
    if h.contains_key("cf-mitigated") {
        return true;
    }
    let text = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
    let server = text("server");
    matches!(resp.status().as_u16(), 403 | 503)
        && text("content-type").contains("text/html")
        && (server.contains("cloudflare") || server.contains("ddos-guard"))
}

pub struct Config {
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub part_path: PathBuf,
    pub segment_count: usize,
    pub min_segment_size: i64,
    pub resume_segments: Vec<SegmentInfo>,
    pub resume_total: i64,
    /// The file's ETag / Last-Modified when the partial data was downloaded (None: not known).
    pub resume_etag: Option<String>,
    pub resume_last_modified: Option<String>,
    /// A form's answer: requested with POST and this body, in one stream (a form is sent once per attempt).
    pub post_body: Option<Vec<u8>>,
}

impl Config {
    pub fn new(url: Url, headers: Vec<(String, String)>, part_path: PathBuf, segment_count: usize) -> Self {
        Self {
            url,
            headers,
            part_path,
            segment_count,
            min_segment_size: 512 * 1024,
            resume_segments: vec![],
            resume_total: -1,
            resume_etag: None,
            resume_last_modified: None,
            post_body: None,
        }
    }
}

type Sink = Box<dyn Fn(Event) + Send + Sync>;

struct Shared {
    cfg: Config,
    request_url: Mutex<Url>,
    segments: Mutex<Vec<SegmentInfo>>,
    single_mode: AtomicBool,
    single_received: AtomicI64,
    last_report: Mutex<Instant>,
    sink: Sink,
}

impl Shared {
    fn current_received(&self) -> i64 {
        if self.single_mode.load(Ordering::Relaxed) {
            self.single_received.load(Ordering::Relaxed)
        } else {
            self.segments.lock().unwrap().iter().map(|s| s.received).sum()
        }
    }

    fn report(&self, force: bool) {
        {
            let mut last = self.last_report.lock().unwrap();
            if !force && last.elapsed() < REPORT_INTERVAL {
                return;
            }
            *last = Instant::now();
        }
        let segments = if self.single_mode.load(Ordering::Relaxed) { vec![] } else { self.segments.lock().unwrap().clone() };
        (self.sink)(Event::Progress(self.current_received(), segments));
    }

    /// Credentials (Cookie/Authorization) are only sent to the host the download was requested for.
    /// The headers of the download (the browser's own request headers when the extension handed it over, so sites
    /// behind bot protection see what the browser sends), minus those this downloader sets itself or that would
    /// break segmented requests (ranges, conditional requests, compressed bodies, connection handling).
    fn request(&self, url: &Url, range: Option<String>) -> RequestBuilder {
        const CREDENTIALS: [&str; 3] = ["cookie", "authorization", "proxy-authorization"];
        const OWN: [&str; 15] = [
            "host", "connection", "keep-alive", "proxy-connection", "content-length", "transfer-encoding", "te", "upgrade",
            "range", "if-range", "if-match", "if-none-match", "if-modified-since", "if-unmodified-since", "accept-encoding",
        ];
        let allow_credentials = same_origin(url, &self.cfg.url);
        let mut headers = HeaderMap::new();
        for (k, v) in &self.cfg.headers {
            let lower = k.to_lowercase();
            if OWN.contains(&lower.as_str()) || (!allow_credentials && CREDENTIALS.contains(&lower.as_str())) {
                continue;
            }
            if let (Ok(name), Ok(value)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                headers.insert(name, value);
            }
        }
        headers.insert("accept-encoding", HeaderValue::from_static("identity"));
        if let Some(r) = range.and_then(|r| HeaderValue::from_str(&r).ok()) {
            headers.insert("range", r);
        }
        match &self.cfg.post_body {
            Some(body) => CLIENT.post(url.clone()).body(body.clone()),
            None => CLIENT.get(url.clone()),
        }
        .headers(headers)
    }
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme()) && a.host_str().map(str::to_lowercase) == b.host_str().map(str::to_lowercase)
}

/// Runs the download until it completes, fails or `cancel` fires (pause/cancel). The last segment state
/// is always reported through `sink` before returning, so a paused download can resume where it stopped.
pub async fn download(cfg: Config, cancel: CancellationToken, sink: impl Fn(Event) + Send + Sync + 'static) -> Result<(), DlError> {
    let shared = Arc::new(Shared {
        request_url: Mutex::new(cfg.url.clone()),
        cfg,
        segments: Mutex::new(vec![]),
        single_mode: AtomicBool::new(false),
        single_received: AtomicI64::new(0),
        last_report: Mutex::new(Instant::now() - REPORT_INTERVAL),
        sink: Box::new(sink),
    });
    let result = tokio::select! {
        r = run(shared.clone()) => r,
        _ = cancel.cancelled() => Err(DlError::Cancelled),
    };
    shared.report(true);
    result
}

enum MultiEnd {
    Done,
    Fallback,
}

async fn run(sh: Arc<Shared>) -> Result<(), DlError> {
    let cfg = &sh.cfg;
    if cfg.post_body.is_some() {
        // No probe: each request sends the form again, and the answer may differ (or work only once).
        return run_single(&sh).await;
    }
    let can_resume = cfg.resume_total > 0 && !cfg.resume_segments.is_empty() && cfg.part_path.exists();

    let probe = match probe(&sh).await {
        // A bot check now does not make the data already downloaded worthless: the download fails and keeps it
        // (the check may be over at the next try), instead of going back to the browser without it.
        Err(DlError::BrowserOnly) if can_resume => return Err(DlError::Failed(DlError::BrowserOnly.to_string())),
        other => other?,
    };
    let (total, ranges) = (probe.total_bytes, probe.supports_ranges);
    // Partial data continues only when the server still has the same file; otherwise it starts over.
    let resume = can_resume && ranges && same_file(cfg, &probe);
    (sh.sink)(Event::Probe(probe));

    // One connection downloads with ranges too, so it can continue after a pause or a broken connection.
    let file = if resume {
        *sh.segments.lock().unwrap() = cfg.resume_segments.clone();
        open_file(&cfg.part_path, false, None)?
    } else if ranges && total > 0 {
        let count = (total / cfg.min_segment_size).clamp(1, cfg.segment_count.max(1) as i64) as usize;
        *sh.segments.lock().unwrap() = make_segments(total, count);
        open_file(&cfg.part_path, true, Some(total))?
    } else {
        return run_single(&sh).await;
    };
    match run_multi(&sh, file).await? {
        MultiEnd::Done => Ok(()),
        MultiEnd::Fallback => run_single(&sh).await,
    }
}

/// The file on the server is the one the partial data came from: the same size, and the same ETag or the same
/// Last-Modified. Either one matching is enough (mirrors of one file often differ in their ETags); the file counts
/// as changed only when what both answers say differs. Neither known: the size decides.
fn same_file(cfg: &Config, p: &ProbeResult) -> bool {
    if p.total_bytes != cfg.resume_total {
        return false;
    }
    let pairs = [(&cfg.resume_etag, &p.etag), (&cfg.resume_last_modified, &p.last_modified)];
    let known: Vec<bool> = pairs.iter().filter_map(|(a, b)| Some(a.as_ref()? == b.as_ref()?)).collect();
    known.is_empty() || known.contains(&true)
}

/// Seconds since 1970 of an HTTP date ("Mon, 01 Jan 2024 00:00:00 GMT"); other forms give None.
fn http_date(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    let [_, day, month, year, time, zone] = p.as_slice() else { return None };
    if *zone != "GMT" {
        return None;
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = MONTHS.iter().position(|x| x == month)? as i64 + 1;
    let (d, y): (i64, i64) = (day.parse().ok()?, year.parse().ok()?);
    let t: Vec<i64> = time.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [hh, mm, ss] = t.as_slice() else { return None };
    // Days from the civil date (H. Hinnant's algorithm).
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Last-Modified, unless the server stamps it with the time of the request (download scripts do): such a date
/// differs on every request and would make every resume start over.
fn stable_last_modified(last_modified: Option<String>, date: Option<String>) -> Option<String> {
    let lm = last_modified?;
    let stamped = match (http_date(&lm), date.as_deref().and_then(http_date)) {
        (Some(a), Some(b)) => (a - b).abs() <= 10,
        _ => false,
    };
    (!stamped).then_some(lm)
}

fn busy(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504)
}

/// "Retry-After: 5" (seconds; a date is not read), at most half a minute.
fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    let secs: u64 = resp.headers().get("retry-after")?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs.clamp(1, 30)))
}

/// Asks for the first byte. A busy server (429, 503…) and a failed connection are tried again a few times, after
/// the wait the server asked for.
async fn probe(sh: &Shared) -> Result<ProbeResult, DlError> {
    let url = sh.request_url.lock().unwrap().clone();
    let (mut refused, mut broken) = (0u32, 0u32);
    // Counts a failed try; the error once the tries are used up.
    let again = |count: &mut u32, limit: u32, error: String| {
        *count += 1;
        if *count >= limit { Err(DlError::Failed(error)) } else { Ok(*count) }
    };
    loop {
        let wait = match timeout(REQUEST_TIMEOUT, sh.request(&url, Some("bytes=0-0".into())).send()).await {
            Err(_) => Duration::from_secs(again(&mut broken, PROBE_BROKEN_ATTEMPTS, t("The connection timed out"))? as u64),
            Ok(Err(e)) => Duration::from_secs(again(&mut broken, PROBE_BROKEN_ATTEMPTS, error_text(&e))? as u64),
            Ok(Ok(resp)) => {
                let status = resp.status().as_u16();
                if bot_check(&resp) {
                    return Err(DlError::BrowserOnly);
                }
                if busy(status) {
                    let n = again(&mut refused, PROBE_BUSY_ATTEMPTS, http_status_message(status))?;
                    retry_after(&resp).unwrap_or(Duration::from_secs_f64(1.5 * n as f64))
                } else if !(200..300).contains(&status) {
                    return Err(DlError::Failed(http_status_message(status)));
                } else {
                    *sh.request_url.lock().unwrap() = resp.url().clone();
                    return Ok(describe(&resp));
                }
            }
        };
        (sh.sink)(Event::Reconnecting);
        tokio::time::sleep(wait).await;
    }
}

/// What a response says about the file: size, Range support, name, type and the address after redirects.
fn describe(resp: &reqwest::Response) -> ProbeResult {
    let status = resp.status().as_u16();
    let h = resp.headers();
    let header = |name: &str| h.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());

    let mut total = -1;
    let mut ranges = false;
    if status == 206 {
        // "bytes 0-0/12345"; an unknown total ("/*") means the size cannot be split up front.
        if let Some(t) = header("content-range").and_then(|cr| cr.rsplit('/').next().and_then(|t| t.trim().parse::<i64>().ok())) {
            total = t;
            ranges = true;
        }
    } else {
        total = header("content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(-1);
        let accept = header("accept-ranges").unwrap_or_default().to_lowercase();
        ranges = total > 0 && accept.contains("bytes");
    }
    let content_type = header("content-type").and_then(|c| c.split(';').next().map(|s| s.trim().to_lowercase())).filter(|s| !s.is_empty());
    ProbeResult {
        total_bytes: total,
        supports_ranges: ranges,
        suggested_file_name: header("content-disposition").and_then(|c| file_name_from_content_disposition(&c)),
        content_type,
        final_url: Some(resp.url().to_string()),
        // A weak ETag ("W/…") does not promise the same bytes.
        etag: header("etag").map(|e| e.trim().to_string()).filter(|e| !e.is_empty() && !e.starts_with("W/")),
        last_modified: stable_last_modified(
            header("last-modified").map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
            header("date"),
        ),
    }
}

pub fn make_segments(total: i64, count: usize) -> Vec<SegmentInfo> {
    let size = total / count as i64;
    (0..count)
        .map(|i| {
            let start = i as i64 * size;
            let end = if i == count - 1 { total - 1 } else { start + size - 1 };
            SegmentInfo { start, end, received: 0 }
        })
        .collect()
}

fn open_file(path: &Path, create: bool, preallocate: Option<i64>) -> Result<Arc<File>, DlError> {
    let fail = |e: std::io::Error| DlError::Failed(format!("{} ({e})", tf!("Could not create file: {0}", path.display())));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let file = OpenOptions::new().write(true).create(true).truncate(create).open(path).map_err(fail)?;
    if let Some(n) = preallocate.filter(|n| *n > 0) {
        set_sparse(&file);
        file.set_len(n as u64).map_err(fail)?;
    }
    Ok(Arc::new(file))
}

/// NTFS zero-fills everything before a write offset that lies past the valid data length, which stalls the
/// first write of a far segment for seconds on large files. A sparse file has no such cost.
/// (Linux file systems make a file grown with `set_len` sparse by themselves.)
#[cfg(not(windows))]
fn set_sparse(_file: &File) {}

#[cfg(windows)]
fn set_sparse(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut returned = 0u32;
    // Best effort: FAT32/exFAT volumes do not support sparse files.
    unsafe {
        DeviceIoControl(file.as_raw_handle() as _, FSCTL_SET_SPARSE, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut());
    }
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

// MARK: - Multi-connection mode

enum SegOutcome {
    Done,
    /// Connection error or early close; `progressed` resets the attempt counter.
    Retry { error: String, progressed: bool },
    /// 429/503 and friends: lower the connection count and try again later (after the server's Retry-After).
    Throttle(u16, Option<Duration>),
    /// 403/421/509: while other connections of this download work, the server's limit of connections per client
    /// (files-cdn.com allows 4, IDM keeps going with those). Otherwise the address itself is refused.
    Refused(u16),
    /// The server ignored the Range header (200): switch to a single stream.
    Fallback,
    Fatal(String),
}

async fn run_multi(sh: &Arc<Shared>, file: Arc<File>) -> Result<MultiEnd, DlError> {
    let n = sh.segments.lock().unwrap().len();
    let seg_count = sh.cfg.segment_count.max(1);
    let split_min = 4 * sh.cfg.min_segment_size.max(1);
    let mut pending: VecDeque<usize> = {
        let segs = sh.segments.lock().unwrap();
        (0..n).filter(|&i| !segs[i].is_done()).collect()
    };
    let mut limit = seg_count;
    // The most connections the server accepts at once; lowered when it refuses the ones beyond its limit.
    let mut ceiling = seg_count;
    let received_at_start = sh.current_received();
    let mut retries = vec![0u32; n];
    let mut throttled_until = Instant::now();
    let mut set: JoinSet<(usize, SegOutcome)> = JoinSet::new();

    loop {
        if Instant::now() >= throttled_until {
            while set.len() < limit {
                // Nothing waiting: a free connection takes over the second half of the segment with the most
                // left, so the end of a download does not hang on its slowest connection.
                let i = match pending.pop_front() {
                    Some(i) => i,
                    None => match split_largest(sh, split_min) {
                        Some(i) => {
                            retries.push(0);
                            i
                        }
                        None => break,
                    },
                };
                if sh.segments.lock().unwrap()[i].is_done() {
                    continue;
                }
                let (sh2, f) = (sh.clone(), file.clone());
                set.spawn(async move { (i, fetch_segment(&sh2, &f, i).await) });
            }
        }
        if set.is_empty() && pending.is_empty() {
            break;
        }
        let wait_for_throttle = !pending.is_empty() && set.len() < limit;
        tokio::select! {
            Some(joined) = set.join_next() => {
                let (i, outcome) = match joined {
                    Ok(v) => v,
                    Err(e) => return Err(DlError::Failed(e.to_string())),
                };
                match outcome {
                    SegOutcome::Done => limit = (limit + 1).min(ceiling),
                    SegOutcome::Retry { error, progressed } => {
                        if progressed { retries[i] = 0; }
                        retries[i] += 1;
                        if retries[i] > MAX_BROKEN {
                            set.shutdown().await;
                            return Err(DlError::Failed(error));
                        }
                        throttled_until = throttled_until.max(Instant::now() + Duration::from_secs(retries[i].min(10) as u64));
                        if !pending.contains(&i) { pending.push_back(i); }
                        if set.is_empty() { (sh.sink)(Event::Reconnecting); }
                    }
                    SegOutcome::Throttle(status, wait) => {
                        limit = limit.min(set.len()).saturating_sub(1).max(1);
                        retries[i] += 1;
                        if retries[i] > MAX_ATTEMPTS {
                            set.shutdown().await;
                            return Err(DlError::Failed(http_status_message(status)));
                        }
                        throttled_until = Instant::now() + wait.unwrap_or(Duration::from_secs_f64((1.5 * retries[i] as f64).min(15.0)));
                        if !pending.contains(&i) { pending.push_front(i); }
                        if set.is_empty() { (sh.sink)(Event::Reconnecting); }
                    }
                    SegOutcome::Refused(_) if !set.is_empty() => {
                        // Other connections are running: this one was over the server's limit. Not an attempt
                        // lost; the segment waits for a free connection.
                        ceiling = ceiling.min(set.len());
                        limit = limit.min(ceiling);
                        throttled_until = throttled_until.max(Instant::now() + Duration::from_secs(1));
                        if !pending.contains(&i) { pending.push_front(i); }
                    }
                    SegOutcome::Refused(status) => {
                        // Alone. Before any data the address is refused; after some, a connection that just closed
                        // may still count on the server's side for a moment: wait and try again.
                        retries[i] += 1;
                        if sh.current_received() == received_at_start || retries[i] > MAX_ATTEMPTS {
                            return Err(DlError::Failed(http_status_message(status)));
                        }
                        throttled_until = Instant::now() + Duration::from_secs_f64((1.5 * retries[i] as f64).min(15.0));
                        if !pending.contains(&i) { pending.push_front(i); }
                        (sh.sink)(Event::Reconnecting);
                    }
                    SegOutcome::Fallback => {
                        set.shutdown().await;
                        return Ok(MultiEnd::Fallback);
                    }
                    SegOutcome::Fatal(msg) => {
                        set.shutdown().await;
                        return Err(DlError::Failed(msg));
                    }
                }
            }
            _ = tokio::time::sleep_until(throttled_until.into()), if wait_for_throttle => {}
            else => break,
        }
    }

    let incomplete = sh.segments.lock().unwrap().iter().position(|s| !s.is_done());
    match incomplete {
        None => Ok(MultiEnd::Done),
        Some(i) => Err(DlError::Failed(tf!("Segment {0} could not be completed", i + 1))),
    }
}

/// Segments of one download at most (splitting stops there).
const MAX_SEGMENTS: usize = 128;
/// Received data is written in pieces of this size, or after this long, not once per network read.
const WRITE_BATCH: usize = 256 * 1024;
const WRITE_INTERVAL: Duration = Duration::from_millis(50);

/// Cuts the unfinished segment with the most left (at least `min` bytes) in two and returns the new segment's index.
/// The connection downloading the first half stops where its segment now ends.
fn split_largest(sh: &Shared, min: i64) -> Option<usize> {
    let mut segs = sh.segments.lock().unwrap();
    if segs.len() >= MAX_SEGMENTS {
        return None;
    }
    let left = |s: &SegmentInfo| s.length() - s.received;
    let (i, most) = segs.iter().enumerate().map(|(i, s)| (i, left(s))).max_by_key(|(_, l)| *l)?;
    if most < min {
        return None;
    }
    let end = segs[i].end;
    let cut = end - most / 2; // the new segment starts here
    segs[i].end = cut - 1;
    segs.push(SegmentInfo { start: cut, end, received: 0 });
    Some(segs.len() - 1)
}

/// Writes what was received to the segment's place in the file. True when the segment is complete (it may have
/// become shorter meanwhile: `split_largest`).
fn write_segment(sh: &Shared, file: &File, i: usize, buf: &mut Vec<u8>) -> std::io::Result<bool> {
    let (offset, take) = {
        let seg = sh.segments.lock().unwrap()[i];
        let left = (seg.length() - seg.received).max(0);
        (seg.start + seg.received, (buf.len() as i64).min(left) as usize)
    };
    if take > 0 {
        write_all_at(file, &buf[..take], offset as u64)?;
    }
    buf.clear();
    let done = {
        let mut segs = sh.segments.lock().unwrap();
        let seg = &mut segs[i];
        // Never past the end: the segment may have been cut while this piece was being written.
        seg.received = (seg.received + take as i64).min(seg.length());
        seg.is_done()
    };
    sh.report(false);
    Ok(done)
}

async fn fetch_segment(sh: &Shared, file: &File, i: usize) -> SegOutcome {
    let (from, end) = {
        let seg = sh.segments.lock().unwrap()[i];
        (seg.start + seg.received, seg.end)
    };
    if from > end {
        return SegOutcome::Done;
    }
    let url = sh.request_url.lock().unwrap().clone();
    let mut resp = match timeout(REQUEST_TIMEOUT, sh.request(&url, Some(format!("bytes={from}-{end}"))).send()).await {
        Err(_) => return SegOutcome::Retry { error: t("The connection timed out"), progressed: false },
        Ok(Err(e)) => return SegOutcome::Retry { error: error_text(&e), progressed: false },
        Ok(Ok(r)) => r,
    };
    match resp.status().as_u16() {
        206 => {}
        200 => return SegOutcome::Fallback,
        s if busy(s) => return SegOutcome::Throttle(s, retry_after(&resp)),
        s @ (403 | 421 | 509) => return SegOutcome::Refused(s),
        s => return SegOutcome::Fatal(http_status_message(s)),
    }
    // A 206 for a different range would corrupt the file.
    let range_start = resp
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|cr| cr.trim().strip_prefix("bytes").map(str::trim).and_then(|r| r.split('-').next()).and_then(|s| s.trim().parse::<i64>().ok()));
    if range_start.is_some_and(|s| s != from) {
        return SegOutcome::Retry { error: t("Invalid server response"), progressed: false };
    }

    let mut progressed = false;
    let mut buf: Vec<u8> = Vec::with_capacity(WRITE_BATCH + 64 * 1024);
    let mut written = Instant::now();
    loop {
        // What arrived before a connection broke is kept: the next try continues after it.
        let (chunk, broken) = match timeout(READ_TIMEOUT, resp.chunk()).await {
            Err(_) => (None, Some(t("The connection timed out"))),
            Ok(Err(e)) => (None, Some(error_text(&e))),
            Ok(Ok(c)) => (c, None),
        };
        let ended = chunk.is_none();
        if let Some(c) = chunk {
            buf.extend_from_slice(&c);
        }
        if !buf.is_empty() && (ended || buf.len() >= WRITE_BATCH || written.elapsed() >= WRITE_INTERVAL) {
            match write_segment(sh, file, i, &mut buf) {
                Err(e) => return SegOutcome::Fatal(e.to_string()),
                Ok(done) => {
                    progressed = true;
                    written = Instant::now();
                    if done {
                        return SegOutcome::Done;
                    }
                }
            }
        }
        if let Some(error) = broken {
            return SegOutcome::Retry { error, progressed };
        }
        if ended {
            break;
        }
    }
    if sh.segments.lock().unwrap()[i].is_done() {
        SegOutcome::Done
    } else {
        SegOutcome::Retry { error: tf!("Segment {0} could not be completed", i + 1), progressed }
    }
}

// MARK: - Single-stream mode

/// A single stream cannot continue where it broke (no ranges), so a broken one starts over, a few times.
const SINGLE_ATTEMPTS: u32 = 4;

enum SingleEnd {
    /// The connection broke (timeout, error, early close): worth starting over.
    Broken(String),
    Stop(DlError),
}

async fn run_single(sh: &Shared) -> Result<(), DlError> {
    sh.single_mode.store(true, Ordering::Relaxed);
    sh.segments.lock().unwrap().clear();
    let file = open_file(&sh.cfg.part_path, true, None)?;
    let mut attempt = 0;
    loop {
        attempt += 1;
        match single_attempt(sh, &file).await {
            Ok(()) => return Ok(()),
            Err(SingleEnd::Stop(e)) => return Err(e),
            Err(SingleEnd::Broken(msg)) if attempt >= SINGLE_ATTEMPTS => return Err(DlError::Failed(msg)),
            Err(SingleEnd::Broken(_)) => {
                (sh.sink)(Event::Reconnecting);
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
        }
    }
}

async fn single_attempt(sh: &Shared, file: &File) -> Result<(), SingleEnd> {
    sh.single_received.store(0, Ordering::Relaxed);
    file.set_len(0).map_err(|e| SingleEnd::Stop(DlError::Failed(e.to_string())))?;
    let url = sh.request_url.lock().unwrap().clone();
    let mut resp = match timeout(REQUEST_TIMEOUT, sh.request(&url, None).send()).await {
        Err(_) => return Err(SingleEnd::Broken(t("The connection timed out"))),
        Ok(Err(e)) => return Err(SingleEnd::Broken(error_text(&e))),
        Ok(Ok(r)) => r,
    };
    let status = resp.status().as_u16();
    if bot_check(&resp) {
        return Err(SingleEnd::Stop(DlError::BrowserOnly));
    }
    if !(200..300).contains(&status) {
        return Err(SingleEnd::Stop(DlError::Failed(http_status_message(status))));
    }
    if sh.cfg.post_body.is_some() {
        // A form's answer had no probe: this response names the file. One stream, so no ranges.
        (sh.sink)(Event::Probe(ProbeResult { supports_ranges: false, ..describe(&resp) }));
    }
    // The real GET may differ from the probe (dynamic responses); trust its Content-Length.
    let total = resp.content_length().map(|n| n as i64).unwrap_or(-1);
    let mut received: i64 = 0;
    loop {
        let chunk = match timeout(READ_TIMEOUT, resp.chunk()).await {
            Err(_) => return Err(SingleEnd::Broken(t("The connection timed out"))),
            Ok(Err(e)) => return Err(SingleEnd::Broken(error_text(&e))),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(c))) => c,
        };
        write_all_at(file, &chunk, received as u64).map_err(|e| SingleEnd::Stop(DlError::Failed(e.to_string())))?;
        received += chunk.len() as i64;
        sh.single_received.store(received, Ordering::Relaxed);
        sh.report(false);
    }
    if total > 0 && received < total {
        return Err(SingleEnd::Broken(tf!("Connection closed early ({0}/{1} bytes)", received, total)));
    }
    Ok(())
}

// MARK: - Helpers

pub fn http_status_message(status: u16) -> String {
    tf!("Server returned HTTP {0}", status)
}

/// The innermost cause is the readable part ("No such host is known", "connection reset").
pub fn error_text(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return t("The connection timed out");
    }
    let mut source: &dyn std::error::Error = e;
    while let Some(s) = source.source() {
        source = s;
    }
    let text = source.to_string();
    if e.is_connect() {
        format!("{} ({text})", t("Could not connect to the server"))
    } else {
        text
    }
}

pub fn file_name_from_content_disposition(header: &str) -> Option<String> {
    static EXTENDED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)filename\*\s*=\s*[^']*'[^']*'([^;]+)"#).unwrap());
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)filename\s*=\s*"([^"]*)""#).unwrap());
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)filename\s*=\s*([^;]+)"#).unwrap());
    if header.trim().is_empty() {
        return None;
    }
    // RFC 5987: filename*=UTF-8''file%20name.zip
    if let Some(c) = EXTENDED.captures(header) {
        let decoded = percent_encoding::percent_decode_str(c[1].trim()).decode_utf8_lossy().trim_matches('"').to_string();
        if !decoded.is_empty() {
            return Some(decoded);
        }
    }
    if let Some(c) = QUOTED.captures(header) {
        let v = c[1].to_string();
        return (!v.is_empty()).then_some(v);
    }
    PLAIN.captures(header).map(|c| c[1].trim().to_string()).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod scenarios;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition() {
        assert_eq!(file_name_from_content_disposition("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(file_name_from_content_disposition("attachment; filename*=UTF-8''%C3%A7%C4%B1k.zip").as_deref(), Some("çık.zip"));
        assert_eq!(file_name_from_content_disposition("attachment; filename=plain.bin; size=3").as_deref(), Some("plain.bin"));
        assert_eq!(file_name_from_content_disposition("inline"), None);
    }

    #[test]
    fn http_dates() {
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(http_date("Mon, 01 Jan 2024 00:00:00 GMT"), Some(1_704_067_200));
        assert_eq!(http_date("Sat, 29 Feb 2024 12:30:05 GMT"), Some(1_709_209_805));
        assert_eq!(http_date("yesterday"), None);
        let lm = |d: &str| Some(d.to_string());
        // Stamped with the request time (a download script): not usable to recognise the file.
        assert_eq!(stable_last_modified(lm("Mon, 01 Jan 2024 00:00:03 GMT"), lm("Mon, 01 Jan 2024 00:00:00 GMT")), None);
        assert!(stable_last_modified(lm("Mon, 01 Jan 2024 00:00:00 GMT"), lm("Tue, 02 Jan 2024 00:00:00 GMT")).is_some());
        assert!(stable_last_modified(lm("Mon, 01 Jan 2024 00:00:00 GMT"), None).is_some());
    }

    #[test]
    fn recognises_the_same_file() {
        let mut cfg = Config::new(Url::parse("https://a.example/f").unwrap(), vec![], PathBuf::new(), 1);
        cfg.resume_total = 100;
        let probe = |etag: Option<&str>, lm: Option<&str>| ProbeResult {
            total_bytes: 100, supports_ranges: true, suggested_file_name: None, content_type: None, final_url: None,
            etag: etag.map(str::to_string), last_modified: lm.map(str::to_string),
        };
        assert!(same_file(&cfg, &probe(Some("\"a\""), None)), "nothing to compare: the size decides");
        cfg.resume_etag = Some("\"a\"".into());
        cfg.resume_last_modified = Some("D1".into());
        assert!(same_file(&cfg, &probe(Some("\"a\""), Some("D2"))), "the ETag matches");
        assert!(same_file(&cfg, &probe(Some("\"b\""), Some("D1"))), "another mirror, same date");
        assert!(!same_file(&cfg, &probe(Some("\"b\""), Some("D2"))));
        assert!(!same_file(&cfg, &probe(None, Some("D2"))));
        assert!(!same_file(&cfg, &ProbeResult { total_bytes: 101, ..probe(Some("\"a\""), Some("D1")) }));
    }

    #[test]
    fn segments_cover_the_file() {
        let s = make_segments(1_000_003, 4);
        assert_eq!(s.first().unwrap().start, 0);
        assert_eq!(s.last().unwrap().end, 1_000_002);
        for w in s.windows(2) {
            assert_eq!(w[0].end + 1, w[1].start);
        }
    }
}
