use std::net::IpAddr;

use clap::{Parser, Subcommand};

/// CLI definition for `pocket-pty`.
#[derive(Debug, Parser)]
#[command(
    name = "pocket-pty",
    version,
    about = "Scan a QR code to monitor and approve any local terminal coding agent from your phone — zero accounts, 100% local.",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    after_help = "EXAMPLES:\n  pocket-pty -- claude\n  pocket-pty --port 8787 --idle-alert-secs 3 -- codex\n  pocket-pty --host 0.0.0.0 --read-only -- opencode\n  pocket-pty doctor"
)]
pub struct Cli {
    #[command(subcommand)]
    pub subcommand: Option<Commands>,

    /// Port to bind (default: 0 for automatic free port)
    #[arg(long, default_value_t = 0)]
    pub port: u16,

    /// Bind address (default: auto-detected active LAN IPv4; supports 0.0.0.0 or Tailscale IP)
    #[arg(long)]
    pub host: Option<IpAddr>,

    /// Seconds of PTY output silence after a prompt-like line before alerting mobile clients
    #[arg(long, default_value_t = 4)]
    pub idle_alert_secs: u64,

    /// Print only the URL instead of rendering the terminal QR code
    #[arg(long, default_value_t = false)]
    pub no_qr: bool,

    /// Mirror-only mode (disables sending keystrokes from mobile clients)
    #[arg(long, default_value_t = false)]
    pub read_only: bool,

    /// Command and arguments to run inside the PTY (passed after `--`)
    #[arg(last = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Commands {
    /// Verify local LAN IP detection, PTY creation, and socket binding
    Doctor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn parses_wrapped_command_with_defaults() {
        let cli = Cli::try_parse_from(["pocket-pty", "--", "claude", "--model", "opus"])
            .expect("should parse wrapped command");
        assert!(cli.subcommand.is_none());
        assert_eq!(cli.port, 0);
        assert!(cli.host.is_none());
        assert_eq!(cli.idle_alert_secs, 4);
        assert!(!cli.no_qr);
        assert!(!cli.read_only);
        assert_eq!(cli.command, vec!["claude", "--model", "opus"]);
    }

    #[test]
    fn parses_all_session_flags() {
        let cli = Cli::try_parse_from([
            "pocket-pty",
            "--port",
            "8787",
            "--host",
            "0.0.0.0",
            "--idle-alert-secs",
            "7",
            "--no-qr",
            "--read-only",
            "--",
            "codex",
            "-q",
        ])
        .expect("should parse all flags");

        assert!(cli.subcommand.is_none());
        assert_eq!(cli.port, 8787);
        assert_eq!(cli.host, Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert_eq!(cli.idle_alert_secs, 7);
        assert!(cli.no_qr);
        assert!(cli.read_only);
        assert_eq!(cli.command, vec!["codex", "-q"]);
    }

    #[test]
    fn parses_doctor_subcommand() {
        let cli = Cli::try_parse_from(["pocket-pty", "doctor"]).expect("should parse doctor");
        assert_eq!(cli.subcommand, Some(Commands::Doctor));
        assert!(cli.command.is_empty());
    }

    #[test]
    fn double_dash_runs_command_named_doctor() {
        let cli =
            Cli::try_parse_from(["pocket-pty", "--", "doctor"]).expect("should parse command");
        assert!(cli.subcommand.is_none());
        assert_eq!(cli.command, vec!["doctor"]);
    }
}
