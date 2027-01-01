//! Single-key controls for interactive text sessions. Leave ISIG enabled so
//! Ctrl+C follows the same cancellation path as an external SIGINT.
use dfl::cancel;
use dfl::error::{Error, Result};
use dfl::report::OutputFormat;
use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, PartialEq)]
pub enum Key {
    Enter,
    Esc,
    BackTab,
    Up,
    Down,
    Left,
    Right,
    Backspace,
    Char(char),
    Exit,
    Other,
}

impl Key {
    // Translate Russian key positions only in command mode, never in text fields.
    pub fn shortcut(self) -> Self {
        let Self::Char(ch) = self else { return self };
        Self::Char(match ch {
            'й' | 'Й' => 'q',
            'у' | 'У' => 'e',
            'к' | 'К' => 'r',
            'г' | 'Г' => 'u',
            'з' | 'З' => 'p',
            'щ' | 'Щ' => 'o',
            'х' | 'Х' | '{' => '[',
            'ъ' | 'Ъ' | '}' => ']',
            'ф' | 'Ф' => 'a',
            'в' | 'В' => 'd',
            'а' | 'А' => 'f',
            'о' | 'О' => 'j',
            'л' | 'Л' => 'k',
            'д' | 'Д' => 'l',
            'е' | 'Е' => 't',
            'ч' | 'Ч' => 'x',
            'с' | 'С' => 'c',
            'м' | 'М' => 'v',
            '.' | ',' | 'ё' | 'Ё' | '?' => '/',
            _ => ch.to_ascii_lowercase(),
        })
    }
}

#[test]
fn russian_shortcuts_preserve_control_keys_and_unrelated_text() {
    for (ru, en) in "йукгзщфваолдечсмхъё"
        .chars()
        .zip("qerupoadfjkltxcv[]/".chars())
    {
        for input in [
            ru,
            en,
            ru.to_uppercase().next().unwrap(),
            en.to_ascii_uppercase(),
        ] {
            assert!(Key::Char(input).shortcut() == Key::Char(en), "{input}");
        }
    }
    for (input, expected) in ".,?{}1234я\t\x03\x12\x15"
        .chars()
        .zip("///[]1234я\t\x03\x12\x15".chars())
    {
        assert!(
            Key::Char(input).shortcut() == Key::Char(expected),
            "{input}"
        );
    }
    assert!(Key::BackTab.shortcut() == Key::BackTab);
}

#[test]
fn text_editing_keeps_command_characters_until_ctrl_u() {
    let input = "qQйЙкКrRсСcCгГuUфФаА,.ёЁ/?";
    let mut value = String::new();
    let mut cursor = 0;
    for ch in input.chars().chain(['\x12']) {
        edit_line(&mut value, &mut cursor, &Key::Char(ch));
    }
    assert_eq!(value, input);
    edit_line(&mut value, &mut cursor, &Key::Char('\x15'));
    assert!(value.is_empty());
    assert_eq!(cursor, 0);
}

/// Edit one field, keeping the byte cursor on a UTF-8 character boundary.
pub fn edit_line(value: &mut String, cursor: &mut usize, key: &Key) {
    match key {
        Key::Left | Key::Backspace if *cursor > 0 => {
            *cursor = value[..*cursor].char_indices().next_back().unwrap().0;
            if *key == Key::Backspace {
                value.remove(*cursor);
            }
        }
        Key::Right if *cursor < value.len() => {
            *cursor += value[*cursor..].chars().next().unwrap().len_utf8();
        }
        Key::Char('\u{15}') => {
            value.clear();
            *cursor = 0;
        }
        Key::Char(ch) if !ch.is_control() => {
            value.insert(*cursor, *ch);
            *cursor += ch.len_utf8();
        }
        _ => {}
    }
}

pub(super) fn printable(ch: char) -> char {
    if ch.is_control() {
        '�'
    } else {
        ch
    }
}

/// Keep the insertion point at the given byte offset visible within the row.
pub fn input_line(value: &str, cursor: usize, width: usize) -> String {
    use crate::tui::console::char_width;
    if width == 0 {
        return String::new();
    }
    let (left, right) = value.split_at(cursor);
    let mut room = width - 1;
    let mut before = Vec::new();
    for ch in left.chars().rev().map(printable) {
        let n = char_width(ch);
        if n > room {
            break;
        }
        room -= n;
        before.push(ch);
    }
    let mut line: String = before.into_iter().rev().collect();
    line.push('│');
    for ch in right.chars().map(printable) {
        let n = char_width(ch);
        if n > room {
            break;
        }
        room -= n;
        line.push(ch);
    }
    line
}

