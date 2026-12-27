//! The log file for tracing problems, in `<app data>/logs`.
//!
//! The thread that reports something only puts the text into a bounded queue and never waits. One
//! background thread removes secrets, folds repetitions and writes, so that neither the disk nor a
//! flood of messages can hold up playback. All files together stay below `MAX_FILES * MAX_FILE_BYTES`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{LazyLock, OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use regex::{Captures, Regex};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::EnvFilter;

const FILE_NAME: &str = "rooplayer.log";
const RUNNING_MARK: &str = "running";
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILES: usize = 5;
const QUEUE_LINES: usize = 2048;
/// Longer messages, such as a whole web page in an error, are cut.
const MAX_LINE_CHARS: usize = 3000;
const LINES_PER_MINUTE: u32 = 120;

static SENDER: OnceLock<SyncSender<Message>> = OnceLock::new();
static DIR: OnceLock<PathBuf> = OnceLock::new();
static LOST: AtomicU64 = AtomicU64::new(0);

struct Line {
    time: SystemTime,
    level: Level,
    target: &'static str,
    text: String,
}

enum Message {
    Line(Line),
    Flush(SyncSender<()>),
}

/// What goes into the file: this program's own messages, and problems of the libraries it uses.
pub fn filter() -> EnvFilter {
    EnvFilter::new(
        "warn,symphonia=error,lofty=error,rooplayer=info,roo_airplay=info,roo_decoder=info,roo_dlna=info,\
         roo_dsp=info,roo_hqp=info,roo_library=info,roo_output=info,roo_slimproto=info,roo_streamer=info,live_audio=info,ui=info",
    )
}

/// Starts the background thread. Without it (no permission, for example) the layer does nothing.
pub fn start(app_data_dir: &Path) -> LogLayer {
    let dir = app_data_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let (tx, rx) = sync_channel(QUEUE_LINES);
    let book = Book::new(dir.clone());
    let started = std::thread::Builder::new().name("app-log".to_string()).spawn(move || run(book, rx));
    if started.is_ok() {
        let _ = SENDER.set(tx);
        let _ = DIR.set(dir);
        report_panics();
        #[cfg(target_os = "windows")]
        crash::install();
    }
    LogLayer
}

pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// Call this only in the instance that stays open: a second one would mistake the first for a crash.
pub fn begin_session() {
    let Some(dir) = dir() else { return };
    let mark = dir.join(RUNNING_MARK);
    let previous = std::fs::read_to_string(&mark).ok();
    tracing::info!("======== {} ========", about_this_program());
    if let Some(since) = previous {
        tracing::warn!("The previous session, started {since}, did not close normally (crash, ended from outside, or Windows shut down)");
    }
    let _ = std::fs::write(&mark, local_time(SystemTime::now()));
}

/// The last call before the process ends.
pub fn end_session() {
    tracing::info!("rooPlayer closed normally");
    flush(Duration::from_millis(400));
    if let Some(dir) = dir() {
        let _ = std::fs::remove_file(dir.join(RUNNING_MARK));
    }
}

pub fn about_this_program() -> String {
    let built = option_env!("ROOPLAYER_BUILD_TIME").unwrap_or("");
    let built = if built.is_empty() { String::new() } else { format!(" ({built})") };
    format!("rooPlayer {}{built}, {}, {}", env!("CARGO_PKG_VERSION"), os_version(), std::env::consts::ARCH)
}

#[cfg(target_os = "windows")]
fn os_version() -> String {
    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut VersionInfo) -> i32;
    }
    let mut v = VersionInfo { size: std::mem::size_of::<VersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
    // SAFETY: the struct has the layout of RTL_OSVERSIONINFOW and states its own size
    unsafe { RtlGetVersion(&mut v) };
    format!("Windows {}.{}.{}", v.major, v.minor, v.build)
}

#[cfg(not(target_os = "windows"))]
fn os_version() -> String {
    std::env::consts::OS.to_string()
}

/// Waits until everything reported so far is in the file.
pub fn flush(timeout: Duration) {
    let Some(tx) = SENDER.get() else { return };
    let (done, wait) = sync_channel(1);
    if tx.try_send(Message::Flush(done)).is_ok() {
        let _ = wait.recv_timeout(timeout);
    }
}

