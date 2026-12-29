use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Maximum number of recent sanitized terminal lines retained for prompt inspection.
const MAX_HISTORY_LINES: usize = 24;

/// Maximum length of a single line inspected for confirmation prompts.
const MAX_PROMPT_LINE_CHARS: usize = 300;

/// Events emitted by [`InputDetector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectorEvent {
    /// PTY output went idle after a prompt-like line was detected.
    WaitingForInput { prompt: String },
    /// Output or user input resumed after a waiting-for-input alert.
    InputResumed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscState {
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
    Dcs,
    DcsEsc,
    Charset,
}

/// Stateful ANSI-stripping terminal tail tracker and heuristic "Waiting for Input" detector.
pub struct InputDetector {
    idle_threshold: Duration,
    esc_state: EscState,
    csi_params: String,
    lines: VecDeque<String>,
    current_chars: Vec<char>,
    cursor: usize,
    last_output_at: Option<Instant>,
    alerted_for_idle: bool,
    waiting_prompt: Option<String>,
}

impl InputDetector {
    /// Creates a new detector with the specified idle silence threshold.
    pub fn new(idle_threshold: Duration) -> Self {
        Self {
            idle_threshold,
            esc_state: EscState::Normal,
            csi_params: String::new(),
            lines: VecDeque::with_capacity(MAX_HISTORY_LINES),
            current_chars: Vec::new(),
            cursor: 0,
            last_output_at: None,
            alerted_for_idle: false,
            waiting_prompt: None,
        }
    }

    /// Returns the currently active waiting prompt, if any.
    pub fn waiting_prompt(&self) -> Option<String> {
        self.waiting_prompt.clone()
    }

