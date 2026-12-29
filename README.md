# pocket-pty

Scan a QR code to monitor and approve any local terminal coding agent from your phone — zero accounts, 100% local.

## Overview

`pocket-pty` wraps any interactive terminal coding agent (`claude`, `codex`, `opencode`, or any interactive CLI/TUI) in a real pseudo-terminal (PTY), prints a compact QR code in your terminal, and serves a fast, mobile-first remote control web UI over your local Wi-Fi or Tailscale network.

- **Single self-contained binary** — pure Rust backend with embedded mobile web UI.
- **Transparent local terminal** — your desktop terminal keeps working natively alongside your phone.
- **Secure by default** — cryptographically random 256-bit session token per run.
- **Smart approval alerts** — detects when an agent stalls waiting for confirmation (`[y/n]`, `Allow`, `Approve`, etc.) and highlights thumb-friendly **Approve / Reject** controls.

## Status

Initial repository setup. Development follows GitFlow (`develop` is the default integration branch; `main` is reserved for tagged releases).

## License

MIT — see [LICENSE](LICENSE).
