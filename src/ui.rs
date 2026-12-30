//! Terminal user interface for apkpm.
//!
//! All command output goes through [`Ui`]. In a TTY it uses ANSI colors,
//! in-place progress bars and spinners; when stdout is not a TTY (pipes,
//! `run-as`, logs, tests) it emits stable plain lines without ANSI escapes
//! and without `\r`.

use std::cell::RefCell;
use std::io::{self, BufRead, Write};
use std::rc::Rc;
use std::time::Instant;

use crate::util::{format_mmss, format_size};

const GREEN: &str = "32";
const RED: &str = "31";
const YELLOW: &str = "33";
const CYAN: &str = "36";
const BOLD: &str = "1";
const DIM: &str = "2";
const BOLD_CYAN: &str = "1;36";

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BAR_WIDTH: usize = 20;

/// Resolve effective color usage. ANSI colors are only enabled on a TTY and
/// when not disabled by `--no-color`, `NO_COLOR` or `TERM=dumb`.
pub fn resolve_color(
    stdout_tty: bool,
    no_color_flag: bool,
    no_color_env: bool,
    term_dumb: bool,
) -> bool {
    stdout_tty && !no_color_flag && !no_color_env && !term_dumb
}

#[derive(Clone, Debug)]
pub struct UiOpts {
    pub tty: bool,
    pub color: bool,
    pub quiet: bool,
    pub verbose: bool,
    /// Interactive confirmation is possible (stdin and stdout are TTYs).
    pub interactive: bool,
    pub width: usize,
}

impl Default for UiOpts {
    fn default() -> Self {
        UiOpts {
            tty: false,
            color: false,
            quiet: false,
            verbose: false,
            interactive: false,
            width: 80,
        }
    }
}

impl UiOpts {
    pub fn plain() -> Self {
        UiOpts::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Plain,
    Green,
    Red,
    Yellow,
    Cyan,
    Dim,
    Bold,
}

impl Style {
    fn code(self) -> Option<&'static str> {
        match self {
            Style::Plain => None,
            Style::Green => Some(GREEN),
            Style::Red => Some(RED),
            Style::Yellow => Some(YELLOW),
            Style::Cyan => Some(CYAN),
            Style::Dim => Some(DIM),
            Style::Bold => Some(BOLD),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub text: String,
    pub style: Style,
}

impl Cell {
    pub fn new(text: impl Into<String>) -> Self {
        Cell {
            text: text.into(),
            style: Style::Plain,
        }
    }
    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        Cell {
            text: text.into(),
            style,
        }
    }
}

/// Shared in-memory writer used by tests to capture UI output.
#[derive(Clone, Default)]
pub struct SharedBuffer(Rc<RefCell<Vec<u8>>>);

impl SharedBuffer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.borrow()).into_owned()
    }
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
struct ProgressState {
    started: Instant,
    last_len: usize,
}

#[derive(Debug)]
struct SpinState {
    label: String,
    started: Instant,
    frame: usize,
    last_len: usize,
}

pub struct Ui {
    out: Box<dyn Write>,
    tty: bool,
    color: bool,
    quiet: bool,
    pub verbose: bool,
    interactive: bool,
    width: usize,
    progress: Option<ProgressState>,
    spin: Option<SpinState>,
}

impl Ui {
    pub fn new(out: Box<dyn Write>, opts: UiOpts) -> Self {
        Ui {
            out,
            tty: opts.tty,
            color: opts.color && opts.tty,
            quiet: opts.quiet,
            verbose: opts.verbose,
            interactive: opts.interactive,
            width: if opts.width == 0 { 80 } else { opts.width },
            progress: None,
            spin: None,
        }
    }

    /// UI that discards everything (used when temporarily moving the real UI).
    pub fn sink() -> Ui {
        Ui::new(
            Box::new(io::sink()),
            UiOpts {
                quiet: true,
                ..UiOpts::plain()
            },
        )
    }

    /// UI writing into a shared buffer (tests).
    pub fn for_test(opts: UiOpts) -> (Ui, SharedBuffer) {
        let buf = SharedBuffer::new();
        let ui = Ui::new(Box::new(buf.clone()), opts);
        (ui, buf)
    }