    /// Ingests raw PTY output bytes (potentially split mid-escape-sequence across reads).
    ///
    /// Returns [`DetectorEvent::InputResumed`] if the detector was in a waiting state and
    /// meaningful output resumed.
    pub fn feed(&mut self, bytes: &[u8], now: Instant) -> Option<DetectorEvent> {
        let text = String::from_utf8_lossy(bytes);
        let mut saw_meaningful = false;

        for ch in text.chars() {
            match self.esc_state {
                EscState::Normal => match ch {
                    '\x1b' => self.esc_state = EscState::Esc,
                    '\n' => {
                        self.commit_current_line();
                        saw_meaningful = true;
                    }
                    '\r' => {
                        self.cursor = 0;
                    }
                    '\x08' => {
                        self.cursor = self.cursor.saturating_sub(1);
                    }
                    '\t' => {
                        self.put_char(' ');
                        saw_meaningful = true;
                    }
                    c if !c.is_control() => {
                        self.put_char(c);
                        if !c.is_whitespace() {
                            saw_meaningful = true;
                        }
                    }
                    _ => {}
                },
                EscState::Esc => match ch {
                    '[' => {
                        self.csi_params.clear();
                        self.esc_state = EscState::Csi;
                    }
                    ']' => self.esc_state = EscState::Osc,
                    'P' | 'X' | '^' | '_' => self.esc_state = EscState::Dcs,
                    '(' | ')' | '*' | '+' => self.esc_state = EscState::Charset,
                    _ => self.esc_state = EscState::Normal,
                },
                EscState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.handle_csi(ch);
                        self.csi_params.clear();
                        self.esc_state = EscState::Normal;
                    } else if self.csi_params.len() < 32 {
                        self.csi_params.push(ch);
                    }
                }
                EscState::Osc => match ch {
                    '\x07' => self.esc_state = EscState::Normal,
                    '\x1b' => self.esc_state = EscState::OscEsc,
                    _ => {}
                },
                EscState::OscEsc => {
                    self.esc_state = if ch == '\\' {
                        EscState::Normal
                    } else {
                        EscState::Osc
                    };
                }
                EscState::Dcs => {
                    if ch == '\x1b' {
                        self.esc_state = EscState::DcsEsc;
                    }
                }
                EscState::DcsEsc => {
                    self.esc_state = if ch == '\\' {
                        EscState::Normal
                    } else {
                        EscState::Dcs
                    };
                }
                EscState::Charset => {
                    self.esc_state = EscState::Normal;
                }
            }
        }

        if saw_meaningful {
            self.last_output_at = Some(now);
            self.alerted_for_idle = false;
            if self.waiting_prompt.take().is_some() {
                // Previous prompt has been superseded by new output; prevent stale lines
                // from re-triggering the old prompt if the new command runs quietly.
                let keep_last = self.lines.pop_back();
                self.lines.clear();
                if let Some(last) = keep_last {
                    if !is_strong_prompt_line(&last) {
                        self.lines.push_back(last);
                    }
                }
                return Some(DetectorEvent::InputResumed);
            }
        }

        None
    }

    /// Records that user input (from desktop or mobile) was sent to the PTY.
    ///
    /// Dismisses any active waiting alert and suppresses re-alerting until fresh output arrives.
    pub fn mark_input_sent(&mut self) -> Option<DetectorEvent> {
        self.alerted_for_idle = true;
        // Clear already-answered prompt history so subsequent quiet output does not re-match it.
        self.lines.clear();
        self.current_chars.clear();
        self.cursor = 0;
        if self.waiting_prompt.take().is_some() {
            Some(DetectorEvent::InputResumed)
        } else {
            None
        }
    }

    /// Evaluates whether the PTY has been idle long enough after a prompt-like line.
    pub fn poll(&mut self, now: Instant) -> Option<DetectorEvent> {
        if self.alerted_for_idle || self.waiting_prompt.is_some() {
            return None;
        }
        let last = self.last_output_at?;
        if now.saturating_duration_since(last) < self.idle_threshold {
            return None;
        }

        self.alerted_for_idle = true;
        if let Some(prompt) = self.detect_prompt_in_tail() {
            self.waiting_prompt = Some(prompt.clone());
            Some(DetectorEvent::WaitingForInput { prompt })
        } else {
            None
        }
    }

    fn put_char(&mut self, ch: char) {
        if self.cursor < self.current_chars.len() {
            self.current_chars[self.cursor] = ch;
        } else {
            while self.current_chars.len() < self.cursor {
                self.current_chars.push(' ');
            }
            if self.current_chars.len() < 1024 {
                self.current_chars.push(ch);
            }
        }
        self.cursor += 1;
    }

    fn handle_csi(&mut self, final_byte: char) {
        match final_byte {
            // Erase in Line (EL): \x1b[K, \x1b[0K, \x1b[2K
            'K' => match self.csi_params.as_str() {
                "" | "0" => self.current_chars.truncate(self.cursor),
                "2" => {
                    self.current_chars.clear();
                    self.cursor = 0;
                }
                _ => {}
            },
            // Erase in Display (ED): \x1b[2J or \x1b[3J
            'J' => {
                if self.csi_params == "2" || self.csi_params == "3" {
                    self.lines.clear();
                    self.current_chars.clear();
                    self.cursor = 0;
                }
            }
            // Cursor Forward (CUF): spaces in TUI layouts often use \x1b[nC
            'C' => {
                let count = self.csi_params.parse::<usize>().unwrap_or(1).min(80);
                self.cursor = (self.cursor + count).min(1024);
            }
            // Cursor Position (CUP) / Next Line: commit current line cleanly
            'H' | 'f' | 'E' if !self.current_chars.is_empty() => {
                self.commit_current_line();
            }
            _ => {}
        }
    }

    fn commit_current_line(&mut self) {
        let line: String = self.current_chars.iter().collect();
        let trimmed = line.trim().to_string();
        if self.lines.len() >= MAX_HISTORY_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(trimmed);
        self.current_chars.clear();
        self.cursor = 0;
    }

    /// Returns the most recent non-empty sanitized lines (oldest to newest).
    fn recent_non_empty_lines(&self, limit: usize) -> Vec<String> {
        let mut collected = Vec::new();

        let current: String = self.current_chars.iter().collect();
        let current_trimmed = current.trim();
        if !current_trimmed.is_empty() {
            collected.push(current_trimmed.to_string());
        }

        for line in self.lines.iter().rev() {
            if collected.len() >= limit {
                break;
            }
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                collected.push(trimmed.to_string());
            }
        }

        collected.reverse();
        collected
    }

    fn detect_prompt_in_tail(&self) -> Option<String> {
        let tail = self.recent_non_empty_lines(5);
        if tail.is_empty() {
            return None;
        }

        // 1. Most recent non-empty line is itself an explicit confirmation/approval prompt.
        let last = tail.last()?;
        if is_strong_prompt_line(last) {
            return Some(last.clone());
        }

        // 2. Multiline TUI approval menus (e.g. Claude Code / Codex):
        //    "Do you want to allow this bash command?"
        //    "  npm test"
        //    "❯ 1. Yes"
        //    "  2. No"
        if tail.iter().any(|l| is_tui_choice_cue(l)) {
            if let Some(strong) = tail.iter().rev().find(|l| is_strong_prompt_line(l)) {
                return Some(strong.clone());
            }
            if let Some(question) = tail.iter().rev().find(|l| l.ends_with('?')) {
                return Some(question.clone());
            }
            if let Some(cue) = tail.iter().rev().find(|l| is_tui_choice_cue(l)) {
                return Some(cue.clone());
            }
        }

        // 3. Short trailing input cue (e.g. bare ">" or "❯") immediately below a strong prompt.
        if matches!(last.as_str(), ">" | "❯" | "?" | ":") && tail.len() >= 2 {
            let prev = &tail[tail.len() - 2];
            if is_strong_prompt_line(prev) {
                return Some(prev.clone());
            }
        }

        None
    }
}

