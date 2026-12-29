# pocket-pty — Architecture & MVP Specification

## 1. Mission & Product Summary

`pocket-pty` is a single-binary, zero-account, 100% local **QR-Code Mobile Remote Control** for any terminal coding agent (`claude`, `codex`, `opencode`, or any interactive CLI/TUI).

Running `pocket-pty -- <cmd> [args...]` wraps `<cmd>` in a real pseudo-terminal (PTY), prints a compact Unicode QR code in the local terminal, and serves a mobile-first web remote over the local LAN or Tailscale—streaming live ANSI output to the phone while keeping the desktop terminal 100% interactive.

---

## 2. Non-Negotiable Design Constraints

1. **Single Self-Contained Binary**
   - Pure Rust backend (`axum` + `portable-pty` + `crossterm` + `qrcode`).
   - Mobile web UI (`web/index.html`, `web/style.css`, `web/app.js`) embedded directly at compile time via `include_str!`.
   - Zero Node.js runtime, zero external CDN dependencies, zero cloud relays, zero accounts.
2. **Transparent Local Terminal**
   - The local desktop terminal continues operating natively (raw interactive input, full ANSI rendering, resize propagation).
   - Desktop terminal mode is restored unconditionally on exit, error, or panic via an RAII guard.
   - Mobile clients mirror the exact same PTY session in real time and share input (unless `--read-only`).
3. **Secure by Default**
   - Each session generates a cryptographically random 256-bit (32-byte, 64 lowercase hex characters) token via OS CSPRNG (`rand::rngs::OsRng`).
   - Token is embedded in the QR URL: `http://<lan-ip>:<port>/?token=<secret>`.
   - **Every** HTTP and WebSocket request (`/`, `/style.css`, `/app.js`, `/ws`, `/api/health`) validates the token using constant-time byte comparison (`?token=<secret>` query parameter or `Authorization: Bearer <secret>` header).
   - Unauthorized or malformed requests always return `401 Unauthorized`.
   - Responses set `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
4. **Minimalist Mobile-First Aesthetic**
   - Dark monochrome surface palette (near-black `#09090b`, charcoal `#121317`, hairline borders `#1d2028`, crisp white `#f4f4f5`) with muted blue (`#3b82f6`) and warm gold (`#d4a24c`) accents—no neon clutter.
   - Designed for one-handed thumb use (`100dvh`, `safe-area-inset-bottom`, >= 48px touch targets).

---

## 3. CLI Interface (`src/cli.rs`)

Built with `clap` derive:

```text
pocket-pty [OPTIONS] -- <CMD> [ARGS...]
pocket-pty doctor
```

### Options (Session Mode)
| Flag | Type | Default | Description |
| --- | --- | --- | --- |
| `--port <n>` | `u16` | `0` | TCP port to bind (`0` selects an available ephemeral port). |
| `--host <ip>` | `Option<IpAddr>` | Auto-detected LAN IPv4 | Bind address (supports LAN IPv4, `0.0.0.0`, or Tailscale IP). When `0.0.0.0` is specified, the server binds all interfaces and advertises the auto-detected LAN IPv4 in the QR URL. |
| `--idle-alert-secs <n>` | `u64` | `4` | Seconds of PTY output silence after a prompt-like line before emitting a `waiting_for_input` event. |
| `--no-qr` | `bool` | `false` | Print only the URL banner without rendering the Unicode QR code. |
| `--read-only` | `bool` | `false` | Mirror-only mode; rejects all input events from mobile clients server-side and hides/disables input controls in the UI. |
| `-- <cmd> [args...]` | `Vec<String>` | Required unless `doctor` | Command and arguments to run inside the PTY. |

### Subcommand: `pocket-pty doctor`
Runs local readiness diagnostics and exits `0` on success (non-zero on failure):
1. **LAN IPv4 Detection**: Resolves the active outbound IPv4 address (and notes RFC1918 / Tailscale / loopback status).
2. **PTY Subsystem Check**: Opens a real `portable-pty` pair, executes a tiny probe command, reads output, and closes cleanly.
3. **Socket Bind Check**: Binds an ephemeral TCP listener on the detected host IP and verifies local socket readiness (with firewall notes).

---

## 4. Module Architecture