fn local_time(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time).format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

pub struct LogLayer;

impl<S: Subscriber> Layer<S> for LogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let Some(tx) = SENDER.get() else { return };
        let mut text = Text::default();
        event.record(&mut text);
        let meta = event.metadata();
        let line = Line { time: SystemTime::now(), level: *meta.level(), target: meta.target(), text: text.0 };
        if let Err(TrySendError::Full(_)) = tx.try_send(Message::Line(line)) {
            LOST.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
struct Text(String);

impl tracing::field::Visit for Text {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name().starts_with("log.") {
            return;
        }
        if !self.0.is_empty() {
            self.0.push(' ');
        }
        let _ = match field.name() {
            "message" => write!(self.0, "{value:?}"),
            name => write!(self.0, "{name}={value:?}"),
        };
    }
}

fn run(mut book: Book, rx: Receiver<Message>) {
    loop {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Message::Line(line)) => {
                let lost = LOST.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    book.write(&format!("{} WARN  [app_log] {lost} messages were lost, too many at once", local_time(line.time)));
                }
                book.add(line);
            }
            Ok(Message::Flush(done)) => {
                book.end_repetition();
                let _ = done.try_send(());
            }
            Err(RecvTimeoutError::Timeout) => book.end_repetition(),
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

struct Quota {
    minute: u64,
    lines: u32,
}

struct Book {
    dir: PathBuf,
    file: Option<File>,
    size: u64,
    last: (Option<Level>, &'static str, String),
    repeated: u32,
    repeated_until: SystemTime,
    quotas: HashMap<&'static str, Quota>,
}

impl Book {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            file: None,
            size: 0,
            last: (None, "", String::new()),
            repeated: 0,
            repeated_until: SystemTime::UNIX_EPOCH,
            quotas: HashMap::new(),
        }
    }

    fn add(&mut self, line: Line) {
        let text = clean(&line.text);
        if self.last.0 == Some(line.level) && self.last.1 == line.target && self.last.2 == text {
            self.repeated += 1;
            self.repeated_until = line.time;
            return;
        }
        self.end_repetition();
        let time = local_time(line.time);
        let minute = line.time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs() / 60;
        let quota = self.quotas.entry(line.target).or_insert(Quota { minute, lines: 0 });
        let left_out = quota.lines.saturating_sub(LINES_PER_MINUTE);
        if quota.minute != minute {
            *quota = Quota { minute, lines: 0 };
            if left_out > 0 {
                self.write(&format!("{time} WARN  [{}] {left_out} more messages were left out, too many within a minute", line.target));
            }
        }
        let quota = self.quotas.get_mut(line.target).expect("just added");
        quota.lines += 1;
        if quota.lines > LINES_PER_MINUTE {
            return;
        }
        self.write(&format!("{time} {:<5} [{}] {text}", line.level.as_str(), line.target));
        self.last = (Some(line.level), line.target, text);
    }

    fn end_repetition(&mut self) {
        if self.repeated > 0 {
            let (level, target) = (self.last.0.unwrap_or(Level::INFO), self.last.1);
            let text = format!("{} {:<5} [{target}] (repeated {} more times)", local_time(self.repeated_until), level.as_str(), self.repeated);
            self.repeated = 0;
            self.write(&text);
        }
    }

    fn write(&mut self, line: &str) {
        let bytes = line.len() as u64 + 1;
        if self.file.is_some() && self.size + bytes > MAX_FILE_BYTES {
            self.file = None;
        }
        if self.file.is_none() {
            self.open(bytes);
        }
        if let Some(file) = &mut self.file {
            match file.write_all(format!("{line}\n").as_bytes()) {
                Ok(()) => self.size += bytes,
                Err(_) => self.file = None,
            }
        }
    }

    fn open(&mut self, bytes: u64) {
        let path = self.dir.join(FILE_NAME);
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        if size(&path) + bytes > MAX_FILE_BYTES {
            let _ = std::fs::remove_file(old_file(&self.dir, MAX_FILES - 1));
            for n in (1..MAX_FILES - 1).rev() {
                let _ = std::fs::rename(old_file(&self.dir, n), old_file(&self.dir, n + 1));
            }
            if std::fs::rename(&path, old_file(&self.dir, 1)).is_err() {
                // Rather lose the old lines than let the file grow
                let _ = std::fs::write(&path, b"");
            }
        }
        self.file = OpenOptions::new().create(true).append(true).open(&path).ok();
        self.size = size(&path);
    }
}