#[test]
fn input_viewport_reserves_the_cursor_and_masks_controls() {
    let mut value = String::from("a界\n");
    let mut cursor = value.len();
    edit_line(&mut value, &mut cursor, &Key::Left);
    edit_line(&mut value, &mut cursor, &Key::Char('\x1b'));
    assert_eq!(cursor, "a界".len());
    assert_eq!(value, "a界\n");
    assert_eq!(input_line(&value, cursor, 0), "");
    assert_eq!(input_line(&value, cursor, 1), "│");
    assert_eq!(input_line(&value, cursor, 2), "│�");
    assert_eq!(input_line(&value, cursor, 3), "界│");
}

// A viewport follows the last page until the reader scrolls up.
#[derive(Default)]
pub struct Tail {
    top: Option<usize>,
    end: usize,
}

impl Tail {
    pub fn show(&mut self, end: usize, rows: usize) {
        self.top = Some(end.saturating_sub(rows));
    }

    pub fn up(&mut self) {
        let top = self.top.unwrap_or(self.end);
        if top > 0 {
            self.top = Some(top - 1);
        }
    }

    pub fn down(&mut self) {
        self.top = self.top.map(|top| top + 1).filter(|&top| top < self.end);
    }

    pub fn start(&mut self, len: usize, rows: usize) -> usize {
        self.end = len.saturating_sub(rows);
        self.top = self.top.filter(|&top| top < self.end);
        self.top.unwrap_or(self.end)
    }
}

// Batch changed rows so that navigation never exposes a blank intermediate screen.
#[derive(Default)]
pub struct Frame {
    size: (usize, usize),
    previous: Vec<String>,
}
impl Frame {
    pub fn draw(
        &mut self,
        out: &mut dyn io::Write,
        lines: &[String],
        size: (usize, usize),
    ) -> io::Result<()> {
        use std::fmt::Write;
        let (rows, cols) = size;
        let mut batch = String::new();
        let resized = self.size != size;
        self.size = size;
        self.previous.resize_with(rows, String::new);
        for (i, old) in self.previous.iter_mut().enumerate() {
            let line = lines.get(i).map(String::as_str).unwrap_or_default();
            if !resized && old == line {
                continue;
            }
            if batch.is_empty() {
                batch.push_str("\x1b[?2026h\x1b[?25l");
            }
            write!(batch, "\x1b[{};1H{line}", i + 1).unwrap();
            if crate::tui::console::visible_width(line) < cols {
                batch.push_str("\x1b[K");
            }
            old.clear();
            old.push_str(line);
        }
        if batch.is_empty() {
            return Ok(());
        }
        const END_SYNC: &str = "\x1b[?2026l";
        batch.push_str("\x1b[1;1H");
        batch.push_str(END_SYNC);
        if let Err(err) = out.write_all(batch.as_bytes()).and_then(|_| out.flush()) {
            let _ = out.write_all(END_SYNC.as_bytes());
            let _ = out.flush();
            *self = Self::default();
            return Err(err);
        }
        Ok(())
    }
}

#[test]
fn frame_only_updates_changed_rows_and_erases_shortened_lines() {
    let mut frame = Frame::default();
    let mut buf = Vec::new();
    let mut lines = vec!["title".into(), "long".into(), "old".into()];
    frame.draw(&mut buf, &lines, (3, 6)).unwrap();
    assert_eq!(buf, b"\x1b[?2026h\x1b[?25l\x1b[1;1Htitle\x1b[K\x1b[2;1Hlong\x1b[K\x1b[3;1Hold\x1b[K\x1b[1;1H\x1b[?2026l");
    buf.clear();
    frame.draw(&mut buf, &lines, (3, 6)).unwrap();
    assert!(buf.is_empty());
    lines.pop();
    lines[1] = "x".into();
    frame.draw(&mut buf, &lines, (3, 6)).unwrap();
    assert_eq!(
        buf,
        b"\x1b[?2026h\x1b[?25l\x1b[2;1Hx\x1b[K\x1b[3;1H\x1b[K\x1b[1;1H\x1b[?2026l"
    );
    buf.clear();
    frame.draw(&mut buf, &lines, (2, 5)).unwrap();
    assert_eq!(
        buf,
        b"\x1b[?2026h\x1b[?25l\x1b[1;1Htitle\x1b[2;1Hx\x1b[K\x1b[1;1H\x1b[?2026l"
    );
}

