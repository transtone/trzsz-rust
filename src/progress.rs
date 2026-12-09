//! Port of `trzsz/progress.go`: the single line text progress bar.
//!
//! Layout, truncation order and the ANSI sequences match Go; the colour
//! gradient blends RGB instead of Luv (`go-colorful` + `lipgloss`).

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use unicode_width::UnicodeWidthStr;

use crate::proto::transfer::Progress;

/// Go's `kSpeedArraySize`.
const SPEED_ARRAY_SIZE: usize = 30;

/// Injectable clock, mirroring Go's `timeNowFunc` used by its tests.
type NowFn = Box<dyn Fn() -> SystemTime + Send + Sync>;

static TIME_NOW: OnceLock<Mutex<NowFn>> = OnceLock::new();

fn time_now() -> SystemTime {
    let cell = TIME_NOW.get_or_init(|| Mutex::new(Box::new(SystemTime::now)));
    (cell.lock().expect("time lock"))()
}

/// Test hook: replace the clock (Go `mockTimeNow`).
pub fn set_time_now_func(func: Box<dyn Fn() -> SystemTime + Send + Sync>) {
    let cell = TIME_NOW.get_or_init(|| Mutex::new(Box::new(SystemTime::now)));
    *cell.lock().expect("time lock") = func;
}

/// Test hook: restore the real clock.
pub fn reset_time_now_func() {
    let cell = TIME_NOW.get_or_init(|| Mutex::new(Box::new(SystemTime::now)));
    *cell.lock().expect("time lock") = Box::new(SystemTime::now);
}

/// Live terminal width shared by the filter (which owns the resize poller) and
/// a running progress bar, so a resize is picked up on the next repaint
/// without any global state.
pub type ColumnsHandle = std::sync::Arc<AtomicI32>;

/// Port of Go `getEllipsisString`: truncate to `max` display columns.
pub fn get_ellipsis_string(text: &str, max: usize) -> (String, usize) {
    let limit = max.saturating_sub(3);
    let mut out = String::with_capacity(max);
    let mut length = 0;
    for ch in text.chars() {
        let width = UnicodeWidthStr::width(ch.to_string().as_str());
        if length + width > limit {
            out.push_str("...");
            return (out, length + 3);
        }
        length += width;
        out.push(ch);
    }
    out.push_str("...");
    (out, length + 3)
}

/// Port of Go `convertSizeToString`.
pub fn convert_size_to_string(size: f64) -> String {
    let mut size = size;
    let mut unit = "B";
    if size >= 1024.0 {
        size /= 1024.0;
        unit = "KB";
        if size >= 1024.0 {
            size /= 1024.0;
            unit = "MB";
            if size >= 1024.0 {
                size /= 1024.0;
                unit = "GB";
                if size >= 1024.0 {
                    size /= 1024.0;
                    unit = "TB";
                }
            }
        }
    }
    if size >= 100.0 {
        format!("{size:.0} {unit}")
    } else if size >= 10.0 {
        format!("{size:.1} {unit}")
    } else {
        format!("{size:.2} {unit}")
    }
}

/// Port of Go `convertTimeToString`.
pub fn convert_time_to_string(seconds: f64) -> String {
    let mut seconds = seconds;
    let mut out = String::new();
    if seconds >= 3600.0 {
        let hour = (seconds / 3600.0).floor();
        out.push_str(&format!("{hour:.0}:"));
        seconds -= hour * 3600.0;
    }
    let minute = (seconds / 60.0).floor();
    if minute >= 10.0 {
        out.push_str(&format!("{minute:.0}:"));
    } else {
        out.push_str(&format!("0{minute:.0}:"));
    }
    let second = seconds - minute * 60.0;
    if second >= 10.0 {
        out.push_str(&format!("{second:.0}"));
    } else {
        out.push_str(&format!("0{second:.0}"));
    }
    out
}

/// Port of Go `recentSpeed`.
struct RecentSpeed {
    speed_cnt: usize,
    speed_idx: usize,
    time_array: [Option<SystemTime>; SPEED_ARRAY_SIZE],
    step_array: [i64; SPEED_ARRAY_SIZE],
}

impl Default for RecentSpeed {
    fn default() -> Self {
        Self {
            speed_cnt: 0,
            speed_idx: 0,
            time_array: [None; SPEED_ARRAY_SIZE],
            step_array: [0; SPEED_ARRAY_SIZE],
        }
    }
}

impl RecentSpeed {
    fn init_first_step(&mut self, now: SystemTime) {
        self.time_array[0] = Some(now);
        self.step_array[0] = 0;
        self.speed_cnt = 1;
        self.speed_idx = 1;
    }