    pub fn is_tty(&self) -> bool {
        self.tty
    }
    pub fn is_color(&self) -> bool {
        self.color
    }
    pub fn is_quiet(&self) -> bool {
        self.quiet
    }
    pub fn is_interactive(&self) -> bool {
        self.interactive
    }
    pub fn width(&self) -> usize {
        self.width
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{}m{}\x1b[0m", code, s)
        } else {
            s.to_string()
        }
    }

    pub fn style(&self, style: Style, s: &str) -> String {
        match style.code() {
            Some(c) => self.paint(c, s),
            None => s.to_string(),
        }
    }

    fn fit(&self, s: &str) -> String {
        if self.tty {
            truncate_cols(s, self.width)
        } else {
            s.to_string()
        }
    }

    fn emit(&mut self, line: &str) {
        let line = self.fit(line);
        let _ = writeln!(self.out, "{}", line);
        let _ = self.out.flush();
    }

    /// Normal line; suppressed by `--quiet`.
    pub fn line(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        self.emit(s);
    }

    /// Line that is always printed (final summaries, fatal results).
    pub fn summary(&mut self, s: &str) {
        self.emit(s);
    }

    /// Primary command data (tables, `info` fields, `doctor` lines): printed
    /// even with `--quiet`.
    pub fn data(&mut self, s: &str) {
        self.emit(s);
    }

    /// Data table, printed even with `--quiet`.
    pub fn data_table(&mut self, headers: &[&str], rows: &[Vec<Cell>]) {
        let lines = render_table(headers, rows, self.color);
        for line in lines {
            self.emit(&line);
        }
    }

    /// Final success line (green on TTY), always printed.
    pub fn success(&mut self, s: &str) {
        let text = if self.color {
            self.paint(GREEN, &self.fit(s))
        } else {
            self.fit(s)
        };
        let _ = writeln!(self.out, "{}", text);
        let _ = self.out.flush();
    }

    /// Force plain output (no TTY styling, no ANSI, no `\r`), e.g. `--dry-run`.
    pub fn force_plain(&mut self) {
        self.tty = false;
        self.color = false;
        self.width = 80;
        self.progress = None;
        self.spin = None;
    }

    /// Section heading (bold cyan on TTY).
    pub fn heading(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        let text = if self.color {
            self.paint(BOLD_CYAN, &self.fit(s))
        } else {
            self.fit(s)
        };
        let _ = writeln!(self.out, "{}", text);
        let _ = self.out.flush();
    }

    /// Step line, e.g. `Resolving apps...` (suppressed by `--quiet`).
    pub fn step(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        self.emit(s);
    }

    /// Dimmed secondary text.
    pub fn dim(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        let text = if self.color {
            self.paint(DIM, &self.fit(s))
        } else {
            self.fit(s)
        };
        let _ = writeln!(self.out, "{}", text);
        let _ = self.out.flush();
    }

    /// `✓ text`; suppressed by `--quiet`.
    pub fn ok(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        let mark = self.paint(GREEN, "✓");
        let body = self.fit(s);
        let _ = writeln!(self.out, "{} {}", mark, body);
        let _ = self.out.flush();
    }

    /// `✗ text`; always printed (errors survive `--quiet`).
    pub fn fail(&mut self, s: &str) {
        let mark = self.paint(RED, "✗");
        let body = self.fit(s);
        let _ = writeln!(self.out, "{} {}", mark, body);
        let _ = self.out.flush();
    }

    /// `! text` warning; suppressed by `--quiet`.
    pub fn warn(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        let mark = self.paint(YELLOW, "!");
        let body = self.fit(s);
        let _ = writeln!(self.out, "{} {}", mark, body);
        let _ = self.out.flush();
    }

    /// Indented sub-step: `  text`.
    pub fn sub(&mut self, s: &str) {
        if self.quiet {
            return;
        }
        self.emit(&format!("  {}", s));
    }

    /// Indented `  ✓ detail` / `  ✗ detail`. Failed checks are always printed.
    pub fn check(&mut self, ok: bool, detail: &str) {
        if ok && self.quiet {
            return;
        }
        let body = self.fit(detail);
        let line = if ok {
            format!("  {} {}", self.paint(GREEN, "✓"), body)
        } else {
            format!("  {} {}", self.paint(RED, "✗"), body)
        };
        let _ = writeln!(self.out, "{}", line);
        let _ = self.out.flush();
    }