fn old_file(dir: &Path, n: usize) -> PathBuf {
    dir.join(format!("rooplayer.{n}.log"))
}

/// All lines that are left, oldest first.
pub fn read_lines(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for path in (1..MAX_FILES).rev().map(|n| old_file(dir, n)).chain([dir.join(FILE_NAME)]) {
        if let Ok(bytes) = std::fs::read(path) {
            lines.extend(String::from_utf8_lossy(&bytes).lines().map(str::to_string));
        }
    }
    lines
}

pub fn is_problem(line: &str) -> bool {
    // "2026-12-26 22:38:41.123 WARN  [...] ..."
    matches!(line.split_whitespace().nth(2), Some("WARN" | "ERROR"))
}

// ---------------------------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------------------------

static SECRETS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Never writes `secret` to the log. Very short ones are left out, because they would also match
/// ordinary numbers and words; nothing logs them in the first place.
pub fn hide(secret: &str) {
    let secret = secret.trim();
    if secret.len() < 6 {
        return;
    }
    if let Ok(mut all) = SECRETS.write() {
        for form in [secret.to_string(), urlencoding::encode(secret).into_owned()] {
            if !all.contains(&form) {
                all.push(form);
            }
        }
        // A secret may contain another one
        all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    }
}

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("valid pattern"));
    };
}

