mod auth;
mod cli;
mod detector;
mod net;
mod pty;
mod qr;
mod server;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::auth::SessionToken;
use crate::cli::{Cli, Commands};
use crate::pty::SessionHub;
use crate::server::AppState;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("pocket-pty error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode> {
    if matches!(cli.subcommand, Some(Commands::Doctor)) {
        return run_doctor().await;
    }

    if cli.command.is_empty() {
        eprintln!(
            "error: missing command to wrap.\n\nUsage:\n  pocket-pty [OPTIONS] -- <CMD> [ARGS...]\n  pocket-pty doctor\n\nExample:\n  pocket-pty -- claude"
        );
        return Ok(ExitCode::from(2));
    }

    let binding = net::resolve_binding(cli.host);
    let token = SessionToken::generate();

    let listener = TcpListener::bind((binding.bind_ip, cli.port))
        .await
        .with_context(|| {
            format!(
                "failed to bind HTTP server on {}:{}",
                binding.bind_ip, cli.port
            )
        })?;
    let local_addr = listener
        .local_addr()
        .context("failed to inspect bound socket address")?;

    let session_url =
        net::build_session_url(binding.advertise_ip, local_addr.port(), token.as_str());
    let command_display = cli.command.join(" ");
    let ansi_colors = io::stdout().is_terminal();

    let banner = qr::render_startup_banner(
        &session_url,
        &command_display,
        cli.read_only,
        cli.no_qr,
        binding.is_loopback_fallback,
        ansi_colors,
    )?;

    {
        let mut stdout = io::stdout();
        stdout.write_all(banner.as_bytes())?;
        stdout.flush()?;
    }

    let (cols, rows) = pty::current_terminal_size();
    let hub = Arc::new(SessionHub::new(
        command_display,
        cli.read_only,
        cols,
        rows,
        cli.idle_alert_secs,
    ));

    let state = AppState {
        token,
        hub: Arc::clone(&hub),
    };
    let router = server::build_router(state);

    let shutdown_notify = Arc::new(Notify::new());
    let server_shutdown = Arc::clone(&shutdown_notify);
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                server_shutdown.notified().await;
            })
            .await;
    });

    // Periodic prompt/idle detector ticker (250ms cadence).
    let tick_hub = Arc::clone(&hub);
    let tick_shutdown = Arc::clone(&shutdown_notify);
    let detector_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                _ = interval.tick() => tick_hub.tick_detector(),
                _ = tick_shutdown.notified() => break,
            }
        }
    });

    // Spawn the wrapped command in a real PTY and enter desktop raw mode if interactive.
    let mut session = pty::spawn_pty_session(&cli.command, Arc::clone(&hub), cols, rows)?;
    let desktop_interactive = session.is_desktop_interactive();

    let child_exit_code = if desktop_interactive {
        // In interactive raw mode, Ctrl+C is forwarded directly to the wrapped PTY child.
        (&mut session.exit_rx).await.ok().flatten()
    } else {
        tokio::select! {
            res = &mut session.exit_rx => res.ok().flatten(),
            _ = tokio::signal::ctrl_c() => {
                hub.mark_exited(Some(130));
                Some(130)
            }
        }
    };

    // Restore cooked terminal mode immediately on exit.
    session.stop_desktop_bridge();
    drop(session);

    // Give connected mobile clients a brief moment to receive the final `exit` frame.
    tokio::time::sleep(Duration::from_millis(150)).await;
    shutdown_notify.notify_waiters();
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    detector_task.abort();

    let exit_u8 = child_exit_code.map(|code| (code & 0xff) as u8).unwrap_or(0);
    Ok(ExitCode::from(exit_u8))
}

async fn run_doctor() -> Result<ExitCode> {
    println!("pocket-pty doctor — local environment diagnostics\n");
    let mut all_ok = true;

    // 1. LAN IPv4 Detection
    match net::detect_lan_ipv4() {
        Some(ip) => {
            let class = net::classify_ip(std::net::IpAddr::V4(ip));
            println!("  [OK]   LAN IPv4 detection: {ip} ({class})");
        }
        None => {
            println!("  [WARN] LAN IPv4 detection: none found (offline or isolated loopback)");
            println!("         Use `--host <ip>` or Tailscale to connect from a phone.");
        }
    }

    // 2. PTY Creation & Execution
    match tokio::task::spawn_blocking(pty::run_pty_doctor_probe).await? {
        Ok(summary) => {
            println!("  [OK]   PTY subsystem: {summary}");
        }
        Err(err) => {
            all_ok = false;
            println!("  [FAIL] PTY subsystem: {err:#}");
        }
    }

    // 3. Socket / Port Binding & Firewall Readiness
    let binding = net::resolve_binding(None);
    match TcpListener::bind((binding.bind_ip, 0)).await {
        Ok(listener) => {
            let addr = listener.local_addr()?;
            println!("  [OK]   TCP port binding: bound ephemeral listener on {addr}");
            if cfg!(windows) {
                println!(
                    "  [INFO] Firewall note: If your phone times out on Wi-Fi, allow `pocket-pty.exe` on Private networks in Windows Defender Firewall (or use Tailscale)."
                );
            } else if cfg!(target_os = "macos") {
                println!(
                    "  [INFO] Firewall note: Allow incoming connections for `pocket-pty` if macOS Application Firewall prompts."
                );
            } else {
                println!(
                    "  [INFO] Firewall note: Ensure your local firewall (ufw/firewalld) allows LAN access to the chosen `--port`."
                );
            }
        }
        Err(err) => {
            all_ok = false;
            println!("  [FAIL] TCP port binding on {}: {err}", binding.bind_ip);
        }
    }

    println!();
    if all_ok {
        println!("All checks passed. Ready to run: pocket-pty -- <your-agent>");
        Ok(ExitCode::SUCCESS)
    } else {
        println!("One or more critical checks failed.");
        Ok(ExitCode::FAILURE)
    }
}