    /// Debug output, only with `--verbose` (and not with `--quiet`).
    pub fn debug(&mut self, s: &str) {
        if !self.verbose || self.quiet {
            return;
        }
        let line = format!("debug: {}", s);
        let text = if self.color {
            self.paint(DIM, &self.fit(&line))
        } else {
            self.fit(&line)
        };
        let _ = writeln!(self.out, "{}", text);
        let _ = self.out.flush();
    }

    /// One line of an `update` progress list:
    /// `[1/4] RikkaApps/Shizuku .......... v13.6.0`
    pub fn update_line(&mut self, left: &str, dots: usize, value: &str, failed: bool, dim: bool) {
        if self.quiet {
            return;
        }
        let plain = if dots > 0 {
            format!("{} {} {}", left, ".".repeat(dots), value)
        } else {
            format!("{} {}", left, value)
        };
        let rendered = if self.tty {
            let fitted = truncate_cols(&plain, self.width);
            if !self.color || fitted != plain {
                fitted
            } else {
                let prefix = &plain[..plain.len() - value.len()];
                if failed {
                    format!("{}{}", prefix, self.paint(RED, value))
                } else if dim {
                    format!("{}{}", prefix, self.paint(DIM, value))
                } else {
                    plain
                }
            }
        } else {
            plain
        };
        let _ = writeln!(self.out, "{}", rendered);
        let _ = self.out.flush();
    }

    /// Render a simple aligned table (suppressed by `--quiet`).
    pub fn table(&mut self, headers: &[&str], rows: &[Vec<Cell>]) {
        if self.quiet {
            return;
        }
        for line in render_table(headers, rows, self.color) {
            self.emit(&line);
        }
    }

    // ---- progress bar -------------------------------------------------

    /// Start a download: prints `Downloading app tag (size)`.
    pub fn download_begin(&mut self, app: &str, tag: &str, total: Option<u64>) {
        if self.quiet {
            return;
        }
        let label = match total {
            Some(t) if t > 0 => format!("Downloading {} {} ({})", app, tag, format_size(t)),
            _ => format!("Downloading {} {}", app, tag),
        };
        self.emit(&label);
        if self.tty {
            self.progress = Some(ProgressState {
                started: Instant::now(),
                last_len: 0,
            });
        }
    }

    /// Update the in-place progress bar (TTY only; no-op otherwise).
    pub fn download_progress(&mut self, done: u64, total: Option<u64>) {
        if self.quiet || !self.tty {
            return;
        }
        let Some(state) = self.progress.as_mut() else {
            return;
        };
        let elapsed = state.started.elapsed().as_secs_f64();
        let text = format_progress(done, total, elapsed, self.width);
        let text = truncate_cols(&format!("  {}", text), self.width);
        let new_len = text.chars().count();
        let pad = state.last_len.saturating_sub(new_len);
        let _ = write!(self.out, "\r{}{}", text, " ".repeat(pad));
        let _ = self.out.flush();
        state.last_len = new_len;
    }

    /// Finish the download: final bar line on TTY, `Downloaded <size>` line in plain mode.
    pub fn download_end(&mut self, done: u64, total: Option<u64>) {
        if self.quiet {
            return;
        }
        let done_label = format!("Downloaded {}", format_size(done));
        if self.tty {
            self.download_progress(done, total);
            let _ = writeln!(self.out);
            let _ = self.out.flush();
            self.progress = None;
            let text = self.paint(DIM, &format!("  {}", done_label));
            let _ = writeln!(self.out, "{}", text);
            let _ = self.out.flush();
        } else {
            self.emit(&done_label);
        }
    }

    /// Abort a download: render the final progress line, terminate it with a
    /// newline and reset progress state. In quiet mode only the state is reset.
    pub fn download_abort(&mut self, done: u64, total: Option<u64>) {
        if self.quiet {
            self.progress = None;
            return;
        }
        if self.tty && self.progress.is_some() {
            self.download_progress(done, total);
            let _ = writeln!(self.out);
            let _ = self.out.flush();
        }
        self.progress = None;
        self.check(false, "download failed");
    }

    // ---- spinner / long-running steps ---------------------------------

