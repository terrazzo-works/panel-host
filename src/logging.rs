//! 日志：stderr + 文件 + 主界面「日志」tab 读的内存环形缓冲。
//!
//! 不用 `tracing-appender`：它要起一个后台线程 + channel，而这里的日志量就是一次
//! 运行几百行。一个自己写的 `Layer` 直接写文件、顺手把同一行塞进环形缓冲，既省掉
//! 一个依赖，也保证界面里看到的就是文件里最新的那几百行（不会出现两份格式化逻辑
//! 各写各的）。
//!
//! 文件位置：`$XDG_STATE_HOME/terrazzo/logs/panel-host.log`，没有就用
//! `~/.local/state/terrazzo/logs/panel-host.log`。超过 [`MAX_LOG_BYTES`] 时启动
//! 阶段挪成 `.1`，只留一份 —— 这是一个会一直开着的桌面程序，日志不值得无限长。

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// 内存里保留多少行。够翻最近的故障，也不会让一次警告风暴吃掉几 MB。
pub const KEEP: usize = 500;

/// 文件超过这个大小就在启动时翻篇。
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// 写文件 + 存缓冲的那一份状态。`None` 表示还没 [`init`]。
struct Sink {
    file: Option<File>,
    lines: VecDeque<String>,
    /// 每写一行加一：界面靠它判断"要不要重新拷一份"。
    version: u64,
}

static SINK: std::sync::Mutex<Option<Sink>> = std::sync::Mutex::new(None);
static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Installs the subscriber: stderr as before, plus the file / buffer layer.
pub fn init() {
    let path = log_path();
    if let Some(path) = &path {
        let _ = PATH.set(path.clone());
    }

    *lock() = Some(Sink {
        file: path.as_deref().and_then(open),
        lines: VecDeque::with_capacity(KEEP),
        version: 0,
    });

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            // iced 给每个订阅开的通道只有 100 格；打开新窗口的那一瞬间事件会
            // 一下堆满，它就以 warn 记 "TrySendError { kind: Full }"（一开窗
            // 一百多行）。这是 iced 内部的背压行为，我们这边除了"少订阅"没有别的
            // 处理办法，而真正有用的行会被它淹掉 —— 压到 error。
            "panel_host=info,iced_futures::subscription::tracker=error,warn",
        )
    });

    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(Capture)
        .init();
}

/// Where the log file lives (also shown in the 日志 tab).
pub fn path() -> Option<&'static Path> {
    PATH.get().map(PathBuf::as_path)
}

/// The last [`KEEP`] lines, oldest first.
pub fn snapshot() -> Vec<String> {
    let guard = lock();
    match guard.as_ref() {
        Some(sink) => sink.lines.iter().cloned().collect(),
        None => Vec::new(),
    }
}

/// Bumped on every recorded line, so the UI can skip redundant snapshots.
pub fn version() -> u64 {
    let guard = lock();
    guard.as_ref().map_or(0, |sink| sink.version)
}

fn lock() -> std::sync::MutexGuard<'static, Option<Sink>> {
    // 日志层自己不能 panic：锁中毒就当作没中毒继续用。
    SINK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn push(line: String) {
    let mut guard = lock();
    let Some(sink) = guard.as_mut() else {
        return;
    };

    if let Some(file) = sink.file.as_mut() {
        // 每行都 flush：进程被 kill 掉时也想看到最后几行，代价是一次 write。
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }

    if sink.lines.len() == KEEP {
        sink.lines.pop_front();
    }
    sink.lines.push_back(line);
    sink.version += 1;
}

/// `tracing` 的 layer：把每个事件格式化成一行，交给 [`push`]。
struct Capture;

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);

        let meta = event.metadata();
        push(format!(
            "{} {:5} {}: {}{}",
            timestamp(),
            level_name(meta.level()),
            meta.target(),
            fields.message,
            fields.rest
        ));
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    /// 结构化字段拼成 ` k=v` 追加在消息后面（`path=... err=...`）。
    rest: String,
}

impl Fields {
    fn take(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = value;
        } else {
            self.rest.push(' ');
            self.rest.push_str(field.name());
            self.rest.push('=');
            self.rest.push_str(&value);
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.take(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.take(field, format!("{value:?}"));
    }
}

fn level_name(level: &Level) -> &'static str {
    match *level {
        Level::TRACE => "TRACE",
        Level::DEBUG => "DEBUG",
        Level::INFO => "INFO",
        Level::WARN => "WARN",
        Level::ERROR => "ERROR",
    }
}

/// 当前时间的 ISO-8601（UTC）表示，和日志行里的时间戳同一种写法。
pub fn now_stamp() -> String {
    timestamp()
}

/// `2026-11-30T07:00:21.343Z`（UTC）。没有 `chrono` 这类依赖，日期用
/// Howard Hinnant 的 civil_from_days 算，几十行搞定。
fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);

    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        now.subsec_millis()
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]

    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `$XDG_STATE_HOME/terrazzo/logs/panel-host.log`，退到 `~/.local/state/...`。
fn log_path() -> Option<PathBuf> {
    let base = if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        PathBuf::from(dir)
    } else {
        PathBuf::from(std::env::var_os("HOME")?).join(".local/state")
    };

    Some(base.join("terrazzo/logs/panel-host.log"))
}

fn open(path: &Path) -> Option<File> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }

    let too_big = std::fs::metadata(path)
        .map(|meta| meta.len() > MAX_LOG_BYTES)
        .unwrap_or(false);
    if too_big {
        let rotated = path.with_file_name("panel-host.log.1");
        let _ = std::fs::rename(path, rotated);
    }

    OpenOptions::new().create(true).append(true).open(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_converted_to_calendar_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        // 闰日：2024-02-29 是 Unix 第 19782 天。
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn timestamps_are_iso_8601_in_utc() {
        let stamp = timestamp();
        assert_eq!(stamp.len(), 24, "unexpected timestamp: {stamp}");
        assert!(stamp.ends_with('Z'), "unexpected timestamp: {stamp}");
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[10..11], "T");
        assert_eq!(&stamp[19..20], ".");
    }

    #[test]
    fn pushed_lines_show_up_in_the_snapshot_and_stop_at_the_cap() {
        *lock() = Some(Sink {
            file: None,
            lines: VecDeque::new(),
            version: 0,
        });

        push("first".to_owned());
        assert_eq!(snapshot(), vec!["first".to_owned()]);
        assert_eq!(version(), 1);

        for index in 0..KEEP + 10 {
            push(format!("line {index}"));
        }

        let lines = snapshot();
        assert_eq!(lines.len(), KEEP);
        assert_eq!(lines.last().unwrap(), &format!("line {}", KEEP + 9));
        assert_eq!(version(), 1 + (KEEP as u64 + 10));

        *lock() = None;
    }

    /// 日志目录不存在时要自己建出来，而且是追加而不是覆盖。
    #[test]
    fn the_log_file_is_created_and_appended_to() {
        let dir = std::env::temp_dir().join(format!("terrazzo-log-test-{}", std::process::id()));
        let path = dir.join("logs/panel-host.log");
        let _ = std::fs::remove_dir_all(&dir);

        let mut file = open(&path).expect("the log file opens");
        writeln!(file, "first").unwrap();
        drop(file);

        let mut file = open(&path).expect("the log file re-opens");
        writeln!(file, "second").unwrap();
        drop(file);

        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "first\nsecond\n");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