#[test]
fn frame_ends_sync_after_partial_write_or_flush_failure() {
    struct FailingWriter {
        partial: bool,
        bytes: Vec<u8>,
        flushes: usize,
    }
    impl io::Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.partial {
                if self.bytes.is_empty() {
                    return self.bytes.write(&buf[..8]);
                }
                self.partial = false;
                return Err(io::Error::new(io::ErrorKind::Other, "write"));
            }
            self.bytes.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Err(io::Error::new(
                io::ErrorKind::Other,
                format!("flush {}", self.flushes),
            ))
        }
    }
    for partial in [true, false] {
        let mut out = FailingWriter {
            partial,
            bytes: Vec::new(),
            flushes: 0,
        };
        let mut frame = Frame::default();
        let err = frame.draw(&mut out, &[], (1, 1)).unwrap_err();
        if partial {
            assert_eq!(err.to_string(), "write");
            assert_eq!(out.bytes, b"\x1b[?2026h\x1b[?2026l");
            assert_eq!(out.flushes, 1);
        } else {
            assert_eq!(err.to_string(), "flush 1");
            assert!(out.bytes.ends_with(b"\x1b[?2026l\x1b[?2026l"));
            assert_eq!(out.flushes, 2);
        }
        let mut retry = Vec::new();
        frame.draw(&mut retry, &[], (1, 1)).unwrap();
        assert!(!retry.is_empty());
    }
}

pub struct Terminal {
    pub stats: dfl::runner::ExitStats,
    saved: tty::Termios,
    pending: Option<u8>,
    _signals: cancel::SignalGuard,
}

fn input_error(err: io::Error) -> Error {
    Error::runtime(format!("terminal input: {err}"), None)
}

impl Terminal {
    pub fn open(output: OutputFormat) -> Result<Option<Self>> {
        if !output.is_text() || !io::stdout().is_terminal() {
            return Ok(None);
        }
        Self::open_keys()
    }

    // The workflow picker uses stderr even when stdout is redirected.
    pub fn open_keys() -> Result<Option<Self>> {
        if !io::stdin().is_terminal()
            || std::env::var_os("TERM").as_deref() == Some("dumb".as_ref())
            || !tty::foreground()
        {
            return Ok(None);
        }
        Ok(Some(Self {
            stats: Default::default(),
            _signals: cancel::install_scoped(),
            saved: tty::enable().map_err(input_error)?,
            pending: None,
        }))
    }