    /// Begin a long-running step. Plain mode prints the label line; TTY starts a spinner.
    pub fn step_start(&mut self, label: &str) {
        if self.quiet {
            return;
        }
        if self.tty {
            let mut st = SpinState {
                label: label.to_string(),
                started: Instant::now(),
                frame: 0,
                last_len: 0,
            };
            self.render_spin(&mut st);
            self.spin = Some(st);
        } else {
            self.emit(label);
        }
    }

    fn render_spin(&mut self, st: &mut SpinState) {
        let elapsed = st.started.elapsed().as_secs_f64();
        let frame = SPINNER_FRAMES[st.frame % SPINNER_FRAMES.len()];
        let text = format!("{} {} {:.1}s", st.label, frame, elapsed);
        let text = truncate_cols(&text, self.width);
        let new_len = text.chars().count();
        let pad = st.last_len.saturating_sub(new_len);
        let _ = write!(self.out, "\r{}{}", text, " ".repeat(pad));
        let _ = self.out.flush();
        st.last_len = new_len;
    }

    /// Advance the spinner (called from the subprocess wait loop).
    pub fn spin_tick(&mut self) {
        if self.quiet || !self.tty {
            return;
        }
        if let Some(mut st) = self.spin.take() {
            st.frame = st.frame.wrapping_add(1);
            self.render_spin(&mut st);
            self.spin = Some(st);
        }
    }

    /// Complete a long-running step with `✓`/`✗` and detail.
    pub fn step_finish(&mut self, ok: bool, detail: &str) {
        let st = self.spin.take();
        if self.quiet {
            return;
        }
        if self.tty {
            if let Some(st) = st {
                let elapsed = st.started.elapsed().as_secs_f64();
                let pad = st.last_len;
                let _ = write!(self.out, "\r{}\r", " ".repeat(pad));
                let mark = if ok {
                    self.paint(GREEN, "✓")
                } else {
                    self.paint(RED, "✗")
                };
                let text = format!("{} {} {} ({:.1}s)", st.label, mark, detail, elapsed);
                let text = truncate_cols(&text, self.width);
                let _ = writeln!(self.out, "{}", text);
                let _ = self.out.flush();
            } else {
                self.check(ok, detail);
            }
        } else {
            self.check(ok, detail);
        }
    }

    /// Write a prompt without a trailing newline (interactive menus).
    pub fn prompt(&mut self, s: &str) {
        let line = self.fit(s);
        let _ = write!(self.out, "{}", line);
        let _ = self.out.flush();
    }

    /// Ask `Proceed? [y/N]` on `input`; returns true only for `y`/`yes`.
    pub fn confirm<R: BufRead>(&mut self, prompt: &str, input: &mut R) -> bool {
        let _ = write!(self.out, "{}", prompt);
        let _ = self.out.flush();
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => false,
            Ok(_) => parse_yes_no(&line),
        }
    }
}

