# pocket-pty

[![CI](https://github.com/hatimbenayad/pocket-pty/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/hatimbenayad/pocket-pty/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/hatimbenayad/pocket-pty?color=2563eb)](https://github.com/hatimbenayad/pocket-pty/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

**Scan a QR code to monitor and approve any local terminal coding agent from your phone — zero accounts, 100% local.**

![pocket-pty desktop QR terminal and mobile approval UI](docs/demo.png)

When you step away during a long run with Claude Code, Codex, OpenCode, or any interactive CLI/TUI, the agent inevitably stalls two minutes later asking `Allow bash command? [y/n]`.

`pocket-pty` wraps any command in a real cross-platform pseudo-terminal (PTY), prints a compact Unicode QR code right in your terminal, and serves an embedded, mobile-first remote control UI over your local Wi-Fi or Tailscale network.

---

## Highlights

- **Single Self-Contained Binary** — Pure Rust (`axum` + `portable-pty` + `crossterm` + `qrcode`) with the mobile web UI embedded directly into the executable (`~1.75 MB` stripped release build). Zero Node runtime, zero cloud servers, zero accounts, zero CDN requests.
- **Transparent Local Terminal** — Your desktop terminal stays 100% interactive (native raw input, ANSI colors, resize events) while your phone mirrors and controls the exact same PTY session in real time.
- **Secure by Default** — Every run generates a fresh 256-bit cryptographically random session token (`OsRng`) embedded in the QR URL. Every HTTP route and WebSocket upgrade validates the token in constant time; unauthorized requests receive `401 Unauthorized`.
- **Smart "Waiting for Input" Detection** — Strips ANSI/OSC sequences, tracks prompt-like lines (`[y/n]`, `[Y/n]`, `(y/N)`, `Allow`, `Approve`, `Continue?`, `Press Enter`, `Permission`, and multiline TUI menus), and triggers a mobile visual + vibration alert after configurable output silence.
- **Thumb-Friendly Mobile UI** — Minimalist dark monochrome interface with muted blue and warm gold accents, live 16/256/truecolor ANSI rendering, 64 KiB reconnect replay buffer, large **Approve (`y ↵`) / Reject (`n ↵`)** buttons, quick keys (`Enter`, `Esc`, `Ctrl+C`, `↑`, `↓`), and a follow-up prompt composer.
- **Cross-Platform** — Works natively on **Windows (ConPTY)**, **Linux**, and **macOS**.

---

## Quick Start

### Install Prebuilt Binary (No Rust Toolchain Needed)

**macOS (Apple Silicon):**
```sh
curl -fsSL https://github.com/hatimbenayad/pocket-pty/releases/latest/download/pocket-pty-v0.1.0-aarch64-apple-darwin.tar.gz | tar -xz
sudo mv pocket-pty /usr/local/bin/pocket-pty
```

**Linux (x86_64):**
```sh
curl -fsSL https://github.com/hatimbenayad/pocket-pty/releases/latest/download/pocket-pty-v0.1.0-x86_64-unknown-linux-gnu.tar.gz | tar -xz
sudo mv pocket-pty /usr/local/bin/pocket-pty
```

**Windows (PowerShell x64):**
```powershell
irm https://github.com/hatimbenayad/pocket-pty/releases/latest/download/pocket-pty-v0.1.0-x86_64-pc-windows-msvc.zip -OutFile pocket-pty.zip
Expand-Archive pocket-pty.zip -DestinationPath "$env:LOCALAPPDATA\pocket-pty" -Force
```


### Build from Source

Requires Rust (1.80+ recommended):

```bash
git clone https://github.com/hatimbenayad/pocket-pty.git
cd pocket-pty
cargo install --path .
```

Or build a release binary directly:

```bash
cargo build --release
# Binary at ./target/release/pocket-pty (or .\target\release\pocket-pty.exe on Windows)
```

### Verify Your Environment

```bash
pocket-pty doctor
```

Checks active LAN IPv4 auto-detection, native PTY creation (`portable-pty`), and local TCP socket binding.

### Wrap Any Coding Agent or CLI

```bash
# Wrap Claude Code
pocket-pty -- claude

# Wrap Codex with a 3-second waiting-for-input idle alert on a fixed port
pocket-pty --port 8787 --idle-alert-secs 3 -- codex

# Mirror-only mode (phone can watch, cannot send keystrokes)
pocket-pty --read-only -- opencode

# Bind all interfaces (auto-advertises your LAN IP in the QR code) or a specific Tailscale IP
pocket-pty --host 0.0.0.0 -- claude
pocket-pty --host 100.88.12.5 -- claude

# Print URL only (no QR block)
pocket-pty --no-qr -- claude
```

Scan the QR code with your phone camera (on the same Wi-Fi or Tailscale network) and keep walking.

---

## CLI Reference

```text
pocket-pty [OPTIONS] -- <CMD> [ARGS...]
pocket-pty doctor
```

| Option | Default | Description |
| --- | --- | --- |
| `--port <n>` | `0` | TCP port to bind (`0` picks an automatic free ephemeral port). |
| `--host <ip>` | Auto-detected LAN IPv4 | Bind IP address (supports LAN IPv4, `0.0.0.0`, or Tailscale IP). |
| `--idle-alert-secs <n>` | `4` | Seconds of PTY silence after a prompt-like line before alerting the phone. |
| `--no-qr` | `false` | Print only the authenticated session URL without rendering the QR code. |
| `--read-only` | `false` | Mirror-only mode; rejects mobile input server-side and disables UI controls. |

---

## Security Model

- **256-bit Ephemeral Session Token:** Generated per run from the OS CSPRNG (`rand::rngs::OsRng`, 64 lowercase hex chars).
- **Strict Per-Request Validation:** Every HTTP endpoint (`/`, `/style.css`, `/app.js`, `/api/health`) and `/ws` WebSocket upgrade verifies `?token=<secret>` or `Authorization: Bearer <secret>` in constant time. Missing or invalid tokens return `401 Unauthorized`.
- **No Caching or Referrer Leakage:** Authenticated responses include `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
- **Local Network Scope:** No external relays, telemetry, or cloud endpoints. When using `--host 0.0.0.0` on untrusted Wi-Fi, prefer a private Tailscale IP (`--host 100.x.y.z`) or `--read-only`.

---

## Architecture

See [SPEC.md](SPEC.md) for the full design specification and WebSocket wire protocol.

```text
src/
├── main.rs       # CLI entry, startup QR banner, doctor, lifecycle & graceful shutdown
├── cli.rs        # clap derive definitions
├── net.rs        # Active LAN IPv4 auto-detection & session URL builder
├── auth.rs       # 256-bit OsRng session token generation & constant-time verification
├── qr.rs         # Compact Unicode half-block (▀ ▄ █ ' ') QR renderer
├── pty.rs        # portable-pty + crossterm raw-mode desktop bridge + 64 KiB ring buffer
├── detector.rs   # Stateful ANSI stripper + waiting-for-input heuristic state machine
└── server.rs     # axum HTTP + WebSocket server serving embedded assets
web/
├── index.html    # Mobile-first remote control shell
├── style.css     # Minimalist dark monochrome + muted blue/gold design system
└── app.js        # Auto-reconnecting WS client, ANSI-to-HTML parser, thumb quick actions
```

---

## Development & GitFlow

This repository follows **GitFlow** and **Conventional Commits**:

- `develop` — Default integration branch for active development.
- `feat/*` / `fix/*` — Feature and bugfix branches cut from `develop`.
- `main` — Strictly reserved for tagged releases.

Run the full test and lint suite locally:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

## License

MIT — see [LICENSE](LICENSE).