/// Strips ANSI escape sequences from a standalone string.
#[cfg(test)]
pub fn strip_ansi(input: &str) -> String {
    let mut det = InputDetector::new(Duration::from_secs(1));
    det.feed(input.as_bytes(), Instant::now());
    let mut parts: Vec<String> = det.lines.into_iter().collect();
    let cur: String = det.current_chars.into_iter().collect();
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts.join("\n")
}

/// Evaluates whether a single sanitized line looks like an interactive approval/confirmation prompt.
pub fn is_strong_prompt_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_PROMPT_LINE_CHARS {
        return false;
    }

    let lower = trimmed.to_ascii_lowercase();

    // 1. Explicit yes/no confirmation tokens.
    const YES_NO_TOKENS: &[&str] = &[
        "[y/n]",
        "(y/n)",
        "[yes/no]",
        "(yes/no)",
        "[y/n/a]",
        "[y/n/q]",
        "y/n?",
        "y/n:",
        "(y/n/a)",
    ];
    if YES_NO_TOKENS.iter().any(|pat| lower.contains(pat)) {
        return true;
    }

    // 2. Direct confirmation phrases.
    const DIRECT_PHRASES: &[&str] = &[
        "continue?",
        "proceed?",
        "confirm?",
        "approve?",
        "execute?",
        "run command?",
        "overwrite?",
        "are you sure",
        "press enter",
        "hit enter",
        "press return",
        "press any key",
        "waiting for input",
        "waiting for approval",
        "waiting for confirmation",
    ];
    if DIRECT_PHRASES.iter().any(|pat| lower.contains(pat)) {
        return true;
    }

    // 3. Question prompts common in coding agents.
    if lower.contains("do you want to") || lower.contains("would you like to") {
        return true;
    }

    // 4. Contextual coding-agent permission/approval lines ("Allow ...", "Approve ...", "Permission ...").
    let has_prompt_framing = lower.ends_with('?')
        || lower.ends_with(':')
        || lower.contains("once")
        || lower.contains("always")
        || lower.contains("session")
        || lower.contains("command")
        || lower.contains("bash")
        || lower.contains("shell")
        || lower.contains("tool")
        || lower.contains("edit")
        || lower.contains("write")
        || lower.contains("read")
        || lower.contains("run")
        || lower.contains("access")
        || lower.contains("required")
        || lower.contains("needed")
        || lower.contains("grant")
        || lower.contains("deny")
        || lower.contains("reject")
        || lower.contains("yes");

    if has_prompt_framing
        && (contains_word(&lower, "allow")
            || contains_word(&lower, "approve")
            || contains_word(&lower, "permission"))
    {
        return true;
    }

    false
}

fn is_tui_choice_cue(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.contains("1. yes")
        || lower.contains("1) yes")
        || lower.contains("yes, allow")
        || (lower.starts_with('❯') && (lower.contains("yes") || lower.contains("allow")))
}