/// Parses a confirmation answer: only `y`/`yes` (case-insensitive) confirm.
pub fn parse_yes_no(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Number of visible characters in `s`, ignoring ANSI CSI escape sequences.
pub fn visible_len(s: &str) -> usize {
    let mut n = 0usize;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' && it.peek() == Some(&'[') {
            it.next();
            for nxt in it.by_ref() {
                if nxt.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        n += 1;
    }
    n
}

/// Truncate to at most `width` visible chars, appending `…` when cut.
/// ANSI CSI escape sequences are preserved and not counted towards `width`.
pub fn truncate_cols(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if visible_len(s) <= width {
        return s.to_string();
    }
    let keep = width.saturating_sub(1);
    let mut out = String::new();
    let mut vis = 0usize;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' && it.peek() == Some(&'[') {
            out.push(c);
            out.push(it.next().unwrap());
            for nxt in it.by_ref() {
                out.push(nxt);
                if nxt.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        if vis >= keep {
            break;
        }
        out.push(c);
        vis += 1;
    }
    out.push('…');
    if s.contains('\x1b') {
        out.push_str("\x1b[0m");
    }
    out
}

/// Pure progress-bar formatter.
///
/// Known total: `[####----------------] 5.2 MB / 16.2 MB 32% 3.1 MB/s ETA 00:03`
/// Unknown/zero total: `[--------------------] 5.2 MB 3.1 MB/s`
///
/// `done` is clamped for the bar/percent; `elapsed_secs` <= 0.05 reports 0 B/s.
pub fn format_progress(done: u64, total: Option<u64>, elapsed_secs: f64, width: usize) -> String {
    let speed = if elapsed_secs > 0.05 && done > 0 {
        done as f64 / elapsed_secs
    } else {
        0.0
    };
    let speed_s = format!("{}/s", format_size(speed as u64));
    let text = match total {
        Some(t) if t > 0 => {
            let ratio = (done as f64 / t as f64).clamp(0.0, 1.0);
            let pct = ratio * 100.0;
            let filled = ((ratio * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
            let eta = if done >= t {
                0.0
            } else if speed > 0.0 {
                (t - done) as f64 / speed
            } else {
                f64::NAN
            };
            let eta_s = if eta.is_finite() {
                format_mmss(eta)
            } else {
                "--:--".to_string()
            };
            format!(
                "[{}{}] {} / {} {:.0}% {} ETA {}",
                "#".repeat(filled),
                "-".repeat(BAR_WIDTH - filled),
                format_size(done.min(t)),
                format_size(t),
                pct,
                speed_s,
                eta_s
            )
        }
        _ => format!(
            "[{}] {} {}",
            "-".repeat(BAR_WIDTH),
            format_size(done),
            speed_s
        ),
    };
    if width > 0 {
        truncate_cols(&text, width)
    } else {
        text
    }
}

/// Render table lines (pure; used by [`Ui::table`] and tests).
pub fn render_table(headers: &[&str], rows: &[Vec<Cell>], color: bool) -> Vec<String> {
    let ncols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < ncols {
                widths[i] = widths[i].max(cell.text.chars().count());
            }
        }
    }
    let mut lines = Vec::new();
    let header_line = headers
        .iter()
        .enumerate()
        .map(|(i, h)| pad_right(h, widths[i]))
        .collect::<Vec<_>>()
        .join("  ");
    lines.push(if color {
        format!("\x1b[{}m{}\x1b[0m", BOLD, header_line.trim_end())
    } else {
        header_line.trim_end().to_string()
    });
    for row in rows {
        let mut parts = Vec::new();
        for (i, cell) in row.iter().enumerate() {
            if i >= ncols {
                break;
            }
            let padded = pad_right(&cell.text, widths[i]);
            parts.push(style_cell(&padded, cell.style, color));
        }
        lines.push(parts.join("  ").trim_end().to_string());
    }
    lines
}

fn pad_right(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(width - len))
    }
}

fn style_cell(s: &str, style: Style, color: bool) -> String {
    if !color {
        return s.to_string();
    }
    match style.code() {
        Some(c) => format!("\x1b[{}m{}\x1b[0m", c, s),
        None => s.to_string(),
    }
}

/// Terminal width via `TIOCGWINSZ`, fallback 80.
#[cfg(unix)]
pub fn terminal_width() -> usize {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col > 0 {
        (ws.ws_col as usize).clamp(20, 500)
    } else {
        80
    }
}

#[cfg(not(unix))]
pub fn terminal_width() -> usize {
    80
}

/// Build UI options from process state.
pub fn detect_opts(no_color_flag: bool, quiet: bool, verbose: bool) -> UiOpts {
    use std::io::IsTerminal;
    let stdout_tty = io::stdout().is_terminal();
    let stdin_tty = io::stdin().is_terminal();
    let no_color_env = std::env::var_os("NO_COLOR")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let term_dumb = std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false);
    let color = resolve_color(stdout_tty, no_color_flag, no_color_env, term_dumb);
    UiOpts {
        tty: stdout_tty,
        color,
        quiet,
        verbose,
        interactive: stdout_tty && stdin_tty,
        width: if stdout_tty { terminal_width() } else { 80 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn plain() -> (Ui, SharedBuffer) {
        Ui::for_test(UiOpts::plain())
    }

    #[test]
    fn color_resolution() {
        assert!(resolve_color(true, false, false, false));
        assert!(!resolve_color(false, false, false, false));
        assert!(!resolve_color(true, true, false, false));
        assert!(!resolve_color(true, false, true, false));
        assert!(!resolve_color(true, false, false, true));
    }

    #[test]
    fn plain_output_has_no_ansi_or_cr() {
        let (mut ui, buf) = plain();
        ui.heading("Header");
        ui.step("Step");
        ui.ok("ok line");
        ui.fail("fail line");
        ui.warn("warn line");
        ui.check(true, "check ok");
        ui.check(false, "check bad");
        ui.table(
            &["A", "B"],
            &[vec![Cell::new("x"), Cell::styled("upgrade", Style::Cyan)]],
        );
        ui.step_start("Installing");
        ui.spin_tick();
        ui.step_finish(true, "Success");
        ui.download_begin("app", "v1", Some(1000));
        ui.download_progress(500, Some(1000));
        ui.download_end(1000, Some(1000));
        let out = buf.contents();
        assert!(
            !out.contains('\x1b'),
            "plain output must not contain ANSI: {out:?}"
        );
        assert!(
            !out.contains('\r'),
            "plain output must not contain CR: {out:?}"
        );
        assert!(out.contains("Header\nStep\n✓ ok line\n✗ fail line\n! warn line\n"));
        assert!(out.contains("  ✓ check ok\n  ✗ check bad\n"));
        assert!(out.contains("A  B\nx  upgrade\n"));
        assert!(out.contains("Installing\n  ✓ Success\n"));
        assert!(out.contains("Downloading app v1 (1000 B)\nDownloaded 1000 B\n"));
    }

    #[test]
    fn quiet_keeps_only_errors_and_summary() {
        let opts = UiOpts {
            quiet: true,
            ..UiOpts::plain()
        };
        let (mut ui, buf) = Ui::for_test(opts);
        ui.line("noise");
        ui.heading("head");
        ui.step("step");
        ui.ok("ok");
        ui.warn("warn");
        ui.sub("sub");
        ui.table(&["A"], &[vec![Cell::new("x")]]);
        ui.fail("boom");
        ui.check(false, "bad");
        ui.summary("Updated: 1, not modified: 0, failed: 1");
        let out = buf.contents();
        assert!(!out.contains("noise"));
        assert!(!out.contains("head"));
        assert!(!out.contains("warn"));
        assert!(out.contains("✗ boom"));
        assert!(out.contains("  ✗ bad"));
        assert!(out.contains("Updated: 1, not modified: 0, failed: 1"));
    }

    #[test]
    fn tty_color_uses_ansi_and_plain_without_color_does_not() {
        let opts = UiOpts {
            tty: true,
            color: true,
            ..UiOpts::plain()
        };
        let (mut ui, buf) = Ui::for_test(opts);
        ui.ok("done");
        let out = buf.contents();
        assert!(out.contains("\x1b[32m✓\x1b[0m"));
        // color disabled on TTY: no ESC at all, even for spinner/progress.
        let opts = UiOpts {
            tty: true,
            color: false,
            ..UiOpts::plain()
        };
        let (mut ui, buf2) = Ui::for_test(opts);
        ui.ok("done");
        ui.step_start("Installing");
        ui.spin_tick();
        ui.step_finish(true, "Success");
        ui.download_begin("app", "v1", Some(10));
        ui.download_progress(5, Some(10));
        ui.download_end(10, Some(10));
        let out = buf2.contents();
        assert!(!out.contains('\x1b'), "no ANSI when color is off: {out:?}");
        assert!(out.contains('\r'));
    }

    #[test]
    fn tty_truncates_long_lines() {
        let opts = UiOpts {
            tty: true,
            color: false,
            width: 20,
            ..UiOpts::plain()
        };
        let (mut ui, buf) = Ui::for_test(opts);
        ui.line("012345678901234567890123456789");
        let out = buf.contents();
        let first = out.lines().next().unwrap();
        assert_eq!(first.chars().count(), 20);
        assert!(first.ends_with('…'));
        // Plain mode never truncates long lines.
        let (mut ui, buf) = plain();
        let long = "x".repeat(300);
        ui.line(&long);
        assert_eq!(buf.contents().trim_end(), long);
    }

    #[test]
    fn ansi_aware_truncation_and_table_on_narrow_tty() {
        assert_eq!(visible_len("\x1b[32mcurrent\x1b[0m"), 7);
        // Fits by visible width -> untouched.
        assert_eq!(
            truncate_cols("\x1b[32mcurrent\x1b[0m", 7),
            "\x1b[32mcurrent\x1b[0m"
        );
        let cut = truncate_cols("\x1b[32mcurrent\x1b[0m", 5);
        assert_eq!(visible_len(&cut), 5);
        assert!(cut.contains('\u{2026}'));
        assert!(cut.ends_with("\x1b[0m"));
        // Colored table row with 73 visible columns must not be cut at width 80
        // even though ANSI codes make the byte/char length longer.
        let opts = UiOpts {
            tty: true,
            color: true,
            width: 80,
            ..UiOpts::plain()
        };
        let (mut ui, buf) = Ui::for_test(opts);
        let rows = vec![vec![
            Cell::new("metrolist"),
            Cell::new("com.metrolist.music"),
            Cell::new("156"),
            Cell::new("v14.2.1"),
            Cell::styled("upgrade", Style::Cyan),
        ]];
        ui.table(
            &["APP", "PACKAGE", "INSTALLED", "AVAILABLE", "STATUS"],
            &rows,
        );
        let out = buf.contents();
        assert!(out.contains("\x1b[36mupgrade\x1b[0m"), "{out:?}");
        assert!(
            !out.contains('\u{2026}'),
            "fits in 80 cols, must not truncate: {out:?}"
        );
    }

    #[test]
    fn download_abort_finishes_progress_line() {
        let opts = UiOpts {
            tty: true,
            color: false,
            width: 100,
            ..UiOpts::plain()
        };
        let (mut ui, buf) = Ui::for_test(opts);
        ui.download_begin("app", "v1", Some(100));
        ui.download_progress(50, Some(100));
        ui.download_abort(50, Some(100));
        let out = buf.contents();
        assert!(out.ends_with("download failed\n"), "{out:?}");
        assert!(out.contains("  ✗ download failed"), "{out:?}");
        assert!(!out.ends_with("\r"));
        // Plain mode: Downloading line + failure line.
        let (mut ui, buf) = plain();
        ui.download_begin("app", "v1", Some(100));
        ui.download_abort(0, Some(100));
        assert_eq!(
            buf.contents(),
            "Downloading app v1 (100 B)\n  ✗ download failed\n"
        );
        // Quiet mode prints nothing but still resets state (subsequent end is a no-op).
        let (mut ui, buf) = Ui::for_test(UiOpts {
            quiet: true,
            ..UiOpts::plain()
        });
        ui.download_begin("app", "v1", Some(100));
        ui.download_abort(0, Some(100));
        ui.download_end(100, Some(100));
        assert_eq!(buf.contents(), "");
    }

    #[test]
    fn progress_formula_cases() {
        let p0 = format_progress(0, Some(100), 1.0, 80);
        assert!(p0.starts_with('['));
        assert!(p0.contains(" 0% "), "{p0}");
        assert!(p0.contains(&"-".repeat(BAR_WIDTH)));
        let p50 = format_progress(50, Some(100), 1.0, 80);
        assert!(
            p50.contains(&format!("[{}{}]", "#".repeat(10), "-".repeat(10))),
            "{p50}"
        );
        assert!(p50.contains(" 50% "), "{p50}");
        assert!(p50.contains("50 B / 100 B"), "{p50}");
        assert!(p50.contains("ETA 00:01"), "{p50}");
        let p100 = format_progress(100, Some(100), 2.0, 80);
        assert!(p100.contains(&"#".repeat(BAR_WIDTH)), "{p100}");
        assert!(p100.contains(" 100% "), "{p100}");
        assert!(p100.contains("ETA 00:00"), "{p100}");
        // Clamp when done > total.
        let over = format_progress(200, Some(100), 1.0, 80);
        assert!(over.contains(" 100% "), "{over}");
        assert!(over.contains("100 B / 100 B"), "{over}");
        // Unknown total and zero total: byte counter only.
        for total in [None, Some(0)] {
            let u = format_progress(5_000_000, total, 1.0, 80);
            assert!(u.contains(&"-".repeat(BAR_WIDTH)), "{u}");
            assert!(u.contains("4.8 MB"), "{u}");
            assert!(!u.contains('%'), "{u}");
            assert!(!u.contains("ETA"), "{u}");
            assert!(u.contains("/s"), "{u}");
        }
        // Zero elapsed does not divide by zero.
        let z = format_progress(10, Some(100), 0.0, 80);
        assert!(z.contains("0 B/s"), "{z}");
    }

    #[test]
    fn progress_truncates_to_width() {
        let p = format_progress(5_000_000, Some(16_000_000), 1.0, 30);
        assert!(p.chars().count() <= 30);
    }

    #[test]
    fn yes_no_parsing() {
        assert!(parse_yes_no("y"));
        assert!(parse_yes_no("Y\n"));
        assert!(parse_yes_no(" yes "));
        assert!(!parse_yes_no(""));
        assert!(!parse_yes_no("n"));
        assert!(!parse_yes_no("no"));
        assert!(!parse_yes_no("yep"));
        assert!(!parse_yes_no("yes please"));
        let (mut ui, buf) = plain();
        let mut input = Cursor::new(b"y\n");
        assert!(ui.confirm("Proceed? [y/N] ", &mut input));
        assert_eq!(buf.contents(), "Proceed? [y/N] ");
        let mut input = Cursor::new(b"\n");
        assert!(!ui.confirm("Proceed? [y/N] ", &mut input));
        let mut input = Cursor::new(b"");
        assert!(!ui.confirm("Proceed? [y/N] ", &mut input));
    }

    #[test]
    fn update_line_plain_and_tty() {
        let (mut ui, buf) = plain();
        ui.update_line("[1/2] RikkaApps/Shizuku", 10, "v13.6.0", false, false);
        ui.update_line("[2/2] owner/repo", 19, "FAILED (boom)", true, false);
        let out = buf.contents();
        assert_eq!(
            out,
            "[1/2] RikkaApps/Shizuku .......... v13.6.0\n[2/2] owner/repo ................... FAILED (boom)\n"
        );
        let opts = UiOpts {
            tty: true,
            color: true,
            ..UiOpts::plain()
        };
        let (mut ui, buf) = Ui::for_test(opts);
        ui.update_line("[1/2] a/b", 4, "v1", false, false);
        ui.update_line("[2/2] a/b", 4, "FAILED (x)", true, false);
        ui.update_line("[3/3] a/b", 4, "v2 (not modified)", false, true);
        let out = buf.contents();
        assert!(out.contains("\x1b[31mFAILED (x)\x1b[0m"));
        assert!(out.contains("\x1b[2mv2 (not modified)\x1b[0m"));
    }

    #[test]
    fn table_alignment_and_status_colors() {
        let rows = vec![
            vec![
                Cell::new("shizuku"),
                Cell::new("moe.shizuku.privileged.api"),
                Cell::new("1086"),
                Cell::new("v13.6.0"),
                Cell::styled("current", Style::Green),
            ],
            vec![
                Cell::new("metrolist"),
                Cell::new("com.metrolist.music"),
                Cell::new("156"),
                Cell::new("v14.2.1"),
                Cell::styled("upgrade", Style::Cyan),
            ],
        ];
        let plain_lines = render_table(
            &["APP", "PACKAGE", "INSTALLED", "AVAILABLE", "STATUS"],
            &rows,
            false,
        );
        assert_eq!(
            plain_lines[0],
            "APP        PACKAGE                     INSTALLED  AVAILABLE  STATUS"
        );
        assert_eq!(
            plain_lines[1],
            "shizuku    moe.shizuku.privileged.api  1086       v13.6.0    current"
        );
        assert_eq!(
            plain_lines[2],
            "metrolist  com.metrolist.music         156        v14.2.1    upgrade"
        );
        let color_lines = render_table(
            &["APP", "PACKAGE", "INSTALLED", "AVAILABLE", "STATUS"],
            &rows,
            true,
        );
        assert!(color_lines[0].starts_with("\x1b[1mAPP"));
        assert!(color_lines[1].contains("\x1b[32mcurrent\x1b[0m"));
        assert!(color_lines[2].contains("\x1b[36mupgrade\x1b[0m"));
    }

    #[test]
    fn spinner_and_progress_do_not_write_logs() {
        // UI never touches files; verify no panic and expected plain sequence.
        let (mut ui, buf) = plain();
        ui.step_start("Verifying installed");
        ui.spin_tick();
        ui.step_finish(false, "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]");
        let out = buf.contents();
        assert_eq!(
            out,
            "Verifying installed\n  ✗ Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE]\n"
        );
    }
}