    fn elapsed(now: SystemTime, then: Option<SystemTime>) -> f64 {
        now.duration_since(then.unwrap_or(now))
            .unwrap_or(Duration::ZERO)
            .as_secs_f64()
    }

    fn get_speed(&mut self, step: i64, now: SystemTime) -> f64 {
        let speed = if self.speed_cnt <= SPEED_ARRAY_SIZE {
            self.speed_cnt += 1;
            let elapsed = Self::elapsed(now, self.time_array[0]);
            (step - self.step_array[0]) as f64 / elapsed
        } else {
            let elapsed = Self::elapsed(now, self.time_array[self.speed_idx]);
            (step - self.step_array[self.speed_idx]) as f64 / elapsed
        };

        self.time_array[self.speed_idx] = Some(now);
        self.step_array[self.speed_idx] = step;
        self.speed_idx += 1;
        if self.speed_idx >= SPEED_ARRAY_SIZE {
            self.speed_idx = 0;
        }
        if speed.is_nan() { -1.0 } else { speed }
    }
}

/// Port of Go `textProgressBar`.
pub struct TextProgressBar {
    writer: Box<dyn Write + Send>,
    columns: AtomicI32,
    tmux_pane_columns: AtomicI32,
    file_count: i64,
    file_idx: i64,
    file_name: String,
    pre_size: i64,
    file_size: i64,
    file_step: i64,
    start_time: Option<SystemTime>,
    last_update_time: Option<SystemTime>,
    first_write: bool,
    recent_speed: RecentSpeed,
    pausing: AtomicBool,
    live_columns: Option<ColumnsHandle>,
    #[allow(dead_code)] // used once tmux control mode lands (P4)
    tmux_prefix: String,
    color_a: Option<(u8, u8, u8)>,
    color_b: Option<(u8, u8, u8)>,
}

impl TextProgressBar {
    /// Port of Go `newTextProgressBar`.
    pub fn new(
        writer: Box<dyn Write + Send>,
        columns: i32,
        tmux_pane_columns: i32,
        tmux_prefix: &str,
        color_pair: &str,
    ) -> Self {
        let columns = if tmux_pane_columns > 1 {
            tmux_pane_columns - 1 // -1 to avoid messing up the tmux pane
        } else {
            columns
        };
        let mut color_a = None;
        let mut color_b = None;
        let colors: Vec<&str> = color_pair.split_whitespace().collect();
        if colors.len() == 2 {
            color_a = parse_hex(colors[0]);
            color_b = parse_hex(colors[1]);
        }
        Self {
            writer,
            columns: AtomicI32::new(columns),
            tmux_pane_columns: AtomicI32::new(tmux_pane_columns),
            file_count: 0,
            file_idx: 0,
            file_name: String::new(),
            pre_size: 0,
            file_size: 0,
            file_step: 0,
            start_time: None,
            last_update_time: None,
            first_write: true,
            recent_speed: RecentSpeed::default(),
            pausing: AtomicBool::new(false),
            live_columns: None,
            tmux_prefix: tmux_prefix.to_string(),
            color_a,
            color_b,
        }
    }

    fn columns(&self) -> i32 {
        // A live resize wins over the width captured at construction, so the bar
        // follows the window like Go's `progress.setTerminalColumns`. The tmux
        // pane width still pins the layout when the server reports one.
        if self.tmux_pane_columns.load(Ordering::SeqCst) > 1 {
            return self.columns.load(Ordering::SeqCst);
        }
        let live = self
            .live_columns
            .as_ref()
            .map(|handle| handle.load(Ordering::SeqCst))
            .unwrap_or(0);
        if live > 0 {
            live
        } else {
            self.columns.load(Ordering::SeqCst)
        }
    }

    /// Port of Go `progress.setTerminalColumns` for a live handle.
    pub fn attach_columns_handle(&mut self, handle: ColumnsHandle) {
        self.live_columns = Some(handle);
    }

    /// Current drawing width, honouring a resize.
    pub fn terminal_columns(&self) -> i32 {
        self.columns()
    }

    fn hide_cursor(&mut self) {
        self.write_progress("\x1b[?25l");
    }

    /// Port of Go `showCursor`.
    pub fn show_cursor(&mut self) {
        self.write_progress("\x1b[?25h");
    }

    fn write_progress(&mut self, text: &str) {
        // Go `writeProgress`: inside tmux control mode the output is escaped and
        // prefixed so it lands in the right pane.
        if self.tmux_prefix.is_empty() {
            let _ = self.writer.write_all(text.as_bytes());
        } else {
            let encoded = crate::tmuxcc::encode_tmux_output(&self.tmux_prefix, text.as_bytes());
            let _ = self.writer.write_all(&encoded);
        }
        let _ = self.writer.flush();
    }