    // Only the monitor reads input during execution. Join it before asking
    // for the next action, even when execution fails or unwinds.
    pub fn watch(
        &mut self,
        mut screen: Option<&mut crate::tui::dashboard::Dashboard>,
        run: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let _keys = super::console::program_status::running_keys();
        let finished = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let monitor = scope.spawn(|| {
                let mut next = std::time::Instant::now();
                while !finished.load(Ordering::Acquire) && !cancel::stopping() {
                    if let Some(view) = screen
                        .as_deref_mut()
                        .filter(|_| std::time::Instant::now() >= next)
                    {
                        view.draw();
                        next = std::time::Instant::now() + std::time::Duration::from_millis(100);
                    }
                    match self.poll_key() {
                        Ok(Key::Exit) => cancel::request_stop(),
                        Err(error) => {
                            cancel::request_stop();
                            return Err(error);
                        }
                        Ok(Key::Other) => {}
                        Ok(key) => {
                            if key == Key::Esc {
                                super::console::program_status::navigation_escape();
                            }
                            next = std::time::Instant::now();
                            if let Some(view) = screen.as_deref_mut() {
                                view.key(&key.shortcut())
                            }
                        }
                    }
                }
                Ok(())
            });
            struct Done<'a>(&'a AtomicBool);
            impl Drop for Done<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let guard = Done(&finished);
            let result = run();
            drop(guard);
            monitor.join().expect("terminal monitor panicked")?;
            result
        })
    }

    pub(super) fn edit_artifact(
        &mut self,
        run: &std::path::Path,
        path: &std::path::Path,
    ) -> Result<()> {
        use dfl::journal::{Journal, JOURNAL_FILE};
        let (journal, _) = Journal::inspect_snapshot(&run.join(JOURNAL_FILE))?;
        let (_lock, current) = journal.lock_for_edit()?;
        if current.pending_gate().is_some() {
            return Err(dfl::Error::runtime(
                "Edit writable artifacts from gate review",
                None,
            ));
        }
        // Keep the run locked until the editor releases the terminal.
        tty::set(&self.saved).map_err(input_error)?;
        let _screen = super::console::external("Artifact editor");
        let result = super::gate::edit(path);
        tty::set_keys(&self.saved).map_err(input_error)?;
        result
    }

    pub fn key(&mut self) -> Result<Key> {
        loop {
            if cancel::stopping() {
                return Ok(Key::Exit);
            }
            let key = self.poll_key()?;
            if key != Key::Other {
                return Ok(key);
            }
        }
    }

    // Poll the viewport between reads, without rebuilding an idle frame.
    pub fn view_key(&mut self, size: (usize, usize)) -> Result<Key> {
        loop {
            if cancel::stopping() {
                return Ok(Key::Exit);
            }
            let key = self.poll_key()?;
            if key != Key::Other
                || crate::tui::console::terminal_size_for_fd(1).unwrap_or((24, 80)) != size
            {
                return Ok(key);
            }
        }
    }

    // A pasted command (for example `exit` followed by a newline) must
    // not both open a destructive dialog and accept it. Wait for idle input
    // before showing the prompt. Never discard an interrupt or disconnect.
    pub fn fresh_prompt(&mut self) -> Result<bool> {
        self.pending = None;
        while !cancel::stopping() {
            match tty::byte().map_err(input_error)? {
                None => return Ok(true),
                Some(3 | 4) => return Ok(false),
                _ => {}
            }
        }
        Ok(false)
    }

    // A background diff may become available without a key or a resize.
    pub fn tick_key(&mut self) -> Result<Key> {
        if cancel::stopping() {
            return Ok(Key::Exit);
        }
        self.poll_key()
    }

    fn poll_key(&mut self) -> Result<Key> {
        let mut byte = || match self.pending.take() {
            Some(b) => Ok(Some(b)),
            None => tty::byte().map_err(input_error),
        };
        let Some(first) = byte()? else {
            return Ok(Key::Other);
        };
        Ok(match first {
            3 => {
                cancel::request_stop();
                Key::Exit
            }
            4 => Key::Exit,
            b'\r' | b'\n' => Key::Enter,
            8 | 127 => Key::Backspace,
            27 => match byte()? {
                None => Key::Esc,
                Some(b'[' | b'O') => match byte()? {
                    Some(b'A') => Key::Up,
                    Some(b'B') => Key::Down,
                    Some(b'C') => Key::Right,
                    Some(b'D') => Key::Left,
                    Some(b'Z') => Key::BackTab,
                    Some(first @ 0x20..=0x3f) => {
                        // Consume unknown CSI keys in full, retaining only enough
                        // parameters for the disambiguated keys we handle.
                        let mut params = [0; 8];
                        params[0] = first;
                        let mut len = 1;
                        loop {
                            match byte()? {
                                Some(b @ 0x20..=0x3f) => {
                                    if len < params.len() {
                                        params[len] = b;
                                        len += 1;
                                    }
                                }
                                Some(b'u') => {
                                    break match &params[..len] {
                                        b"27" | b"27;1" => Key::Esc,
                                        b"99;5" => {
                                            cancel::request_interrupt();
                                            Key::Other
                                        }
                                        b"100;5" => Key::Exit,
                                        b"9;2" => Key::BackTab,
                                        _ => Key::Other,
                                    }
                                }
                                _ => break Key::Other,
                            }
                        }
                    }
                    _ => Key::Other,
                },
                Some(b) => {
                    self.pending = Some(b);
                    Key::Esc
                }
            },
            b if b.is_ascii() => Key::Char(b as char),
            _ => {
                let mut bytes = [first; 4];
                for i in 1..4 {
                    let Some(b) = byte()? else { break };
                    bytes[i] = b;
                    if let Ok(s) = std::str::from_utf8(&bytes[..=i]) {
                        return Ok(Key::Char(s.chars().next().unwrap()));
                    }
                }
                Key::Other
            }
        })
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = tty::set(&self.saved);
    }
}

#[cfg(not(all(
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )
)))]
mod tty {
    use std::io;
    pub struct Termios;
    pub fn foreground() -> bool {
        false
    }
    pub fn enable() -> io::Result<Termios> {
        unreachable!()
    }
    pub fn set_keys(_: &Termios) -> io::Result<()> {
        unreachable!()
    }
    pub fn set(_: &Termios) -> io::Result<()> {
        unreachable!()
    }
    pub fn byte() -> io::Result<Option<u8>> {
        unreachable!()
    }
}