```text
src/
├── main.rs       # CLI dispatch, startup banner + QR, server/PTY lifecycle, graceful shutdown
├── cli.rs        # clap CLI & subcommand definitions + argument validation
├── net.rs        # Active LAN IPv4 auto-detection, bind/display address resolution, URL builder
├── auth.rs       # 256-bit OsRng session token generation & constant-time verification
├── qr.rs         # Compact Unicode half-block (▀ ▄ █ ' ') QR renderer with high-contrast ANSI styling
├── pty.rs        # portable-pty child manager, crossterm raw-mode desktop bridge, 64 KiB ring buffer
├── detector.rs   # ANSI escape stripper + heuristic "Waiting for Input" idle detector
└── server.rs     # axum HTTP + WebSocket server, token auth middleware, embedded static assets
web/
├── index.html    # Mobile-first remote control shell
├── style.css     # Minimalist dark monochrome + muted blue/gold styling
└── app.js        # Reconnecting WebSocket client, ANSI-to-HTML parser, thumb quick-action controls
```

---

## 5. Runtime Data Flow

```text
Desktop Keyboard ──► crossterm bridge ──┐
                                        ├──► PTY Writer ──► Child Process (<cmd>)
Mobile Web UI    ──► WS /ws (token)   ──┘                        │
                     (blocked if --read-only)                    ▼
                                                            PTY Reader
                                                                 │
                     ┌───────────────────────────────────────────┼──────────────────────┐
                     ▼                                           ▼                      ▼
              Desktop stdout                             64 KiB Ring Buffer      InputDetector
              (raw, low latency)                         (reconnect replay)      (ANSI strip +
                                                                 │                prompt heuristics +
                                                                 ▼                idle timer)
                                                        broadcast::Sender               │
                                                                 │                      ▼
                                                                 └───► WS Clients ◄─────┘
```

### PTY Ring Buffer
- Capacity: `65,536` bytes (64 KiB) backed by `VecDeque<u8>`.
- On every WebSocket connection, the server snapshots the current ring buffer and sends it in the initial `init` frame so newly connected or reconnecting phones immediately see recent terminal context.

### Desktop Bridge & Cross-Platform Input
- Detects interactive TTY via `std::io::IsTerminal`.
- When interactive: enables raw mode with an RAII `RawModeGuard` so `disable_raw_mode()` always runs on drop.
- **Windows (ConPTY)**: uses `crossterm::event` (`KeyEventKind::Press | Repeat`) translated to VT/ANSI byte sequences plus `Event::Resize` forwarding.
- **Unix (Linux / macOS)**: forwards raw `stdin` bytes transparently to preserve native terminal escape sequences alongside periodic `crossterm::terminal::size()` resize sync.
- Non-TTY invocations (automated tests / piped runs) skip raw mode cleanly while still serving the PTY over HTTP/WS.

---

## 6. Waiting-for-Input Detector (`src/detector.rs`)

1. **ANSI & Control Sanitization**:
   - Strips CSI (`\x1b[...`), OSC (`\x1b]...BEL/ST`), and short ESC sequences.
   - Simulates `\r` (carriage-return line overwrite) and `\x08` (backspace) so progress bars and spinners do not corrupt prompt detection.
2. **Heuristic Prompt Matching** (evaluated on the last 3 non-empty sanitized lines):
   - Confirmation brackets: `[y/n]`, `[Y/n]`, `[y/N]`, `(y/n)`, `(Y/n)`, `(y/N)`, `[yes/no]`, `(yes/no)`
   - Agent & CLI keywords (case-insensitive): `allow`, `approve`, `continue?`, `proceed?`, `confirm?`, `press enter`, `press any key`, `hit enter`, `permission`, `do you want to ...?`, `would you like to ...?`, `are you sure`
   - TUI selector cues (e.g., `1. yes`, `yes, allow`, `run command?`)
3. **State Machine**:
   - `Idle/Active` -> output arrives -> update tail & `last_output_at`.
   - Tick every `250ms`: if `now - last_output_at >= idle_alert_secs` and tail matches a prompt pattern and not yet alerted for this silence window -> transition to `Waiting(prompt)` and emit `waiting_for_input`.
   - Any subsequent meaningful PTY output or user input (desktop or mobile) resets `Waiting` -> `Active` and emits `input_resumed`.

---