    fn show_progress(&mut self) {
        let now = time_now();
        if let Some(last) = self.last_update_time
            && now.duration_since(last).unwrap_or(Duration::ZERO) < Duration::from_millis(200)
        {
            return;
        }
        self.last_update_time = Some(now);

        let mut percentage = "100%".to_string();
        if self.file_size != 0 {
            let pct = (self.file_step as f64 * 100.0 / self.file_size as f64).round();
            percentage = format!("{pct:.0}%");
        }
        let total = convert_size_to_string(self.file_step as f64);
        let speed = self.recent_speed.get_speed(self.file_step, now);
        let mut speed_str = "--- B/s".to_string();
        let mut eta_str = "--- ETA".to_string();
        if speed > 0.0 {
            speed_str = format!("{}/s", convert_size_to_string(speed));
            let remaining = (self.file_size - self.file_step) as f64 / speed;
            eta_str = format!("{} ETA", convert_time_to_string(remaining.round()));
        }
        let progress_text = self.get_progress_text(&percentage, &total, &speed_str, &eta_str);
        let progress_text = format!("\x1b[?7l{progress_text}\x1b[?7h");

        if self.first_write {
            self.first_write = false;
            self.write_progress(&progress_text);
            return;
        }

        if self.tmux_pane_columns.load(Ordering::SeqCst) > 0 {
            let text = format!("\x1b[{}D{progress_text}", self.columns());
            self.write_progress(&text);
        } else {
            let text = format!("\r{progress_text}");
            self.write_progress(&text);
        }
    }

    /// Port of Go `getProgressText`.
    fn get_progress_text(&self, percentage: &str, total: &str, speed: &str, eta: &str) -> String {
        const BAR_MIN_LENGTH: i32 = 24;
        let columns = self.columns();

        let mut left = if self.file_count > 1 {
            format!("({}/{}) {}", self.file_idx, self.file_count, self.file_name)
        } else {
            self.file_name.clone()
        };
        let mut left_length = UnicodeWidthStr::width(left.as_str()) as i32;
        let mut right = format!(" {percentage} | {total} | {speed} | {eta}");

        let fits = |left_length: i32, right: &str| {
            columns - left_length - right.len() as i32 >= BAR_MIN_LENGTH
        };

        if !fits(left_length, &right) {
            if left_length > 50 {
                let (text, len) = get_ellipsis_string(&left, 50);
                left = text;
                left_length = len as i32;
            }
            if !fits(left_length, &right) {
                if left_length > 40 {
                    let (text, len) = get_ellipsis_string(&left, 40);
                    left = text;
                    left_length = len as i32;
                }
                if !fits(left_length, &right) {
                    right = format!(" {percentage} | {speed} | {eta}");
                }
                if !fits(left_length, &right) {
                    if left_length > 30 {
                        let (text, len) = get_ellipsis_string(&left, 30);
                        left = text;
                        left_length = len as i32;
                    }
                    if !fits(left_length, &right) {
                        right = format!(" {percentage} | {eta}");
                    }
                    if !fits(left_length, &right) {
                        right = format!(" {percentage}");
                    }
                    if !fits(left_length, &right) {
                        if left_length > 20 {
                            let (text, len) = get_ellipsis_string(&left, 20);
                            left = text;
                            left_length = len as i32;
                        }
                        if !fits(left_length, &right) {
                            left.clear();
                            left_length = 0;
                        }
                    }
                }
            }
        }

        let mut bar_length = columns - right.len() as i32;
        if left_length > 0 {
            bar_length -= left_length + 1;
            left.push(' ');
        }
        let text = format!("{left}{}{right}", self.get_progress_bar(bar_length));
        text.trim().to_string()
    }

    /// Port of Go `getProgressBar`.
    fn get_progress_bar(&self, length: i32) -> String {
        if length < 12 {
            return String::new();
        }
        let total_size = length - 2;
        let mut full_size = total_size;
        if self.file_size != 0 {
            full_size =
                (total_size as f64 * self.file_step as f64 / self.file_size as f64).round() as i32;
        }
        let empty_size = total_size - full_size;

        if let (Some(color_a), Some(color_b)) = (self.color_a, self.color_b) {
            let mut out = String::from("[");
            for i in 0..full_size {
                let ratio = i as f64 / total_size as f64;
                let (r, g, b) = blend(color_a, color_b, ratio);
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m\u{2588}\x1b[0m"));
            }
            out.push_str(&"\u{2591}".repeat(empty_size.max(0) as usize));
            out.push(']');
            return out;
        }

        format!(
            "[\x1b[36m{}{}\x1b[0m]",
            "\u{2588}".repeat(full_size.max(0) as usize),
            "\u{2591}".repeat(empty_size.max(0) as usize)
        )
    }
}

fn parse_hex(text: &str) -> Option<(u8, u8, u8)> {
    let value = text.trim_start_matches('#');
    if value.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&value[0..2], 16).ok()?;
    let g = u8::from_str_radix(&value[2..4], 16).ok()?;
    let b = u8::from_str_radix(&value[4..6], 16).ok()?;
    Some((r, g, b))
}