pattern!(LOGIN_IN_URL, r#"([A-Za-z][A-Za-z0-9+.-]*://)[^/\s"'<>]+@"#);
pattern!(LOGIN_WITH_SLASH, r#"([A-Za-z][A-Za-z0-9+.-]*://)[^/\s"'<>@:]+:([^\s"'<>@]*)@"#);
pattern!(NESTED_URL, r#"(?i)https?%3A(?:%2F|/){2}[^\s&"'<>]+"#);
pattern!(URL, r#"(?i)\b(https?|wss?)://([^\s"'<>/?#\\]+)([^\s"'<>?#\\]*)(\?[^\s"'<>\\]*)?"#);
pattern!(
    NAMED_SECRET,
    r#"(?i)([A-Za-z0-9_-]*(?:token|secret|passw(?:or)?d|passphrase|pwd|api[_-]?key|app[_-]?key|client[_-]?id|authorization|credential|signature|session[_-]?id|cookie)[A-Za-z0-9_-]*(?:\\?["'])?\s*[:=]\s*(?:Some\()?(?:\\?["'])?)(?:(?:Bearer|Basic)\s+)?[^\s"'&,;)}\\]+"#
);
pattern!(KEY_IN_QUERY, r#"(?i)([?&](?:key|sig|k|auth)=)[^&\s"']+"#);
pattern!(BEARER, r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{8,}");
pattern!(JWT, r"\beyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*){0,2}");
pattern!(LONG_HEX, r"\b[0-9A-Fa-f]{32,}\b");
pattern!(LONG_WORD, r"[A-Za-z0-9_-]{40,}");

/// The folder of the Windows user, in every way a path may be written.
static HOME: LazyLock<Option<Regex>> = LazyLock::new(|| home_pattern(&dirs::home_dir()?.to_string_lossy()));

fn home_pattern(home: &str) -> Option<Regex> {
    let parts: Vec<String> = home
        .split(['\\', '/'])
        .filter(|p| !p.is_empty())
        .map(|p| {
            let plain = regex::escape(p).replace(':', "(?::|%3A)");
            let encoded = regex::escape(&urlencoding::encode(p));
            format!("(?:{plain}|{encoded})")
        })
        .collect();
    if parts.len() < 2 {
        return None;
    }
    let lead = if home.starts_with('/') { "/" } else { "" };
    Regex::new(&format!(r"(?i){lead}{}\b", parts.join(r"(?:[\\/]|%5C|%2F)+"))).ok()
}

fn is_local_host(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    match name.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Err(_) => name.eq_ignore_ascii_case("localhost") || name.ends_with(".local") || name.ends_with(".localhost"),
    }
}

/// Of addresses on the internet only the host and the path are kept: a query often holds a signature.
fn clean_url(url: &Captures) -> String {
    let (scheme, host, path) = (&url[1], &url[2], &url[3]);
    let query = url.get(4).map_or("", |q| q.as_str());
    if is_local_host(host) && !path.starts_with("/rest/") {
        return url[0].to_string();
    }
    let path: Vec<&str> = path.split('/').map(|part| if part.len() > 40 { "..." } else { part }).collect();
    format!("{scheme}://{host}{}{}", path.join("/"), if query.is_empty() { "" } else { "?..." })
}

/// A password with an unescaped slash. `host:port/path@x` looks the same but is no login.
fn clean_login(login: &Captures) -> String {
    let port = login[2].split('/').next().unwrap_or_default();
    let is_address = port.parse::<u16>().is_ok();
    if is_address { login[0].to_string() } else { format!("{}***@", &login[1]) }
}

fn clean_word(word: &Captures) -> String {
    let word = &word[0];
    let count = |f: fn(&u8) -> bool| word.bytes().filter(|b| f(b)).count();
    let random = count(u8::is_ascii_digit) >= 3 && count(u8::is_ascii_uppercase) >= 3 && count(u8::is_ascii_lowercase) >= 3;
    if random { "***".to_string() } else { word.to_string() }
}

/// One line without secrets, and without the name of the Windows user.
pub fn clean(text: &str) -> String {
    let end = text.char_indices().nth(MAX_LINE_CHARS * 4).map_or(text.len(), |(i, _)| i);
    let mut out = text[..end].to_string();
    if let Ok(secrets) = SECRETS.read() {
        for secret in secrets.iter().filter(|s| !s.is_empty()) {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), "***");
            }
        }
    }
    out = LOGIN_IN_URL.replace_all(&out, "$1***@").into_owned();
    out = LOGIN_WITH_SLASH.replace_all(&out, clean_login).into_owned();
    out = NESTED_URL.replace_all(&out, "(address)").into_owned();
    out = URL.replace_all(&out, clean_url).into_owned();
    out = BEARER.replace_all(&out, "$1 ***").into_owned();
    out = NAMED_SECRET.replace_all(&out, "$1***").into_owned();
    out = KEY_IN_QUERY.replace_all(&out, "$1***").into_owned();
    out = JWT.replace_all(&out, "***").into_owned();
    out = LONG_HEX.replace_all(&out, "***").into_owned();
    out = LONG_WORD.replace_all(&out, clean_word).into_owned();
    if let Some(home) = HOME.as_ref() {
        out = home.replace_all(&out, "~").into_owned();
    }
    if let Some((i, _)) = out.char_indices().nth(MAX_LINE_CHARS) {
        out.truncate(i);
        out.push_str(" [...]");
    }
    out.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" | ")
}

// ---------------------------------------------------------------------------------------------
// Crashes
// ---------------------------------------------------------------------------------------------

fn report_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let text = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info.location().map(|l| l.to_string()).unwrap_or_default();
        tracing::error!("Internal error in thread '{}' at {at}: {text}", thread.name().unwrap_or("unnamed"));
        // The program goes on after an error in any other thread
        if thread.name() == Some("main") {
            flush(Duration::from_millis(400));
        }
        previous(info);
    }));
}