#[cfg(all(
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )
))]
mod tty {
    use std::ffi::{c_int, c_void};
    use std::io;

    // Native termios layouts. There is no portable termios binding in std.
    #[cfg(target_os = "macos")]
    type Flag = u64;
    #[cfg(target_os = "linux")]
    type Flag = u32;
    const LINUX: bool = cfg!(target_os = "linux");
    const ECHO: Flag = 8;
    const ICANON: Flag = if LINUX { 2 } else { 0x100 };
    const VMIN: usize = if LINUX { 6 } else { 16 };
    const VTIME: usize = if LINUX { 5 } else { 17 };
    const POLLIN: i16 = 1;
    const POLLERR: i16 = 8;
    const POLLHUP: i16 = 16;
    const POLLNVAL: i16 = 32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Termios {
        input: Flag,
        output: Flag,
        control: Flag,
        local: Flag,
        #[cfg(target_os = "linux")]
        line: u8,
        cc: [u8; if LINUX { 32 } else { 20 }],
        input_speed: Flag,
        output_speed: Flag,
    }
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        returned: i16,
    }
    #[test]
    fn native_layout_matches_headers() {
        use std::mem::{size_of, zeroed};
        let t: Termios = unsafe { zeroed() };
        let base = &t as *const _ as usize;
        let layout = (
            size_of::<Termios>(),
            &t.local as *const _ as usize - base,
            t.cc.as_ptr() as usize - base,
            &t.input_speed as *const _ as usize - base,
            &t.output_speed as *const _ as usize - base,
            size_of::<Count>(),
        );
        assert_eq!(
            layout,
            if LINUX {
                (60, 12, 17, 52, 56, 8)
            } else {
                (72, 24, 32, 56, 64, 4)
            }
        );
        let p: PollFd = unsafe { zeroed() };
        assert_eq!(size_of::<PollFd>(), 8);
        assert_eq!(
            &p.returned as *const _ as usize - &p as *const _ as usize,
            6
        );
    }

    #[cfg(target_os = "linux")]
    type Count = usize;
    #[cfg(target_os = "macos")]
    type Count = u32;
    extern "C" {
        fn tcgetpgrp(fd: c_int) -> c_int;
        fn getpgrp() -> c_int;
        fn tcgetattr(fd: c_int, attr: *mut Termios) -> c_int;
        fn tcsetattr(fd: c_int, action: c_int, attr: *const Termios) -> c_int;
        fn poll(fds: *mut PollFd, count: Count, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, len: usize) -> isize;
    }
    pub fn foreground() -> bool {
        let group = unsafe { tcgetpgrp(0) };
        group > 0 && group == unsafe { getpgrp() }
    }
    pub fn enable() -> io::Result<Termios> {
        let mut saved: Termios = unsafe { std::mem::zeroed() };
        if unsafe { tcgetattr(0, &mut saved) } != 0 {
            return Err(io::Error::last_os_error());
        }
        set_keys(&saved)?;
        Ok(saved)
    }
    pub fn set_keys(saved: &Termios) -> io::Result<()> {
        let mut keys = *saved;
        keys.local &= !(ECHO | ICANON);
        // Another reader can consume the available byte between poll and read.
        keys.cc[VMIN] = 0;
        keys.cc[VTIME] = 0;
        set(&keys)
    }
    pub fn set(attr: &Termios) -> io::Result<()> {
        loop {
            if unsafe { tcsetattr(0, 0, attr) } == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    pub fn byte() -> io::Result<Option<u8>> {
        let mut fd = PollFd {
            fd: 0,
            events: POLLIN,
            returned: 0,
        };
        let mut b = 0;
        match unsafe { poll(&mut fd, 1, 40) } {
            0 => return Ok(None),
            1 if fd.returned & POLLHUP != 0 => return Ok(Some(4)),
            1 if fd.returned & (POLLERR | POLLNVAL) != 0 => {
                return Err(io::Error::new(io::ErrorKind::Other, "terminal poll failed"));
            }
            1 if fd.returned & POLLIN == 0 => return Ok(None),
            1 => match unsafe { read(0, &mut b as *mut u8 as *mut c_void, 1) } {
                1 => return Ok(Some(b)),
                0 => return Ok(None),
                _ => {}
            },
            _ => {}
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
        ) {
            Ok(None)
        } else {
            Err(err)
        }
    }
}