fn blend(a: (u8, u8, u8), b: (u8, u8, u8), ratio: f64) -> (u8, u8, u8) {
    let mix = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * ratio).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

impl Drop for TextProgressBar {
    /// Go's `resetProgressBar` restores the cursor when the bar goes away.
    fn drop(&mut self) {
        self.show_cursor();
    }
}

impl Progress for TextProgressBar {
    fn erase_line(&mut self) {
        // The bar owns the current row; clearing it here means a finished
        // transfer never leaves a 100% bar behind, whatever the server's final
        // message does (or fails to do) on its way back.
        self.write_progress("\r\x1b[K");
        self.first_write = true;
    }
    fn on_num(&mut self, num: i64) {
        self.file_count = num;
        self.hide_cursor();
    }

    fn on_name(&mut self, name: &str) {
        self.file_name = name.to_string();
        self.file_idx += 1;
        let now = time_now();
        self.start_time = Some(now);
        self.recent_speed.init_first_step(now);
        self.pre_size = 0;
        self.file_step = -1;
    }

    fn on_size(&mut self, size: i64) {
        self.file_size = self.pre_size + size;
    }

    fn on_step(&mut self, step: i64) {
        let step = step + self.pre_size;
        if step <= self.file_step {
            return;
        }
        self.file_step = step;
        if !self.pausing.load(Ordering::SeqCst) {
            self.show_progress();
        }
    }

    fn on_done(&mut self) {
        if self.file_size == 0 {
            return;
        }
        self.file_step = self.file_size;
        self.last_update_time = None;
        self.show_progress();
    }

    fn set_pre_size(&mut self, size: i64) {
        self.pre_size = size;
    }

    fn set_pause(&mut self, pausing: bool) {
        if !pausing {
            self.hide_cursor();
        }
        self.pausing.store(pausing, Ordering::SeqCst);
    }

    fn set_terminal_columns(&mut self, columns: i32) {
        self.columns.store(columns, Ordering::SeqCst);
        // resizing tmux panes is not supported
        if self.tmux_pane_columns.load(Ordering::SeqCst) > 0 {
            self.tmux_pane_columns.store(0, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    /// The clock hook is process wide: progress tests must not run in parallel.
    static CLOCK_LOCK: Mutex<()> = Mutex::new(());

    struct CaptureWriter(Arc<Mutex<Vec<String>>>);

    impl Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(buf).into_owned());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Port of Go `mockTimeNow`: replay a scripted clock, then repeat `fallback`.
    fn mock_time(times: Vec<SystemTime>, fallback: SystemTime) {
        let index = Arc::new(AtomicUsize::new(0));
        set_time_now_func(Box::new(move || {
            let i = index.fetch_add(1, Ordering::SeqCst);
            times.get(i).copied().unwrap_or(fallback)
        }));
    }

    fn at(millis: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(millis)
    }

    /// Port of Go `getProgressLength` (ANSI stripped, wide chars = 2 columns).
    fn display_length(text: &str) -> usize {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
                continue;
            }
            out.push(c);
        }
        UnicodeWidthStr::width(out.as_str())
    }

    #[test]
    fn ellipsis_matches_go() {
        let cases = [
            ("", 10, "...", 3),
            ("中文", 1, "...", 3),
            ("中文", 5, "中...", 5),
            ("😀中", 5, "😀...", 5),
            ("😀中", 6, "😀...", 5),
            ("😀中", 7, "😀中...", 7),
            ("😀q中", 5, "😀...", 5),
            ("😀a中", 6, "😀a...", 6),
            ("😀a中", 7, "😀a...", 6),
            ("😀a中", 8, "😀a中...", 8),
        ];
        for (text, max, expected, expected_len) in cases {
            let (got, len) = get_ellipsis_string(text, max);
            assert_eq!(got, expected, "text={text:?} max={max}");
            assert_eq!(len, expected_len, "text={text:?} max={max}");
        }
    }