/// Crashes outside Rust, such as in the ASIO driver of a DAC, which runs inside this process.
#[cfg(target_os = "windows")]
mod crash {
    use std::ffi::c_void;

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        next: *mut ExceptionRecord,
        address: *mut c_void,
    }

    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut c_void,
    }

    type Filter = unsafe extern "system" fn(*const ExceptionPointers) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetUnhandledExceptionFilter(filter: Option<Filter>) -> Option<Filter>;
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, len: u32) -> u32;
    }

    pub fn install() {
        // SAFETY: the filter has the required signature and lives as long as the program
        unsafe { SetUnhandledExceptionFilter(Some(on_crash)) };
    }

    /// The program file that contains `address`, and the distance from its beginning.
    pub(super) fn module_of(address: *const c_void) -> Option<(String, usize)> {
        const FROM_ADDRESS_UNCHANGED_COUNT: u32 = 0x4 | 0x2;
        let mut module = std::ptr::null_mut();
        let mut name = [0u16; 512];
        // SAFETY: both calls only write to the variables given to them
        let len = unsafe {
            if GetModuleHandleExW(FROM_ADDRESS_UNCHANGED_COUNT, address, &mut module) == 0 {
                return None;
            }
            GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32)
        };
        let name = String::from_utf16_lossy(&name[..len as usize]);
        Some((name.rsplit('\\').next().unwrap_or("").to_string(), address as usize - module as usize))
    }

    unsafe extern "system" fn on_crash(info: *const ExceptionPointers) -> i32 {
        if let Some(record) = info.as_ref().and_then(|i| i.record.as_ref()) {
            let place = match module_of(record.address) {
                Some((module, offset)) => format!("{module}+{offset:#x}"),
                None => format!("{:p}", record.address),
            };
            let thread = std::thread::current();
            tracing::error!("CRASH: exception {:#010x} in {place}, thread '{}'", record.code, thread.name().unwrap_or("unnamed"));
            super::flush(std::time::Duration::from_millis(400));
        }
        0 // Windows goes on as if this filter did not exist
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rooplayer-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn line(text: &str, secs: u64) -> Line {
        Line { time: SystemTime::UNIX_EPOCH + Duration::from_secs(secs), level: Level::WARN, target: "test", text: text.to_string() }
    }

    #[test]
    fn secrets_never_reach_the_file() {
        hide("kk-client-7731");
        hide("p@ss word!");
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJ1aWQiOjEyMzQ1Njc4fQ.c2lnbmF0dXJlX2hlcmVfMTIz";
        for (text, secret) in [
            (format!("Authorization: Bearer {jwt}"), jwt),
            (format!("failed with {jwt}"), "eyJ1aWQi"),
            (r#"{"access_token":"abc123DEF","expires_in":3600}"#.into(), "abc123DEF"),
            (r#"{\"refresh_token\":\"abc123DEF\"}"#.into(), "abc123DEF"),
            (r#"AuthData { access_token: Some("abc123DEF"), user: 1 }"#.into(), "abc123DEF"),
            ("https://sp-ad-fa.audio.tidal.com/mediatracks/CAEa/0.flac?token=1766~YWJj&x=1".into(), "YWJj"),
            ("error sending request for url (https://api.example.com/v1?client=abc123DEF&u=1)".into(), "abc123DEF"),
            ("http://127.0.0.1:39840/sox-stream?file_path=C%3A%5Ca.flac&key=f00dfeed&rate=96000".into(), "f00dfeed"),
            ("http://192.168.1.2:39840/rest/stream?u=me&p=abc123DEF&id=5".into(), "abc123DEF"),
            ("http://127.0.0.1:39840/x?url=https%3A%2F%2Fcdn.example.com%2Fa%3Fsig%3Dabc123DEF&rate=1".into(), "abc123DEF"),
            ("smb://me:abc123DEF@nas/music".into(), "abc123DEF"),
            ("https://me:p/w@nas.example.com/".into(), "me:p"),
            ("smb://me:p@ss99@nas/music".into(), "ss99"),
            ("password=abc123DEF user=me".into(), "abc123DEF"),
            ("KKBOX_CLIENT_SECRET=abc123DEF".into(), "abc123DEF"),
            ("X-Tidal-Token: abc123DEF".into(), "abc123DEF"),
            ("rejected kk-client-7731 at login".into(), "7731"),
            ("login p%40ss%20word%21 failed".into(), "p%40ss"),
            ("0123456789abcdef0123456789abcdef".into(), "0123456789abcdef"),
            ("id Ab3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5hJ7k end".into(), "Ab3dE5"),
        ] {
            let cleaned = clean(&text);
            assert!(!cleaned.contains(secret), "{text} -> {cleaned}");
        }
    }

    #[test]
    fn what_helps_to_find_a_problem_stays() {
        for text in [
            "DLNA play failed: 716 Resource not found on uuid:4d696e69-444c-164e-9d41-001122334455",
            r"{0.0.0.00000000}.{1c2d3e4f-aaaa-bbbb-cccc-0123456789ab} 768000 Hz",
            "http://192.168.1.20:39840/stream/19b5aa3c1f20001/audio.dsf",
            "http://192.168.1.20:39840/stream/19b5aa3c1f20001/live@home.flac",
            "http://127.0.0.1:39840/sox-stream?file_path=D%3A%5CMusic%5Ca.flac&rate=384000&bits=32",
            r"Failed to decode 'D:\Music\Teresa Teng\01-Some_Long_Track_Name_From_The_Remastered_Edition.flac'",
            "token accepted",
        ] {
            assert_eq!(clean(text), text);
        }
        assert_eq!(
            clean("https://api.tidal.com/v1/tracks/1234/playbackinfo?countryCode=TW"),
            "https://api.tidal.com/v1/tracks/1234/playbackinfo?..."
        );
        assert_eq!(clean("first\r\n\r\n  second\n"), "first |   second");
        assert!(clean(&"字".repeat(50_000)).chars().count() < MAX_LINE_CHARS + 10);
    }

    #[test]
    fn the_user_name_is_left_out_of_paths() {
        let home = home_pattern(r"C:\Users\Some One").unwrap();
        for text in [
            r"C:\Users\Some One\Music\a.flac",
            r"c:\\users\\some one\\Music\\a.flac",
            "C:/Users/Some One/Music/a.flac",
            "C%3A%5CUsers%5CSome%20One%5CMusic%5Ca.flac",
        ] {
            let cleaned = home.replace_all(text, "~");
            assert!(cleaned.starts_with('~') && cleaned.ends_with("a.flac"), "{cleaned}");
        }
        assert_eq!(home.replace_all(r"C:\Users\Some Oneself\a", "~"), r"C:\Users\Some Oneself\a");
    }

    #[test]
    fn repetitions_and_floods_are_folded() {
        let dir = temp_dir("fold");
        let mut book = Book::new(dir.clone());
        for _ in 0..500 {
            book.add(line("same", 60));
        }
        book.add(line("other", 61));
        for i in 0..1000 {
            book.add(line(&format!("flood {i}"), 62));
        }
        book.add(line("next minute", 121));
        let lines = read_lines(&dir);
        assert!(lines[0].ends_with("WARN  [test] same"), "{}", lines[0]);
        assert!(lines[1].ends_with("(repeated 499 more times)"));
        assert!(lines[2].ends_with("other"));
        assert_eq!(lines.iter().filter(|l| l.contains("flood")).count(), LINES_PER_MINUTE as usize - 2);
        assert!(lines[lines.len() - 2].contains("882 more messages were left out"), "{}", lines[lines.len() - 2]);
        assert!(lines[lines.len() - 1].ends_with("next minute"));
        assert!(lines.iter().all(|l| is_problem(l)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_files_stay_small_and_keep_the_newest_lines() {
        let dir = temp_dir("size");
        let mut book = Book::new(dir.clone());
        let filler = "x".repeat(1000);
        for i in 0..8000 {
            book.write(&format!("{i} {filler}"));
        }
        let sizes: Vec<u64> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).collect();
        assert_eq!(sizes.len(), MAX_FILES);
        assert!(sizes.iter().all(|s| *s <= MAX_FILE_BYTES));
        let numbers: Vec<usize> = read_lines(&dir).iter().map(|l| l.split(' ').next().unwrap().parse().unwrap()).collect();
        assert_eq!(*numbers.last().unwrap(), 7999);
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1));

        // Goes on in the same file after a restart
        drop(book);
        Book::new(dir.clone()).write("8000 after a restart");
        assert_eq!(read_lines(&dir).len(), numbers.len() + 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reporting_never_waits_for_the_disk() {
        // Nobody reads this queue, as if the disk did not answer
        let (tx, _rx) = sync_channel(4);
        let started = std::time::Instant::now();
        let full = (0..10_000).filter(|_| tx.try_send(Message::Line(line("x", 1))).is_err()).count();
        assert_eq!(full, 9_996);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_crash_can_be_traced_to_a_module() {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetTickCount() -> u32;
        }
        let (module, offset) = crash::module_of(GetTickCount as *const std::ffi::c_void).unwrap();
        assert!(module.to_lowercase().ends_with(".dll") || module.to_lowercase().ends_with(".exe"), "{module}");
        assert!(offset > 0);
        assert!(os_version().starts_with("Windows 10.0."));
    }
}
