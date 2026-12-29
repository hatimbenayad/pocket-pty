use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tokio::sync::{broadcast, oneshot};

use crate::detector::{DetectorEvent, InputDetector};

/// Ring buffer capacity (64 KiB) replayed to newly connecting or reconnecting mobile clients.
pub const RING_BUFFER_CAPACITY: usize = 64 * 1024;

/// Fixed-capacity byte ring buffer for terminal replay.
#[derive(Debug)]
pub struct RingBuffer {
    buf: VecDeque<u8>,
    capacity: usize,
}

impl RingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(capacity.min(64 * 1024)),
            capacity,
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        if self.capacity == 0 || data.is_empty() {
            return;
        }
        if data.len() >= self.capacity {
            self.buf.clear();
            self.buf.extend(&data[data.len() - self.capacity..]);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            self.buf.drain(..overflow);
        }
        self.buf.extend(data);
    }

    /// Returns a UTF-8 lossy snapshot, trimming any partial leading UTF-8 continuation bytes
    /// left behind when the ring buffer wrapped mid-codepoint.
    pub fn snapshot_lossy(&self) -> String {
        let mut bytes = Vec::with_capacity(self.buf.len());
        let (front, back) = self.buf.as_slices();
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);

        let mut start = 0;
        while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.buf.len()
    }
}

/// Real-time events broadcast from the PTY session to all connected WebSocket clients.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Output { data: String },
    WaitingForInput { prompt: String },
    InputResumed,
    Exit { code: Option<i32> },
}

/// Snapshot sent immediately as the first frame to every newly connected WebSocket client.
#[derive(Debug, Clone, Serialize)]
pub struct InitSnapshot {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub command: String,
    pub read_only: bool,
    pub cols: u16,
    pub rows: u16,
    pub buffer: String,
    pub waiting_prompt: Option<String>,
    pub exit_code: Option<i32>,
    pub exited: bool,
}

/// Shared state hub bridging the PTY worker threads and the Axum WebSocket server.
pub struct SessionHub {
    command_display: String,
    read_only: bool,
    ring_buffer: Mutex<RingBuffer>,
    detector: Mutex<InputDetector>,
    size: Mutex<(u16, u16)>,
    exited: Mutex<Option<Option<i32>>>,
    pty_writer: Mutex<Option<Box<dyn Write + Send>>>,
    pty_master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    events_tx: broadcast::Sender<ServerEvent>,
}

impl SessionHub {
    pub fn new(
        command_display: String,
        read_only: bool,
        cols: u16,
        rows: u16,
        idle_alert_secs: u64,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        Self {
            command_display,
            read_only,
            ring_buffer: Mutex::new(RingBuffer::new(RING_BUFFER_CAPACITY)),
            detector: Mutex::new(InputDetector::new(Duration::from_secs(idle_alert_secs))),
            size: Mutex::new((cols, rows)),
            exited: Mutex::new(None),
            pty_writer: Mutex::new(None),
            pty_master: Mutex::new(None),
            events_tx,
        }
    }

    pub fn command_display(&self) -> &str {
        &self.command_display
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn attach_pty(
        &self,
        writer: Box<dyn Write + Send>,
        master: Option<Box<dyn MasterPty + Send>>,
    ) {
        *self.pty_writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(writer);
        *self.pty_master.lock().unwrap_or_else(|e| e.into_inner()) = master;
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
    }

    /// Captures the initial state frame sent when a mobile client connects or reconnects.
    pub fn snapshot(&self) -> InitSnapshot {
        let buffer = self
            .ring_buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot_lossy();
        let waiting_prompt = self
            .detector
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiting_prompt();
        let (cols, rows) = *self.size.lock().unwrap_or_else(|e| e.into_inner());
        let exit_state = *self.exited.lock().unwrap_or_else(|e| e.into_inner());

        InitSnapshot {
            kind: "init",
            command: self.command_display.clone(),
            read_only: self.read_only,
            cols,
            rows,
            buffer,
            waiting_prompt,
            exit_code: exit_state.flatten(),
            exited: exit_state.is_some(),
        }
    }

    /// Ingests raw PTY output into the ring buffer, prompt detector, and WebSocket broadcast.
    pub fn ingest_pty_output(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        {
            let mut ring = self.ring_buffer.lock().unwrap_or_else(|e| e.into_inner());
            ring.push(chunk);
        }

        let detector_event = {
            let mut det = self.detector.lock().unwrap_or_else(|e| e.into_inner());
            det.feed(chunk, Instant::now())
        };
        if let Some(DetectorEvent::InputResumed) = detector_event {
            let _ = self.events_tx.send(ServerEvent::InputResumed);
        }

        let data = String::from_utf8_lossy(chunk).into_owned();
        let _ = self.events_tx.send(ServerEvent::Output { data });
    }

    /// Periodically checks whether the wrapped command went idle on a prompt-like line.
    pub fn tick_detector(&self) {
        if self
            .exited
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return;
        }
        let event = {
            let mut det = self.detector.lock().unwrap_or_else(|e| e.into_inner());
            det.poll(Instant::now())
        };
        if let Some(DetectorEvent::WaitingForInput { prompt }) = event {
            let _ = self.events_tx.send(ServerEvent::WaitingForInput { prompt });
        }
    }

