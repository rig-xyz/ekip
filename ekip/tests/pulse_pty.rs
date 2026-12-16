//! Pulse in the terminal UI, end to end: the real `ekip up` runs in a real pseudo-terminal, in a
//! disposable project with its own HOME and state folder, on the stand-in harness `fake-acp`.
//! What it draws is read through a small VT screen model, as a grid of cells, and each test
//! leaves a text dump of the screens it checked under the build's temporary folder.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// A tiny VT screen: cursor moves, clears, the alternate screen, UTF-8 cells. SGR is ignored.

#[derive(Clone)]
struct Screen {
    cols: usize,
    rows: usize,
    grid: Vec<Vec<char>>,
    saved_main: Option<Vec<Vec<char>>>,
    row: usize,
    col: usize,
    saved_cursor: (usize, usize),
    cursor_visible: bool,
    alt: bool,
    entered_alt: bool,
    left_alt: bool,
    state: Parse,
    params: String,
    utf8: Vec<u8>,
    /// What the terminal answers to the program: the cursor position, asked for by `CSI 6n`
    replies: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum Parse {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
    /// ESC followed by a charset designator such as `(`: one more byte to skip
    Skip,
}

fn wide(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F | 0x1F900..=0x1FAFF | 0x20000..=0x3FFFD)
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Screen {
        Screen {
            cols,
            rows,
            grid: vec![vec![' '; cols]; rows],
            saved_main: None,
            row: 0,
            col: 0,
            saved_cursor: (0, 0),
            cursor_visible: true,
            alt: false,
            entered_alt: false,
            left_alt: false,
            state: Parse::Ground,
            params: String::new(),
            utf8: Vec::new(),
            replies: Vec::new(),
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        for line in &mut self.grid {
            line.resize(cols, ' ');
        }
        self.grid.resize(rows, vec![' '; cols]);
        (self.cols, self.rows) = (cols, rows);
        self.row = self.row.min(rows - 1);
        self.col = self.col.min(cols - 1);
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
    }

    fn byte(&mut self, b: u8) {
        match self.state {
            Parse::Ground => self.ground(b),
            Parse::Esc => {
                self.state = Parse::Ground;
                match b {
                    b'[' => {
                        self.params.clear();
                        self.state = Parse::Csi;
                    }
                    b']' => self.state = Parse::Osc,
                    b'(' | b')' | b'*' | b'+' | b'#' => self.state = Parse::Skip,
                    b'7' => self.saved_cursor = (self.row, self.col),
                    b'8' => (self.row, self.col) = self.saved_cursor,
                    b'M' => self.row = self.row.saturating_sub(1),
                    b'c' => self.clear_all(),
                    _ => {}
                }
            }
            Parse::Skip => self.state = Parse::Ground,
            Parse::Csi => {
                if (0x40..=0x7e).contains(&b) {
                    self.state = Parse::Ground;
                    let params = std::mem::take(&mut self.params);
                    self.csi(&params, b as char);
                } else {
                    self.params.push(b as char);
                }
            }
            Parse::Osc => match b {
                0x07 => self.state = Parse::Ground,
                0x1b => self.state = Parse::OscEsc,
                _ => {}
            },
            Parse::OscEsc => self.state = if b == b'\\' { Parse::Ground } else { Parse::Osc },
        }
    }

    fn ground(&mut self, b: u8) {
        match b {
            0x1b => {
                self.utf8.clear();
                self.state = Parse::Esc;
            }
            b'\r' => self.col = 0,
            b'\n' | 0x0b | 0x0c => self.line_feed(),
            0x08 => self.col = self.col.saturating_sub(1),
            b'\t' => self.col = ((self.col / 8 + 1) * 8).min(self.cols - 1),
            0x00..=0x1f | 0x7f => {}
            _ => {
                self.utf8.push(b);
                match std::str::from_utf8(&self.utf8) {
                    Ok(s) => {
                        let c = s.chars().next().unwrap();
                        self.utf8.clear();
                        self.put(c);
                    }
                    Err(e) if e.error_len().is_some() || self.utf8.len() >= 4 => {
                        self.utf8.clear();
                        self.put('\u{fffd}');
                    }
                    Err(_) => {}
                }
            }
        }
    }

    fn line_feed(&mut self) {
        if self.row + 1 >= self.rows {
            self.grid.remove(0);
            self.grid.push(vec![' '; self.cols]);
        } else {
            self.row += 1;
        }
    }

    fn put(&mut self, c: char) {
        if self.col >= self.cols {
            self.col = 0;
            self.line_feed();
        }
        self.grid[self.row][self.col] = c;
        self.col += 1;
        if wide(c) && self.col < self.cols {
            self.grid[self.row][self.col] = ' ';
            self.col += 1;
        }
    }

    fn clear_all(&mut self) {
        for line in &mut self.grid {
            line.iter_mut().for_each(|c| *c = ' ');
        }
    }

    fn csi(&mut self, params: &str, fin: char) {
        let private = params.starts_with('?');
        let nums: Vec<usize> = params.trim_start_matches(['?', '>', '<', '=']).split(';').map(|p| p.parse().unwrap_or(0)).collect();
        let n = |i: usize, default: usize| nums.get(i).copied().filter(|&v| v != 0).unwrap_or(default);
        match fin {
            'H' | 'f' => {
                self.row = (n(0, 1) - 1).min(self.rows - 1);
                self.col = (n(1, 1) - 1).min(self.cols - 1);
            }
            'A' => self.row = self.row.saturating_sub(n(0, 1)),
            'B' => self.row = (self.row + n(0, 1)).min(self.rows - 1),
            'C' => self.col = (self.col + n(0, 1)).min(self.cols - 1),
            'D' => self.col = self.col.saturating_sub(n(0, 1)),
            'E' => (self.row, self.col) = ((self.row + n(0, 1)).min(self.rows - 1), 0),
            'F' => (self.row, self.col) = (self.row.saturating_sub(n(0, 1)), 0),
            'G' => self.col = (n(0, 1) - 1).min(self.cols - 1),
            'd' => self.row = (n(0, 1) - 1).min(self.rows - 1),
            'K' => {
                let (row, col) = (self.row, self.col.min(self.cols));
                let line = &mut self.grid[row];
                let range = match nums.first().copied().unwrap_or(0) {
                    0 => col..line.len(),
                    1 => 0..(col + 1).min(line.len()),
                    _ => 0..line.len(),
                };
                line[range].iter_mut().for_each(|c| *c = ' ');
            }
            'J' => match nums.first().copied().unwrap_or(0) {
                0 => {
                    self.csi("0", 'K');
                    for line in self.grid.iter_mut().skip(self.row + 1) {
                        line.iter_mut().for_each(|c| *c = ' ');
                    }
                }
                1 => {
                    self.csi("1", 'K');
                    for line in self.grid.iter_mut().take(self.row) {
                        line.iter_mut().for_each(|c| *c = ' ');
                    }
                }
                _ => self.clear_all(),
            },
            'n' if !private && nums.first() == Some(&6) => self.replies.extend(format!("\x1b[{};{}R", self.row + 1, self.col + 1).into_bytes()),
            'c' if !private && !params.starts_with('>') => self.replies.extend(b"\x1b[?62c"),
            's' if !private => self.saved_cursor = (self.row, self.col),
            'u' if !private => (self.row, self.col) = self.saved_cursor,
            'h' | 'l' if private => {
                let on = fin == 'h';
                for mode in &nums {
                    match mode {
                        25 => self.cursor_visible = on,
                        1049 | 1047 | 47 => self.alt_screen(on),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn alt_screen(&mut self, on: bool) {
        if on && !self.alt {
            self.entered_alt = true;
            self.saved_cursor = (self.row, self.col);
            self.saved_main = Some(std::mem::replace(&mut self.grid, vec![vec![' '; self.cols]; self.rows]));
            self.alt = true;
        } else if !on && self.alt {
            self.left_alt = true;
            let mut main = self.saved_main.take().unwrap_or_default();
            for line in &mut main {
                line.resize(self.cols, ' ');
            }
            main.resize(self.rows, vec![' '; self.cols]);
            self.grid = main;
            (self.row, self.col) = self.saved_cursor;
            self.alt = false;
        }
    }

    fn line(&self, row: usize) -> String {
        self.grid.get(row).map(|l| l.iter().collect::<String>().trim_end().to_string()).unwrap_or_default()
    }

    fn text(&self) -> String {
        (0..self.rows).map(|r| self.line(r)).collect::<Vec<_>>().join("\n")
    }

    fn contains(&self, needle: &str) -> bool {
        (0..self.rows).any(|r| self.line(r).contains(needle))
    }

    /// The grid as text, framed, with the cursor and the size: for a person to look at.
    fn dump(&self, title: &str) -> String {
        let mut out = format!("== {title} ({}x{}, cursor {},{} {}, alt {})\n", self.cols, self.rows, self.row, self.col, if self.cursor_visible { "shown" } else { "hidden" }, self.alt);
        out += &format!("+{}+\n", "-".repeat(self.cols));
        for line in &self.grid {
            out += &format!("|{}|\n", line.iter().collect::<String>());
        }
        out += &format!("+{}+\n\n", "-".repeat(self.cols));
        out
    }
}

#[test]
fn the_screen_model_reads_moves_clears_the_alternate_screen_and_wide_cells() {
    let mut s = Screen::new(10, 3);
    s.feed(b"hello\r\nworld");
    s.feed("\u{1b}[?1049h\u{1b}[2;3Hab\u{1b}[1mé\u{1b}[0m界x".as_bytes());
    assert_eq!(s.line(1), "  abé界 x");
    s.feed(b"\x1b[2;4H\x1b[K");
    assert_eq!(s.line(1), "  a");
    s.feed(b"\x1b]0;title\x07\x1b[1;1Htop\x1b[2J");
    assert_eq!(s.text().trim(), "");
    s.feed(b"\x1b[?1049l");
    assert!(s.entered_alt && s.left_alt && !s.alt);
    assert_eq!((s.line(0), s.line(1)), ("hello".to_string(), "world".to_string()));
}

// ---------------------------------------------------------------------------------------------
// A disposable project, and `ekip up` in a pseudo-terminal.

struct Bench {
    base: PathBuf,
    dir: PathBuf,
    state: PathBuf,
    home: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("pulse-pty-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, state, home) = (base.join("project"), base.join("state"), base.join("home"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(dir.join("README.md"), "# A disposable project\n").unwrap();
        Bench { base, dir, state, home }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekip"));
        command.args(args).current_dir(&self.dir).env("EKIP_STATE", &self.state).env("HOME", &self.home).env_remove("EKIP_TOOLS").env_remove("EKIP_PLAIN_TUI");
        command
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {said}");
        said
    }
    fn status(&self, key: &str) -> String {
        self.ok(&["status"]).lines().find_map(|l| l.strip_prefix(&format!("{key}: ")).map(String::from)).unwrap_or_default()
    }
    /// Where a test's screens are written for a person to look at.
    fn evidence(&self, name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pulse-pty-screens");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{name}.txt"))
    }
}

struct Tty {
    master: OwnedFd,
    child: Child,
    screen: Arc<Mutex<Screen>>,
    raw: Arc<Mutex<Vec<u8>>>,
    evidence: PathBuf,
    shots: String,
}

fn winsize(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 }
}

impl Tty {
    /// `ekip up` with these arguments, in a terminal of this size.
    fn up(b: &Bench, name: &str, args: &[&str], cols: u16, rows: u16) -> Tty {
        let (mut master, mut slave) = (0, 0);
        let mut size = winsize(cols, rows);
        // SAFETY: `openpty` is given two integers to write and a size to read; no name buffer.
        assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) }, 0);
        // SAFETY: both descriptors were just opened and are owned here alone.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let mut all = vec!["up", "--sealed", "--window", "50", "--jitter", "10", "--timer-floor", "0", "--rest", "0"];
        all.extend(args);
        let mut command = b.command(&all);
        command.env("TERM", "xterm-256color").stdin(Stdio::from(slave.try_clone().unwrap())).stdout(Stdio::from(slave.try_clone().unwrap())).stderr(Stdio::from(slave));
        // SAFETY: between fork and exec only async-signal-safe calls: a new session, and the
        // terminal on standard input made its controlling terminal.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let screen = Arc::new(Mutex::new(Screen::new(cols as usize, rows as usize)));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let mut reader = std::fs::File::from(master.try_clone().unwrap());
        let (s, r) = (screen.clone(), raw.clone());
        let mut answer = std::fs::File::from(master.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                r.lock().unwrap().extend_from_slice(&buf[..n]);
                let replies = {
                    let mut screen = s.lock().unwrap();
                    screen.feed(&buf[..n]);
                    std::mem::take(&mut screen.replies)
                };
                if !replies.is_empty() {
                    let _ = answer.write_all(&replies);
                }
            }
        });
        Tty { master, child, screen, raw, evidence: b.evidence(name), shots: String::new() }
    }

    fn send(&self, bytes: &[u8]) {
        let mut f = std::fs::File::from(self.master.try_clone().unwrap());
        f.write_all(bytes).unwrap();
        f.flush().unwrap();
    }
    /// Keys one at a time, as a person types, so none is read as part of an escape sequence.
    fn typed(&self, text: &str) {
        for c in text.chars() {
            self.send(c.to_string().as_bytes());
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    fn ctrl(&self, letter: u8) {
        self.send(&[letter & 0x1f]);
        std::thread::sleep(Duration::from_millis(60));
    }
    /// Esc alone: a pause after it, so it is not taken as the start of a sequence.
    fn esc(&self) {
        self.send(b"\x1b");
        std::thread::sleep(Duration::from_millis(150));
    }
    fn paste(&self, text: &str) {
        self.send(format!("\x1b[200~{text}\x1b[201~").as_bytes());
        std::thread::sleep(Duration::from_millis(60));
    }
    fn click(&self, col: u16, row: u16) {
        self.send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m\x1b[<64;{col};{row}M").as_bytes());
        std::thread::sleep(Duration::from_millis(60));
    }
    fn resize(&self, cols: u16, rows: u16) {
        let size = winsize(cols, rows);
        // SAFETY: the master is open, and the size is a valid `winsize`.
        assert_eq!(unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) }, 0);
        self.screen.lock().unwrap().resize(cols as usize, rows as usize);
        // SAFETY: the child's pid, which has not been waited on yet.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGWINCH) };
    }

    fn screen(&self) -> Screen {
        self.screen.lock().unwrap().clone()
    }
    fn alive(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
    fn shot(&mut self, title: &str) -> Screen {
        let s = self.screen();
        self.shots += &s.dump(title);
        std::fs::write(&self.evidence, &self.shots).unwrap();
        s
    }
    /// Wait until the screen shows what `done` looks for; on a timeout, fail with the screen.
    fn until(&mut self, what: &str, done: impl Fn(&Screen) -> bool) -> Screen {
        let started = Instant::now();
        loop {
            let s = self.screen();
            if done(&s) {
                return s;
            }
            if started.elapsed() > Duration::from_secs(30) || !self.alive() {
                let s = self.shot(&format!("timed out: {what}"));
                panic!("timed out waiting for {what} (process alive: {}); screen:\n{}", self.alive(), s.text());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    /// Let what was sent be drawn: the screen unchanged for a little while.
    fn settle(&self) -> Screen {
        let mut last = self.screen().text();
        let started = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let now = self.screen().text();
            if now == last || started.elapsed() > Duration::from_secs(3) {
                return self.screen();
            }
            last = now;
        }
    }
    /// The pids under the child, as `ps` sees them now.
    fn descendants(&self) -> Vec<i32> {
        let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output() else {
            // Never panic twice in Drop if the host disallows process inspection.
            assert!(std::thread::panicking(), "the PTY checks require access to ps");
            return Vec::new();
        };
        let pairs: Vec<(i32, i32)> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace().map(|n| n.parse::<i32>());
                Some((it.next()?.ok()?, it.next()?.ok()?))
            })
            .collect();
        let mut found = vec![self.child.id() as i32];
        let mut i = 0;
        while i < found.len() {
            let parent = found[i];
            found.extend(pairs.iter().filter(|(_, pp)| *pp == parent).map(|(p, _)| *p));
            i += 1;
        }
        found.remove(0);
        found
    }
    /// Wait for the child to end by itself, and say how.
    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "it did not end; screen:\n{}", self.screen().text());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        let pids = self.descendants();
        if self.child.try_wait().ok().flatten().is_none() {
            // SAFETY: the child leads its own session and process group; nothing else is in it.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        for pid in pids {
            // SAFETY: a pid found under the child a moment ago.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// A process is still there and not a zombie.
fn running(pid: i32) -> bool {
    let out = Command::new("ps").args(["-p", &pid.to_string(), "-o", "stat="]).output().unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// Pulse's navigation row: " ekip  Pulse   1 Agents   2 Topology   3 Events", or at under 50
/// columns only the numbers.
fn in_pulse(s: &Screen) -> bool {
    let top = s.line(0);
    let names = top.contains("1 Agents") && top.contains("2 Topology") && top.contains("3 Events");
    let numbers = s.cols < 50 && top.contains(" 1 ") && top.contains(" 2 ") && top.contains(" 3 ");
    top.contains("Pulse") && (names || numbers)
}

/// The top level of Pulse: the navigation row, and the bottom row offering the way back.
fn at_pulse_top(s: &Screen) -> bool {
    in_pulse(s) && s.line(s.rows - 1).trim_start().starts_with("Esc Chat")
}

/// Which destination the body shows, by what only that destination draws.
fn destination(s: &Screen) -> &'static str {
    let t = s.text();
    match (t.contains(" STATE "), t.contains("Linked agents"), t.contains("WRITER")) {
        (true, false, false) => "Agents",
        (false, true, false) => "Topology",
        (false, false, true) => "Events",
        _ => "unclear",
    }
}

/// The chat screen: no Pulse navigation on the top row, and the composer showing `draft`.
fn in_chat_with(s: &Screen, draft: &str) -> bool {
    !in_pulse(s) && s.contains(draft)
}

/// A swarm with one agent on `fake-acp` running `script`, started in a terminal of this size.
fn started(b: &Bench, name: &str, script: &str, cols: u16, rows: u16) -> Tty {
    let fake = env!("CARGO_BIN_EXE_fake-acp");
    let mut tty = Tty::up(b, name, &["--as", "ada", "--acp", "--", fake, script], cols, rows);
    tty.until("the alternate screen and a first frame", |s| s.alt && s.text().trim().len() > 20);
    tty.settle();
    tty
}

/// Ctrl+C, and what a clean exit is: status 0, the alternate screen left, nothing left running.
fn quits_cleanly(tty: &mut Tty) {
    let under = tty.descendants();
    tty.ctrl(b'c');
    let status = tty.wait_exit();
    std::thread::sleep(Duration::from_millis(300));
    tty.shot("after Ctrl+C");
    assert_eq!(status.code(), Some(0), "exit status: {status:?}");
    let raw = tty.raw.lock().unwrap().clone();
    assert!(raw.windows(8).any(|w| w == b"\x1b[?1049l"), "the alternate screen was never left");
    assert!(tty.screen().left_alt && !tty.screen().alt);
    let left: Vec<i32> = under.into_iter().filter(|&pid| running(pid)).collect();
    assert!(left.is_empty(), "processes left running after exit: {left:?}");
}

/// What the person wrote in `main`, from the log after the node has stopped.
fn main_log(b: &Bench) -> String {
    b.ok(&["query", "--in", "main", "--as", "ada"])
}

// ---------------------------------------------------------------------------------------------

#[test]
fn ctrl_c_quits_cleanly_while_an_agent_is_busy_and_leaves_nothing_running() {
    let b = Bench::new("quit");
    let mut tty = started(&b, "quit", "hang", 130, 41);
    let started_at = Instant::now();
    while b.status("sessions open") != "1" {
        assert!(started_at.elapsed() < Duration::from_secs(30), "the agent's session never opened");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!tty.descendants().is_empty(), "the busy agent should run under the node");
    tty.typed("a draft never sent");
    tty.until("the draft in the composer", |s| s.contains("a draft never sent"));
    tty.shot("chat with a draft, agent busy");
    quits_cleanly(&mut tty);
    assert!(!main_log(&b).contains("a draft never sent"));
    let _ = std::fs::remove_dir_all(&b.base);
}

#[test]
fn a_draft_survives_a_trip_to_pulse_and_nothing_typed_there_reaches_chat() {
    let b = Bench::new("draft");
    let mut tty = started(&b, "draft", "explorer", 130, 41);
    let draft = "half a thought";
    tty.typed(draft);
    tty.until("the draft in the composer", |s| s.contains(draft));
    let before = tty.settle();
    tty.shot("chat with a draft");
    let cursor = (before.row, before.col, before.cursor_visible);
    assert!(!in_pulse(&before), "chat is the default screen:\n{}", before.text());
    assert!(before.line(1).contains("Ctrl-L Pulse"), "chat's header names the way to Pulse:\n{}", before.text());

    tty.ctrl(b'l');
    let pulse = tty.until("Pulse after Ctrl+L", at_pulse_top);
    tty.shot("Pulse");
    assert_eq!(destination(&pulse), "Agents", "Agents comes first:\n{}", pulse.text());
    assert!(!pulse.contains(draft), "the composer is not drawn in Pulse:\n{}", pulse.text());
    // what a person might type, paste or click in Pulse: none of it is the composer's
    tty.typed("zqxv");
    tty.send(b"\x7f");
    tty.paste("PASTED-IN-PULSE");
    tty.send(b"\r");
    tty.click(20, 10);
    let after = tty.settle();
    tty.shot("Pulse after keys, paste, Enter, mouse");
    assert!(in_pulse(&after), "still in Pulse:\n{}", after.text());

    tty.ctrl(b'l');
    tty.until("chat again after Ctrl+L", |s| in_chat_with(s, draft));
    let back = tty.settle();
    tty.shot("chat again");
    assert!(!back.contains("zqxv") && !back.contains("PASTED-IN-PULSE"), "nothing typed in Pulse reached the composer:\n{}", back.text());
    assert_eq!((back.row, back.col, back.cursor_visible), cursor, "the cursor is where it was");

    // and Esc at the top of Pulse comes back too
    tty.ctrl(b'l');
    tty.until("Pulse", at_pulse_top);
    tty.esc();
    tty.until("chat after Esc", |s| in_chat_with(s, draft));

    quits_cleanly(&mut tty);
    let log = main_log(&b);
    for never in [draft, "zqxv", "PASTED-IN-PULSE"] {
        assert!(!log.contains(never), "{never:?} was emitted in main:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&b.base);
}

#[test]
fn pulse_switches_destinations_while_an_agent_is_busy() {
    let b = Bench::new("busy");
    let mut tty = started(&b, "busy", "hang", 130, 41);
    let started_at = Instant::now();
    while b.status("sessions open") != "1" {
        assert!(started_at.elapsed() < Duration::from_secs(30), "the agent's session never opened");
        std::thread::sleep(Duration::from_millis(100));
    }
    tty.ctrl(b'l');
    tty.until("Pulse", at_pulse_top);
    let agents = tty.until("the busy agent on Agents", |s| destination(s) == "Agents" && s.contains("running"));
    tty.shot("Pulse: Agents, the agent running");
    assert!(agents.contains("orchestrator"), "the agent is listed:\n{}", agents.text());
    let steps = [
        ("2", "2", "Topology"),
        ("3", "3", "Events"),
        ("1", "1", "Agents"),
        ("Tab", "\t", "Topology"),
        ("Tab", "\t", "Events"),
        ("Tab", "\t", "Agents"),
        ("BackTab", "\x1b[Z", "Events"),
        ("BackTab", "\x1b[Z", "Topology"),
    ];
    for (key, bytes, want) in steps {
        tty.send(bytes.as_bytes());
        let s = tty.until(&format!("{want} after {key}"), |s| destination(s) == want);
        tty.shot(&format!("Pulse: {want} after {key}"));
        assert!(tty.alive(), "it ended on {key}");
        assert!(at_pulse_top(&s), "the navigation row and the exit stay on {want}:\n{}", s.text());
    }

    // Esc goes one surface back: from details to the top of Pulse, then to chat
    tty.send(b"1");
    tty.until("Agents", |s| destination(s) == "Agents");
    tty.send(b"\r");
    let details = tty.until("details", |s| in_pulse(s) && s.line(s.rows - 1).trim_start().starts_with("Esc Back"));
    tty.shot("Pulse: Agents, details open");
    assert!(details.contains("Sessions"), "details of the agent:\n{}", details.text());
    tty.esc();
    tty.until("the top of Pulse after Esc from details", at_pulse_top);
    tty.send(b"?");
    let help = tty.settle();
    tty.shot("Pulse: help");
    assert!(!at_pulse_top(&help), "? opens help:\n{}", help.text());
    tty.esc();
    tty.until("the top of Pulse after Esc from help", at_pulse_top);
    tty.esc();
    tty.until("chat", |s| !in_pulse(s) && s.contains("Message #main"));
    quits_cleanly(&mut tty);
    let _ = std::fs::remove_dir_all(&b.base);
}

#[test]
fn pulse_survives_resizes_down_to_a_tiny_terminal_and_keeps_its_exit() {
    let b = Bench::new("resize");
    let mut tty = started(&b, "resize", "hang", 189, 54);
    let draft = "kept";
    tty.typed(draft);
    tty.until("the draft", |s| s.contains(draft));
    tty.ctrl(b'l');
    tty.until("Pulse", in_pulse);
    for (cols, rows) in [(189u16, 54u16), (130, 41), (80, 24), (40, 12), (130, 41)] {
        tty.resize(cols, rows);
        std::thread::sleep(Duration::from_millis(300));
        let s = tty.settle();
        tty.shot(&format!("Pulse at {cols}x{rows}"));
        assert!(tty.alive(), "it ended at {cols}x{rows}");
        assert!(at_pulse_top(&s), "the navigation row and the exit at {cols}x{rows}:\n{}", s.text());
        if cols < 50 {
            assert!(!s.line(0).contains("Topology"), "only the numbers under 50 columns:\n{}", s.text());
        }
    }
    // the way out still works at a small size
    tty.resize(40, 12);
    tty.settle();
    tty.esc();
    let chat = tty.until("chat at 40x12", |s| !in_pulse(s) && s.contains("Message #main"));
    tty.shot("chat at 40x12 after Esc");
    assert!(chat.text().contains("^L Pulse"), "the narrow chat header names the way to Pulse:\n{}", chat.text());

    // below 40x8 Pulse says it needs room, and both ways out still work
    tty.resize(30, 6);
    std::thread::sleep(Duration::from_millis(300));
    tty.settle();
    tty.ctrl(b'l');
    let tiny = tty.until("Pulse at 30x6", |s| s.text().contains("larger"));
    tty.shot("Pulse at 30x6");
    assert!(tty.alive(), "it ended at 30x6:\n{}", tiny.text());
    tty.esc();
    tty.until("chat after Esc at 30x6", |s| !s.text().contains("larger"));
    tty.shot("chat at 30x6 after Esc");
    tty.ctrl(b'l');
    tty.until("Pulse at 30x6 again", |s| s.text().contains("larger"));
    tty.ctrl(b'l');
    tty.until("chat after Ctrl+L at 30x6", |s| !s.text().contains("larger"));
    tty.shot("chat at 30x6 after Ctrl+L");
    tty.resize(130, 41);
    tty.until("the draft again", |s| in_chat_with(s, draft));
    quits_cleanly(&mut tty);
    let _ = std::fs::remove_dir_all(&b.base);
}