fn contains_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_csi_osc_and_handles_carriage_return_overwrites() {
        let raw = "\x1b]0;claude-code\x07\x1b[1;33mLoading...\x1b[0m\r\x1b[2K\x1b[32mAllow bash command? [y/n]\x1b[0m";
        assert_eq!(strip_ansi(raw), "Allow bash command? [y/n]");
    }

    #[test]
    fn handles_split_escape_sequences_across_chunks() {
        let mut det = InputDetector::new(Duration::from_secs(2));
        let t0 = Instant::now();
        det.feed(b"\x1b[38;5;", t0);
        det.feed(b"214mApprove tool call? [Y/n]\x1b[0m", t0);

        assert_eq!(det.poll(t0 + Duration::from_secs(1)), None);
        assert_eq!(
            det.poll(t0 + Duration::from_secs(2)),
            Some(DetectorEvent::WaitingForInput {
                prompt: "Approve tool call? [Y/n]".to_string()
            })
        );
    }

    #[test]
    fn detects_all_common_agent_prompts() {
        let prompts = [
            "Allow bash command? [y/n]",
            "Continue? (y/N)",
            "Do you want to run `cargo test`?",
            "Permission required to edit src/main.rs",
            "Approve changes to package.json?",
            "Press Enter to continue",
            "Would you like to apply this patch?",
            "Proceed? [Y/n]",
        ];

        for prompt in prompts {
            assert!(
                is_strong_prompt_line(prompt),
                "expected prompt match for: {prompt}"
            );
        }
    }

    #[test]
    fn does_not_false_positive_on_normal_build_logs() {
        let normal_lines = [
            "Compiling pocket-pty v0.1.0 (C:\\Users\\dev\\pocket-pty)",
            "Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.42s",
            "test result: ok. 18 passed; 0 failed; 0 ignored",
            "INFO server listening on http://192.168.1.42:8787",
        ];

        for line in normal_lines {
            assert!(
                !is_strong_prompt_line(line),
                "unexpected false positive for: {line}"
            );
        }
    }

    #[test]
    fn detects_claude_style_multiline_tui_prompt() {
        let mut det = InputDetector::new(Duration::from_secs(4));
        let t0 = Instant::now();
        det.feed(
            b"Do you want to allow this bash command?\r\n  npm test\r\n\xe2\x9d\xaf 1. Yes\r\n  2. No\r\n",
            t0,
        );

        let ev = det.poll(t0 + Duration::from_secs(4));
        assert_eq!(
            ev,
            Some(DetectorEvent::WaitingForInput {
                prompt: "Do you want to allow this bash command?".to_string()
            })
        );
    }

    #[test]
    fn emits_resumed_when_output_or_input_arrives() {
        let mut det = InputDetector::new(Duration::from_secs(3));
        let t0 = Instant::now();
        det.feed(b"Continue? [y/n] ", t0);

        assert!(matches!(
            det.poll(t0 + Duration::from_secs(3)),
            Some(DetectorEvent::WaitingForInput { .. })
        ));
        // Does not duplicate alert on subsequent polls.
        assert_eq!(det.poll(t0 + Duration::from_secs(6)), None);

        // Input sent clears waiting state.
        assert_eq!(det.mark_input_sent(), Some(DetectorEvent::InputResumed));
        assert_eq!(det.waiting_prompt(), None);
        // Should not immediately re-alert on the old prompt before new output arrives.
        assert_eq!(det.poll(t0 + Duration::from_secs(10)), None);

        // Fresh prompt triggers a new alert after idle threshold.
        let t1 = t0 + Duration::from_secs(11);
        det.feed(b"\r\nApprove deploy? [y/n] ", t1);
        assert!(matches!(
            det.poll(t1 + Duration::from_secs(3)),
            Some(DetectorEvent::WaitingForInput { .. })
        ));

        // Fresh non-prompt output also clears waiting state.
        let t2 = t1 + Duration::from_secs(4);
        assert_eq!(
            det.feed(b"\r\nDeploying...\r\n", t2),
            Some(DetectorEvent::InputResumed)
        );
        assert_eq!(det.poll(t2 + Duration::from_secs(10)), None);
    }
}