    /// Writes keystrokes into the PTY. Rejects mobile input when `--read-only` is active.
    pub fn write_input(&self, data: &[u8], from_mobile: bool) -> Result<(), &'static str> {
        if from_mobile && self.read_only {
            return Err("Read-only mode is enabled");
        }
        if data.is_empty() {
            return Ok(());
        }
        {
            let mut guard = self.pty_writer.lock().unwrap_or_else(|e| e.into_inner());
            let writer = guard.as_mut().ok_or("Session has already exited")?;
            writer
                .write_all(data)
                .and_then(|_| writer.flush())
                .map_err(|_| "Failed to write to PTY")?;
        }

        let resumed = {
            let mut det = self.detector.lock().unwrap_or_else(|e| e.into_inner());
            det.mark_input_sent()
        };
        if let Some(DetectorEvent::InputResumed) = resumed {
            let _ = self.events_tx.send(ServerEvent::InputResumed);
        }

        Ok(())
    }

    /// Sends an automated terminal protocol response (such as CPR `\x1b[row;colR` to a ConPTY
    /// `\x1b[6n` DSR query) without affecting user-input detector state or `--read-only`.
    pub fn write_terminal_reply(&self, data: &[u8]) {
        let mut guard = self.pty_writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(writer) = guard.as_mut() {
            let _ = writer.write_all(data);
            let _ = writer.flush();
        }
    }

    /// Resizes the underlying PTY when the desktop terminal changes dimensions.
    pub fn resize(&self, cols: u16, rows: u16) {
        let cols = cols.max(20);
        let rows = rows.max(5);
        *self.size.lock().unwrap_or_else(|e| e.into_inner()) = (cols, rows);
        if let Some(master) = self
            .pty_master
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    }

    /// Marks the wrapped child process as exited, releases PTY handles, and notifies clients.
    pub fn mark_exited(&self, code: Option<i32>) {
        {
            let mut exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
            if exited.is_some() {
                return;
            }
            *exited = Some(code);
        }
        *self.pty_writer.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.pty_master.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = self.events_tx.send(ServerEvent::Exit { code });
    }
}

/// RAII guard that enables desktop raw terminal mode when attached to a TTY and always
/// restores cooked mode on drop.
pub struct RawModeGuard {
    enabled: bool,
}

impl RawModeGuard {
    pub fn enter_if_tty() -> Self {
        let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
        let enabled = interactive && terminal::enable_raw_mode().is_ok();
        Self { enabled }
    }

    pub fn is_interactive(&self) -> bool {
        self.enabled
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = terminal::disable_raw_mode();
        }
    }
}

/// Handle to a running PTY session and its desktop bridge threads.
pub struct PtySessionHandle {
    pub exit_rx: oneshot::Receiver<Option<i32>>,
    stop_input: Arc<AtomicBool>,
    input_thread: Option<thread::JoinHandle<()>>,
    _raw_guard: RawModeGuard,
}

impl PtySessionHandle {
    pub fn is_desktop_interactive(&self) -> bool {
        self._raw_guard.is_interactive()
    }