    #[test]
    fn size_and_time_formatting() {
        assert_eq!(convert_size_to_string(0.0), "0.00 B");
        assert_eq!(convert_size_to_string(100.0), "100 B");
        assert_eq!(convert_size_to_string(1024.0), "1.00 KB");
        assert_eq!(convert_size_to_string(1536.0), "1.50 KB");
        assert_eq!(convert_size_to_string(10.5 * 1024.0), "10.5 KB");
        assert_eq!(convert_size_to_string(1024.0 * 1024.0), "1.00 MB");

        assert_eq!(convert_time_to_string(0.0), "00:00");
        assert_eq!(convert_time_to_string(59.0), "00:59");
        assert_eq!(convert_time_to_string(61.0), "01:01");
        assert_eq!(convert_time_to_string(3661.0), "1:01:01");
    }

    #[test]
    fn progress_with_empty_file() {
        let _guard = CLOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let captured = Arc::new(Mutex::new(Vec::new()));
        mock_time(vec![at(1646564135000), at(1646564135000)], at(0));
        let mut bar = TextProgressBar::new(
            Box::new(CaptureWriter(Arc::clone(&captured))),
            100,
            0,
            "",
            "",
        );
        bar.on_num(1);
        bar.on_name("中文😀test.txt");
        bar.on_size(0);
        bar.on_step(0);

        let chunks = captured.lock().unwrap().clone();
        assert_eq!(chunks.len(), 2, "chunks: {chunks:?}");
        assert_eq!(display_length(&chunks[1]), 100, "chunks: {chunks:?}");
        assert!(chunks[1].contains("中文😀test.txt ["), "{:?}", chunks[1]);
        assert!(
            chunks[1].contains("] 100% | 0.00 B | --- B/s | --- ETA"),
            "{:?}",
            chunks[1]
        );
    }

    #[test]
    fn progress_with_speed_and_eta() {
        let _guard = CLOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let captured = Arc::new(Mutex::new(Vec::new()));
        mock_time(vec![at(1646564135000), at(1646564135200)], at(0));
        let mut bar = TextProgressBar::new(
            Box::new(CaptureWriter(Arc::clone(&captured))),
            100,
            0,
            "",
            "",
        );
        bar.on_num(1);
        bar.on_name("中文😀test.txt");
        bar.on_size(100);
        bar.on_step(100);

        let chunks = captured.lock().unwrap().clone();
        assert_eq!(display_length(&chunks[1]), 100, "chunks: {chunks:?}");
        assert!(
            chunks[1].contains("] 100% | 100 B | 500 B/s | 00:00 ETA"),
            "{:?}",
            chunks[1]
        );
    }

    #[test]
    fn progress_throttles_updates() {
        let _guard = CLOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let captured = Arc::new(Mutex::new(Vec::new()));
        // Two steps 100ms apart: the second must be throttled (200ms window).
        mock_time(
            vec![at(1646564135000), at(1646564135100), at(1646564135200)],
            at(1646564135200),
        );
        let mut bar = TextProgressBar::new(
            Box::new(CaptureWriter(Arc::clone(&captured))),
            100,
            0,
            "",
            "",
        );
        bar.on_num(1);
        bar.on_name("file.bin");
        bar.on_size(1000);
        bar.on_step(10);
        bar.on_step(20);

        let chunks = captured.lock().unwrap().clone();
        // cursor hide + one progress line
        assert_eq!(chunks.len(), 2, "chunks: {chunks:?}");
    }

    #[test]
    fn resized_terminal_widens_the_bar() {
        let _guard = CLOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let captured = Arc::new(Mutex::new(Vec::new()));
        mock_time(
            vec![at(1646564135000), at(1646564135200), at(1646564135600)],
            at(0),
        );
        let mut bar = TextProgressBar::new(
            Box::new(CaptureWriter(Arc::clone(&captured))),
            80,
            0,
            "",
            "",
        );
        assert_eq!(bar.terminal_columns(), 80);
        bar.on_num(1);
        bar.on_name("file.bin");
        bar.on_size(1000);
        bar.on_step(10);
        assert_eq!(display_length(&captured.lock().unwrap()[1]), 80);

        // The resize poller publishes the new width; the next repaint follows.
        let handle: ColumnsHandle = Arc::new(AtomicI32::new(120));
        bar.attach_columns_handle(Arc::clone(&handle));
        assert_eq!(bar.terminal_columns(), 120);
        bar.on_step(20);
        let chunks = captured.lock().unwrap().clone();
        let widened = display_length(&chunks[chunks.len() - 1]);
        // Integer division of the bar length can add one column.
        assert!(
            (119..=121).contains(&widened),
            "expected ~120 columns after the resize, got {widened}"
        );
    }
}