## 7. HTTP & WebSocket Wire Protocol (`src/server.rs`)

### Authentication Middleware
- Checks `?token=<secret>` query parameter first, then `Authorization: Bearer <secret>`.
- Compares against session token in constant time.
- Returns `401 Unauthorized` on mismatch or absence across all endpoints.

### HTTP Routes
- `GET /` — Serves embedded `web/index.html` with session token wired into asset links (`/style.css?token=...`, `/app.js?token=...`).
- `GET /style.css` — Serves embedded `web/style.css` (`text/css; charset=utf-8`).
- `GET /app.js` — Serves embedded `web/app.js` (`application/javascript; charset=utf-8`).
- `GET /api/health` — Returns `200 OK` JSON `{ "ok": true, "read_only": bool, "command": "..." }`.
- `GET /ws` — Upgrades to WebSocket stream.

### WebSocket Messages (JSON text frames)

**Server → Client:**
- `{"type": "init", "command": "...", "read_only": false, "cols": 120, "rows": 36, "buffer": "...", "waiting_prompt": null}`
- `{"type": "output", "data": "..."}`
- `{"type": "waiting_for_input", "prompt": "Allow bash command? [y/n]"}`
- `{"type": "input_resumed"}`
- `{"type": "exit", "code": 0}`
- `{"type": "error", "message": "..."}`
- `{"type": "pong"}`

**Client → Server:**
- `{"type": "input", "data": "y\r"}` — Writes UTF-8 bytes to PTY stdin (rejected with `error` frame when `--read-only`).
- `{"type": "ping"}` — Server replies with `{"type": "pong"}`.

---

## 8. Embedded Mobile Web UI (`web/`)

- **Terminal Viewport**: Monospace scrollable view with built-in ANSI-to-HTML renderer (16 colors, 256-color palette, 24-bit RGB, bold, dim, italic, underline, inverse, `\r` overwrite handling, line wrapping, smart auto-scroll with floating "Jump to bottom" button).
- **Status Header**: Brand mark, wrapped command label, `Read-Only` badge (if active), live connection pill (`Connected` / `Reconnecting...` / `Exited`), and automatic exponential-backoff reconnect.
- **Waiting-for-Input Alert**: Gold-accented contextual banner displaying the detected prompt, glowing highlight around Approve/Reject controls, and optional `navigator.vibrate([120, 60, 120])`.
- **Thumb Quick Action Bar**:
  - Primary row: **Approve** (`y\r`) and **Reject** (`n\r`).
  - Quick keys: `Enter` (`\r`), `Esc` (`\x1b`), `Ctrl+C` (`\x03`), `Up` (`\x1b[A`), `Down` (`\x1b[B`).
  - Composer: Free-text follow-up prompt input + Send (`<text>\r`).

---

## 9. Verification Plan

1. **Unit Tests (`cargo test`)**:
   - CLI argument parsing (`--port`, `--host`, `--idle-alert-secs`, `--no-qr`, `--read-only`, `doctor`, `-- <cmd> [args...]`).
   - 256-bit token entropy length, hex formatting, constant-time match/mismatch, HTTP query & header extraction.
   - LAN IPv4 detection & bind/display address resolution (`0.0.0.0`, explicit IP, auto-detect).
   - Compact half-block QR rendering dimensions and valid Unicode output.
   - ANSI stripping, carriage-return normalization, prompt heuristics, idle timeout firing, and resume transitions.
   - Ring buffer wrap-around cap at 64 KiB.
2. **Integration Tests (`cargo test`)**:
   - Auth enforcement: `401 Unauthorized` without token or with wrong token on `/`, `/style.css`, `/app.js`, `/api/health`, `/ws`; `200 OK` with valid token.
   - End-to-end WebSocket streaming + input injection + `--read-only` enforcement against a live server.
3. **CLI & Binary Smoke Tests**:
   - `cargo clippy --all-targets` with zero warnings.
   - `pocket-pty doctor` passes on Windows ConPTY.
   - Live run of `pocket-pty` wrapping a real interactive script emitting an `Allow bash command? [y/n]` prompt, verifying QR banner, HTTP `401`/`200`, WebSocket `init` + `output` + `waiting_for_input` + mobile Approve (`y\r`) -> child receives `y` and exits cleanly.