    /// Signals the desktop input thread to stop and waits briefly for cleanup.
    pub fn stop_desktop_bridge(&mut self) {
        self.stop_input.store(true, Ordering::SeqCst);
        if let Some(handle) = self.input_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PtySessionHandle {
    fn drop(&mut self) {
        self.stop_desktop_bridge();
    }
}

/// Returns the current terminal dimensions, falling back to `80x24` in non-TTY environments.
pub fn current_terminal_size() -> (u16, u16) {
    if io::stdout().is_terminal() {
        if let Ok((cols, rows)) = terminal::size() {
            return (cols.max(20), rows.max(5));
        }
    }
    (80, 24)
}

/// Spawns `<command>` inside a real cross-platform PTY and bridges desktop I/O + `SessionHub`.
pub fn spawn_pty_session(
    command: &[String],
    hub: Arc<SessionHub>,
    cols: u16,
    rows: u16,
) -> Result<PtySessionHandle> {
    if command.is_empty() {
        return Err(anyhow!("cannot spawn empty command"));
    }

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("failed to open pseudo-terminal")?;

    let mut cmd = CommandBuilder::new(&command[0]);
    if command.len() > 1 {
        cmd.args(&command[1..]);
    }
    if let Ok(cwd) = std::env::current_dir() {
        cmd.cwd(cwd);
    }

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("failed to spawn command `{}` in PTY", command[0]))?;

    // Drop the slave side immediately in the parent so EOF propagates cleanly on child exit.
    drop(pair.slave);

    let mut reader = pair
        .master
        .try_clone_reader()
        .context("failed to clone PTY reader")?;
    let writer = pair
        .master
        .take_writer()
        .context("failed to take PTY writer")?;

    hub.attach_pty(writer, Some(pair.master));

    // PTY stdout -> desktop stdout + SessionHub ring buffer / detector / WebSockets.
    let reader_hub = Arc::clone(&hub);
    let stdout_is_tty = io::stdout().is_terminal();
    thread::Builder::new()
        .name("pocket-pty-reader".to_string())
        .spawn(move || {
            let mut stdout = io::stdout();
            let mut buf = [0u8; 4096];
            let mut tail = Vec::<u8>::new();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];

                        // Respond to Device Status Report (`\x1b[6n`) cursor-position queries
                        // emitted by Windows ConPTY (`PSEUDOCONSOLE_INHERIT_CURSOR`) and TUIs.
                        tail.extend_from_slice(chunk);
                        if tail.windows(4).any(|w| w == b"\x1b[6n") {
                            let (row, col) = if stdout_is_tty {
                                crossterm::cursor::position()
                                    .map(|(c, r)| (r.saturating_add(1), c.saturating_add(1)))
                                    .unwrap_or((1, 1))
                            } else {
                                (1, 1)
                            };
                            let reply = format!("\x1b[{row};{col}R");
                            reader_hub.write_terminal_reply(reply.as_bytes());
                            tail.clear();
                        } else if tail.len() > 3 {
                            let keep_from = tail.len() - 3;
                            tail.drain(..keep_from);
                        }

                        let _ = stdout.write_all(chunk);
                        let _ = stdout.flush();
                        reader_hub.ingest_pty_output(chunk);
                    }
                    Err(_) => break,
                }
            }
        })
        .context("failed to spawn PTY reader thread")?;

    // Child exit waiter thread.
    let (exit_tx, exit_rx) = oneshot::channel();
    let wait_hub = Arc::clone(&hub);
    let stop_input = Arc::new(AtomicBool::new(false));
    let wait_stop = Arc::clone(&stop_input);
    thread::Builder::new()
        .name("pocket-pty-waiter".to_string())
        .spawn(move || {
            let exit_code = match child.wait() {
                Ok(status) => Some(status.exit_code() as i32),
                Err(_) => None,
            };
            // Allow any final buffered bytes from ConPTY/PTY to flush through the reader.
            thread::sleep(Duration::from_millis(75));
            wait_stop.store(true, Ordering::SeqCst);
            wait_hub.mark_exited(exit_code);
            let _ = exit_tx.send(exit_code);
        })
        .context("failed to spawn PTY waiter thread")?;

    // Desktop interactive raw-mode bridge (only when attached to a real terminal).
    let raw_guard = RawModeGuard::enter_if_tty();
    let input_thread = if raw_guard.is_interactive() {
        let input_hub = Arc::clone(&hub);
        let input_stop = Arc::clone(&stop_input);
        Some(
            thread::Builder::new()
                .name("pocket-pty-stdin".to_string())
                .spawn(move || {
                    while !input_stop.load(Ordering::Relaxed) {
                        match event::poll(Duration::from_millis(50)) {
                            Ok(true) => match event::read() {
                                Ok(Event::Key(key)) => {
                                    if matches!(
                                        key.kind,
                                        KeyEventKind::Press | KeyEventKind::Repeat
                                    ) {
                                        if let Some(bytes) = key_event_to_bytes(&key) {
                                            if input_hub.write_input(&bytes, false).is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                                Ok(Event::Paste(text)) => {
                                    if input_hub.write_input(text.as_bytes(), false).is_err() {
                                        break;
                                    }
                                }
                                Ok(Event::Resize(new_cols, new_rows)) => {
                                    input_hub.resize(new_cols, new_rows);
                                }
                                Ok(_) => {}
                                Err(_) => break,
                            },
                            Ok(false) => {}
                            Err(_) => break,
                        }
                    }
                })
                .context("failed to spawn desktop input thread")?,
        )
    } else {
        None
    };

    Ok(PtySessionHandle {
        exit_rx,
        stop_input,
        input_thread,
        _raw_guard: raw_guard,
    })
}

/// Translates a crossterm `KeyEvent` into VT/ANSI terminal input bytes.
pub fn key_event_to_bytes(key: &KeyEvent) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    let mut out = Vec::with_capacity(8);

    match key.code {
        KeyCode::Char(c) => {
            if ctrl {
                let ctrl_byte = match c {
                    'a'..='z' => Some((c as u8) - b'a' + 1),
                    'A'..='Z' => Some((c as u8) - b'A' + 1),
                    ' ' | '@' => Some(0x00),
                    '[' => Some(0x1b),
                    '\\' => Some(0x1c),
                    ']' => Some(0x1d),
                    '^' => Some(0x1e),
                    '_' => Some(0x1f),
                    _ => None,
                };
                if let Some(b) = ctrl_byte {
                    if alt {
                        out.push(0x1b);
                    }
                    out.push(b);
                    return Some(out);
                }
            }
            if alt {
                out.push(0x1b);
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            Some(out)
        }
        KeyCode::Enter => {
            if alt {
                out.push(0x1b);
            }
            out.push(b'\r');
            Some(out)
        }
        KeyCode::Backspace => {
            if alt {
                out.push(0x1b);
            }
            out.push(0x7f);
            Some(out)
        }
        KeyCode::Tab => Some(b"\t".to_vec()),
        KeyCode::BackTab => Some(b"\x1b[Z".to_vec()),
        KeyCode::Esc => Some(b"\x1b".to_vec()),
        KeyCode::Up => Some(encode_csi_arrow(b'A', shift, alt, ctrl)),
        KeyCode::Down => Some(encode_csi_arrow(b'B', shift, alt, ctrl)),
        KeyCode::Right => Some(encode_csi_arrow(b'C', shift, alt, ctrl)),
        KeyCode::Left => Some(encode_csi_arrow(b'D', shift, alt, ctrl)),
        KeyCode::Home => Some(b"\x1b[H".to_vec()),
        KeyCode::End => Some(b"\x1b[F".to_vec()),
        KeyCode::Insert => Some(b"\x1b[2~".to_vec()),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        KeyCode::PageUp => Some(b"\x1b[5~".to_vec()),
        KeyCode::PageDown => Some(b"\x1b[6~".to_vec()),
        KeyCode::F(n) => encode_function_key(n),
        _ => None,
    }
}

fn encode_csi_arrow(final_byte: u8, shift: bool, alt: bool, ctrl: bool) -> Vec<u8> {
    let modifier = 1 + (shift as u8) + ((alt as u8) * 2) + ((ctrl as u8) * 4);
    if modifier == 1 {
        vec![0x1b, b'[', final_byte]
    } else {
        format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes()
    }
}

fn encode_function_key(n: u8) -> Option<Vec<u8>> {
    let seq: &[u8] = match n {
        1 => b"\x1bOP",
        2 => b"\x1bOQ",
        3 => b"\x1bOR",
        4 => b"\x1bOS",
        5 => b"\x1b[15~",
        6 => b"\x1b[17~",
        7 => b"\x1b[18~",
        8 => b"\x1b[19~",
        9 => b"\x1b[20~",
        10 => b"\x1b[21~",
        11 => b"\x1b[23~",
        12 => b"\x1b[24~",
        _ => return None,
    };
    Some(seq.to_vec())
}

/// Runs a lightweight end-to-end PTY probe for `pocket-pty doctor`.
pub fn run_pty_doctor_probe() -> Result<String> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("failed to open native PTY pair")?;

    let mut cmd = if cfg!(windows) {
        let mut c = CommandBuilder::new("cmd.exe");
        c.args(["/C", "echo", "pocket-pty-ok"]);
        c
    } else {
        let mut c = CommandBuilder::new("sh");
        c.args(["-c", "echo pocket-pty-ok"]);
        c
    };
    if let Ok(cwd) = std::env::current_dir() {
        cmd.cwd(cwd);
    }

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .context("failed to spawn probe command inside PTY")?;
    drop(pair.slave);

    let mut reader = pair
        .master
        .try_clone_reader()
        .context("failed to clone PTY reader")?;
    let mut writer = pair
        .master
        .take_writer()
        .context("failed to take PTY writer")?;

    // Drain the PTY output pipe completely until EOF. On Windows ConPTY,
    // `ClosePseudoConsole` (on `drop(pair.master)`) requires the output pipe to
    // keep draining until EOF so it never blocks, and `PSEUDOCONSOLE_INHERIT_CURSOR`
    // queries `\x1b[6n` (DSR) expecting a `\x1b[1;1R` reply when no TTY is attached.
    let (tx, rx) = std::sync::mpsc::channel();
    let reader_handle = thread::spawn(move || {
        let mut collected = Vec::new();
        let mut buf = [0u8; 512];
        let mut notified = false;
        let mut dsr_replied = false;
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    collected.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&collected);
                    if !dsr_replied && text.contains("\x1b[6n") {
                        dsr_replied = true;
                        let _ = writer.write_all(b"\x1b[1;1R");
                        let _ = writer.flush();
                    }
                    if !notified && text.contains("pocket-pty-ok") {
                        notified = true;
                        let _ = tx.send(text.into_owned());
                    }
                }
            }
        }
        if !notified {
            let _ = tx.send(String::from_utf8_lossy(&collected).into_owned());
        }
    });

    let status = child.wait().context("failed waiting on PTY probe child")?;
    // Close the master side while the reader thread is still actively draining to EOF.
    drop(pair.master);

    let output = rx.recv_timeout(Duration::from_secs(3)).unwrap_or_default();
    let _ = reader_handle.join();

    if !output.contains("pocket-pty-ok") {
        return Err(anyhow!(
            "PTY probe exited ({}) without expected output",
            status.exit_code()
        ));
    }

    let backend = if cfg!(windows) {
        "Windows ConPTY"
    } else if cfg!(target_os = "macos") {
        "macOS openpty"
    } else {
        "Unix openpty"
    };
    Ok(format!("{backend} operational (probe exited 0)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_at_capacity_and_trims_partial_utf8() {
        let mut ring = RingBuffer::new(8);
        ring.push(b"hello ");
        ring.push(b"world!");
        assert_eq!(ring.len(), 8);
        assert_eq!(ring.snapshot_lossy(), "o world!");

        // Push a multi-byte UTF-8 character (`€` = [0xE2, 0x82, 0xAC]) split across the wrap boundary.
        let mut utf8_ring = RingBuffer::new(4);
        utf8_ring.push("ab€c".as_bytes()); // 6 bytes total -> last 4 bytes = [0x82, 0xAC, b'c'] + leading? Actually "€" is 3 bytes + 'c' = 4 bytes!
        assert_eq!(utf8_ring.snapshot_lossy(), "€c");

        let mut split_ring = RingBuffer::new(3);
        split_ring.push("a€c".as_bytes()); // bytes: [b'a', 0xE2, 0x82, 0xAC, b'c'] -> last 3 = [0x82, 0xAC, b'c']
        assert_eq!(split_ring.snapshot_lossy(), "c");
    }

    #[test]
    fn key_event_translation_covers_common_keys() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(key_event_to_bytes(&ctrl_c), Some(vec![0x03]));

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(key_event_to_bytes(&enter), Some(b"\r".to_vec()));

        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(key_event_to_bytes(&up), Some(b"\x1b[A".to_vec()));

        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(key_event_to_bytes(&esc), Some(b"\x1b".to_vec()));

        let alt_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
        assert_eq!(key_event_to_bytes(&alt_x), Some(b"\x1bx".to_vec()));
    }

    #[test]
    fn pty_doctor_probe_succeeds_on_host_os() {
        let report = run_pty_doctor_probe().expect("native PTY probe should succeed");
        assert!(report.contains("operational"));
    }
}
