use anyhow::{Context, Result};
use qrcode::{Color, EcLevel, QrCode};

/// Quiet zone margin (in QR modules) around the rendered matrix.
const QUIET_ZONE: usize = 2;

/// Renders `data` as a compact Unicode half-block (`▀`, `▄`, `█`, ` `) QR code.
///
/// Pairing two vertical module rows per terminal line halves vertical screen space.
/// When `ansi_colors` is `true`, each row is styled with black foreground on bright white
/// background (`\x1b[30;107m...\x1b[0m`) so mobile cameras scan reliably on both dark and
/// light terminal themes.
pub fn render_qr_compact(data: &str, ansi_colors: bool) -> Result<String> {
    let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::L)
        .context("failed to encode URL into QR code")?;

    let width = code.width();
    let total = width + QUIET_ZONE * 2;
    let matrix = code.to_colors();

    let is_dark = |x: usize, y: usize| -> bool {
        if x < QUIET_ZONE || y < QUIET_ZONE {
            return false;
        }
        let mx = x - QUIET_ZONE;
        let my = y - QUIET_ZONE;
        if mx >= width || my >= width {
            return false;
        }
        matrix[my * width + mx] == Color::Dark
    };

    let mut out = String::new();
    let mut y = 0;
    while y < total {
        if ansi_colors {
            out.push_str("\x1b[30;107m");
        }
        for x in 0..total {
            let top = is_dark(x, y);
            let bot = if y + 1 < total {
                is_dark(x, y + 1)
            } else {
                false
            };
            let ch = match (top, bot) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        if ansi_colors {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
        y += 2;
    }

    Ok(out)
}

/// Renders the startup banner printed before attaching the local terminal to the child PTY.
pub fn render_startup_banner(
    url: &str,
    command_display: &str,
    read_only: bool,
    no_qr: bool,
    loopback_warning: bool,
    ansi_colors: bool,
) -> Result<String> {
    let mut out = String::new();
    let mode_tag = if read_only { " [read-only]" } else { "" };

    if ansi_colors {
        out.push_str(&format!(
            "\x1b[1mpocket-pty\x1b[0m \x1b[2m— wrapping `{command_display}`{mode_tag}\x1b[0m\n"
        ));
    } else {
        out.push_str(&format!(
            "pocket-pty — wrapping `{command_display}`{mode_tag}\n"
        ));
    }

    if !no_qr {
        out.push_str(&render_qr_compact(url, ansi_colors)?);
    }

    out.push_str(&format!("Mobile URL: {url}\n"));

    if loopback_warning {
        out.push_str(
            "Warning: No LAN IPv4 detected; bound to localhost (phone access requires --host <lan-ip> or Tailscale).\n",
        );
    }

    if ansi_colors {
        out.push_str("\x1b[2m────────────────────────────────────────────────────────────\x1b[0m\n");
    } else {
        out.push_str("------------------------------------------------------------\n");
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_compact_half_block_qr_with_expected_geometry() {
        let url = "http://192.168.1.42:8787/?token=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let plain = render_qr_compact(url, false).expect("QR should render");
        let lines: Vec<&str> = plain.lines().collect();

        // Version 5 QR (37x37) + 4 quiet-zone modules = 41 -> ceil(41 / 2) = 21 lines.
        assert!(lines.len() >= 15 && lines.len() <= 26);

        let expected_width = lines[0].chars().count();
        for line in &lines {
            assert_eq!(line.chars().count(), expected_width);
            assert!(line
                .chars()
                .all(|c| matches!(c, '█' | '▀' | '▄' | ' ')));
        }

        // Top and bottom rows should contain the quiet zone boundary cleanly.
        assert!(lines[0].chars().all(|c| c == ' '));
    }

    #[test]
    fn ansi_mode_wraps_rows_with_black_on_white_reset() {
        let rendered = render_qr_compact("http://127.0.0.1:8080/?token=test", true)
            .expect("ANSI QR should render");
        for line in rendered.lines() {
            assert!(line.starts_with("\x1b[30;107m"));
            assert!(line.ends_with("\x1b[0m"));
        }
    }

    #[test]
    fn no_qr_banner_prints_url_only() {
        let banner = render_startup_banner(
            "http://192.168.1.5:8080/?token=abc",
            "claude",
            true,
            true,
            false,
            false,
        )
        .expect("banner should render");
        assert!(banner.contains("Mobile URL: http://192.168.1.5:8080/?token=abc"));
        assert!(banner.contains("[read-only]"));
        assert!(!banner.contains('█'));
    }
}
