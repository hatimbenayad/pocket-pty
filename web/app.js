(() => {
  "use strict";

  const MAX_HISTORY_LINES = 1500;
  const QUICK_SEQS = {
    enter: { seq: "\r", label: "Enter" },
    esc: { seq: "\x1b", label: "Esc" },
    ctrl_c: { seq: "\x03", label: "Ctrl+C" },
    up: { seq: "\x1b[A", label: "Up" },
    down: { seq: "\x1b[B", label: "Down" },
  };

  // Standard 16-color palette tuned for dark monochrome readability.
  const ANSI_16 = [
    "#18181b", "#ef4444", "#22c55e", "#eab308",
    "#3b82f6", "#a855f7", "#06b6d4", "#e4e4e7",
    "#52525b", "#f87171", "#4ade80", "#facc15",
    "#60a5fa", "#c084fc", "#22d3ee", "#ffffff",
  ];

  function xterm256ToHex(n) {
    if (n < 0 || n > 255) return null;
    if (n < 16) return ANSI_16[n];
    if (n >= 232) {
      const v = 8 + (n - 232) * 10;
      return `rgb(${v},${v},${v})`;
    }
    const idx = n - 16;
    const r = Math.floor(idx / 36);
    const g = Math.floor((idx % 36) / 6);
    const b = idx % 6;
    const steps = [0, 95, 135, 175, 215, 255];
    return `rgb(${steps[r]},${steps[g]},${steps[b]})`;
  }

  function escapeHtml(str) {
    return str
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  /**
   * Lightweight stateful ANSI-to-HTML line renderer.
   * Supports 16/256/24-bit colors, bold/dim/italic/underline/inverse,
   * carriage-return line overwrites (\r), backspace (\b), and EL/ED erases.
   */
  class AnsiTerminalView {
    constructor(historyEl, activeEl) {
      this.historyEl = historyEl;
      this.activeEl = activeEl;
      this.reset();
    }

    reset() {
      this.escState = "normal";
      this.csiBuf = "";
      this.style = this.defaultStyle();
      this.cells = [];
      this.cursor = 0;
      this.historyEl.innerHTML = "";
      this.activeEl.innerHTML = "";
    }

    defaultStyle() {
      return {
        fg: null,
        bg: null,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        inverse: false,
      };
    }

    cloneStyle() {
      return { ...this.style };
    }

    write(text) {
      if (!text) return;
      const committedLines = [];

      for (let i = 0; i < text.length; i++) {
        const ch = text[i];
        const code = text.charCodeAt(i);

        switch (this.escState) {
          case "normal":
            if (code === 0x1b) {
              this.escState = "esc";
            } else if (ch === "\n") {
              committedLines.push(this.renderCells(this.cells));
              this.cells = [];
              this.cursor = 0;
            } else if (ch === "\r") {
              this.cursor = 0;
            } else if (code === 0x08) {
              if (this.cursor > 0) this.cursor -= 1;
            } else if (ch === "\t") {
              const spaces = 4 - (this.cursor % 4);
              for (let s = 0; s < spaces; s++) this.putChar(" ");
            } else if (code >= 0x20 && code !== 0x7f) {
              this.putChar(ch);
            }
            break;

          case "esc":
            if (ch === "[") {
              this.csiBuf = "";
              this.escState = "csi";
            } else if (ch === "]") {
              this.escState = "osc";
            } else if (ch === "P" || ch === "X" || ch === "^" || ch === "_") {
              this.escState = "dcs";
            } else if (ch === "(" || ch === ")" || ch === "*" || ch === "+") {
              this.escState = "charset";
            } else {
              this.escState = "normal";
            }
            break;

          case "csi":
            if (code >= 0x40 && code <= 0x7e) {
              this.handleCsi(ch, this.csiBuf, committedLines);
              this.csiBuf = "";
              this.escState = "normal";
            } else if (this.csiBuf.length < 48) {
              this.csiBuf += ch;
            }
            break;

          case "osc":
            if (code === 0x07) {
              this.escState = "normal";
            } else if (code === 0x1b) {
              this.escState = "osc_esc";
            }
            break;

          case "osc_esc":
            this.escState = ch === "\\" ? "normal" : "osc";
            break;

          case "dcs":
            if (code === 0x1b) this.escState = "dcs_esc";
            break;

          case "dcs_esc":
            this.escState = ch === "\\" ? "normal" : "dcs";
            break;

          case "charset":
            this.escState = "normal";
            break;
        }
      }

      if (committedLines.length > 0) {
        const frag = document.createDocumentFragment();
        for (const html of committedLines) {
          const div = document.createElement("div");
          div.className = "term-line";
          div.innerHTML = html;
          frag.appendChild(div);
        }
        this.historyEl.appendChild(frag);
        while (this.historyEl.childElementCount > MAX_HISTORY_LINES) {
          this.historyEl.firstElementChild.remove();
        }
      }

      this.activeEl.innerHTML = this.renderCells(this.cells);
    }

    putChar(ch) {
      const cell = { ch, style: this.cloneStyle() };
      if (this.cursor < this.cells.length) {
        this.cells[this.cursor] = cell;
      } else {
        while (this.cells.length < this.cursor) {
          this.cells.push({ ch: " ", style: this.defaultStyle() });
        }
        if (this.cells.length < 2048) {
          this.cells.push(cell);
        }
      }
      this.cursor += 1;
    }

    handleCsi(finalCh, params, committedLines) {
      if (finalCh === "m") {
        this.applySgr(params);
        return;
      }
      if (finalCh === "K") {
        const mode = params === "" ? 0 : parseInt(params, 10) || 0;
        if (mode === 0) {
          this.cells.length = Math.min(this.cells.length, this.cursor);
        } else if (mode === 1) {
          for (let i = 0; i < Math.min(this.cursor, this.cells.length); i++) {
            this.cells[i] = { ch: " ", style: this.defaultStyle() };
          }
        } else if (mode === 2) {
          this.cells = [];
          this.cursor = 0;
        }
        return;
      }
      if (finalCh === "J") {
        const mode = parseInt(params, 10) || 0;
        if (mode === 2 || mode === 3) {
          committedLines.length = 0;
          this.historyEl.innerHTML = "";
          this.cells = [];
          this.cursor = 0;
        }
        return;
      }
      if (finalCh === "C") {
        const n = Math.min(parseInt(params, 10) || 1, 120);
        this.cursor = Math.min(this.cursor + n, 2048);
        return;
      }
      if (finalCh === "D") {
        const n = parseInt(params, 10) || 1;
        this.cursor = Math.max(0, this.cursor - n);
        return;
      }
      if (finalCh === "G") {
        const col = Math.max(1, parseInt(params, 10) || 1);
        this.cursor = Math.min(col - 1, 2048);
      }
    }

    applySgr(rawParams) {
      const parts = rawParams === "" ? [0] : rawParams.split(";").map((p) => (p === "" ? 0 : parseInt(p, 10)));
      for (let i = 0; i < parts.length; i++) {
        const p = parts[i];
        if (Number.isNaN(p)) continue;

        if (p === 0) {
          this.style = this.defaultStyle();
        } else if (p === 1) {
          this.style.bold = true;
        } else if (p === 2) {
          this.style.dim = true;
        } else if (p === 3) {
          this.style.italic = true;
        } else if (p === 4) {
          this.style.underline = true;
        } else if (p === 7) {
          this.style.inverse = true;
        } else if (p === 22) {
          this.style.bold = false;
          this.style.dim = false;
        } else if (p === 23) {
          this.style.italic = false;
        } else if (p === 24) {
          this.style.underline = false;
        } else if (p === 27) {
          this.style.inverse = false;
        } else if (p >= 30 && p <= 37) {
          this.style.fg = ANSI_16[p - 30];
        } else if (p === 39) {
          this.style.fg = null;
        } else if (p >= 40 && p <= 47) {
          this.style.bg = ANSI_16[p - 40];
        } else if (p === 49) {
          this.style.bg = null;
        } else if (p >= 90 && p <= 97) {
          this.style.fg = ANSI_16[p - 90 + 8];
        } else if (p >= 100 && p <= 107) {
          this.style.bg = ANSI_16[p - 100 + 8];
        } else if (p === 38 || p === 48) {
          const isFg = p === 38;
          const mode = parts[i + 1];
          if (mode === 5 && i + 2 < parts.length) {
            const color = xterm256ToHex(parts[i + 2]);
            if (isFg) this.style.fg = color;
            else this.style.bg = color;
            i += 2;
          } else if (mode === 2 && i + 4 < parts.length) {
            const r = Math.max(0, Math.min(255, parts[i + 2] || 0));
            const g = Math.max(0, Math.min(255, parts[i + 3] || 0));
            const b = Math.max(0, Math.min(255, parts[i + 4] || 0));
            const color = `rgb(${r},${g},${b})`;
            if (isFg) this.style.fg = color;
            else this.style.bg = color;
            i += 4;
          }
        }
      }
    }

    styleKey(s) {
      return `${s.fg || ""}|${s.bg || ""}|${s.bold ? 1 : 0}${s.dim ? 1 : 0}${s.italic ? 1 : 0}${s.underline ? 1 : 0}${s.inverse ? 1 : 0}`;
    }

    renderCells(cells) {
      if (cells.length === 0) return "";
      let html = "";
      let runText = "";
      let runStyle = null;
      let runKey = null;

      const flush = () => {
        if (!runText) return;
        const escaped = escapeHtml(runText);
        const s = runStyle;
        const classes = [];
        if (s.bold) classes.push("ansi-bold");
        if (s.dim) classes.push("ansi-dim");
        if (s.italic) classes.push("ansi-italic");
        if (s.underline) classes.push("ansi-underline");

        let fg = s.fg;
        let bg = s.bg;
        if (s.inverse) {
          fg = s.bg || "#09090b";
          bg = s.fg || "#f4f4f5";
        }

        const css = [];
        if (fg) css.push(`color:${fg}`);
        if (bg) css.push(`background:${bg}`);

        if (classes.length === 0 && css.length === 0) {
          html += escaped;
        } else {
          const clsAttr = classes.length ? ` class="${classes.join(" ")}"` : "";
          const styAttr = css.length ? ` style="${css.join(";")}"` : "";
          html += `<span${clsAttr}${styAttr}>${escaped}</span>`;
        }
        runText = "";
      };

      for (let i = 0; i < cells.length; i++) {
        const cell = cells[i];
        const key = this.styleKey(cell.style);
        if (key !== runKey) {
          flush();
          runKey = key;
          runStyle = cell.style;
        }
        runText += cell.ch;
      }
      flush();
      return html;
    }
  }

  // DOM references
  const cmdLabelEl = document.getElementById("cmd-label");
  const readonlyPillEl = document.getElementById("readonly-pill");
  const statusPillEl = document.getElementById("status-pill");
  const statusTextEl = document.getElementById("status-text");
  const alertBannerEl = document.getElementById("alert-banner");
  const alertPromptEl = document.getElementById("alert-prompt");
  const alertDismissEl = document.getElementById("alert-dismiss");
  const termWrapEl = document.getElementById("terminal-wrap");
  const termHistoryEl = document.getElementById("terminal-history");
  const termActiveEl = document.getElementById("terminal-active");
  const scrollBottomBtn = document.getElementById("scroll-bottom-btn");
  const toastEl = document.getElementById("toast");
  const dockEl = document.getElementById("dock");
  const controlsPanelEl = document.getElementById("controls-panel");
  const readonlyFooterEl = document.getElementById("readonly-footer");
  const approveBtn = document.getElementById("btn-approve");
  const rejectBtn = document.getElementById("btn-reject");
  const composerForm = document.getElementById("composer");
  const promptInput = document.getElementById("prompt-input");
  const sendBtn = document.getElementById("btn-send");
  const keyButtons = Array.from(document.querySelectorAll(".key-btn"));

  const terminalView = new AnsiTerminalView(termHistoryEl, termActiveEl);

  const token = new URLSearchParams(window.location.search).get("token") || "";
  let ws = null;
  let reconnectDelay = 600;
  let reconnectTimer = null;
  let pingTimer = null;
  let toastTimer = null;
  let autoScroll = true;
  let isReadOnly = false;
  let sessionExited = false;

  function setStatus(state, label) {
    statusPillEl.className = `status-pill status-${state}`;
    statusTextEl.textContent = label;
  }

  function showToast(message) {
    toastEl.textContent = message;
    toastEl.classList.remove("hidden");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      toastEl.classList.add("hidden");
    }, 1800);
  }

  function vibrate(pattern) {
    try {
      if (typeof navigator !== "undefined" && typeof navigator.vibrate === "function") {
        navigator.vibrate(pattern);
      }
    } catch (_) {
      // Ignore browsers that disallow vibrate before gesture.
    }
  }

  function setControlsEnabled(enabled) {
    const active = enabled && !isReadOnly && !sessionExited;
    approveBtn.disabled = !active;
    rejectBtn.disabled = !active;
    promptInput.disabled = !active;
    sendBtn.disabled = !active;
    for (const btn of keyButtons) {
      btn.disabled = !active;
    }
  }

  function applyReadOnly(readOnly) {
    isReadOnly = Boolean(readOnly);
    readonlyPillEl.classList.toggle("hidden", !isReadOnly);
    controlsPanelEl.classList.toggle("hidden", isReadOnly);
    readonlyFooterEl.classList.toggle("hidden", !isReadOnly);
  }

  function setWaitingState(prompt) {
    if (prompt) {
      alertPromptEl.textContent = prompt;
      alertBannerEl.classList.remove("hidden");
      dockEl.classList.add("is-waiting");
      document.title = "● Waiting for input — pocket-pty";
      vibrate([120, 60, 120]);
    } else {
      alertBannerEl.classList.add("hidden");
      dockEl.classList.remove("is-waiting");
      document.title = "pocket-pty";
    }
  }

  function isNearBottom() {
    return termWrapEl.scrollHeight - termWrapEl.scrollTop - termWrapEl.clientHeight < 48;
  }

  function scrollToBottom() {
    termWrapEl.scrollTop = termWrapEl.scrollHeight;
    autoScroll = true;
    scrollBottomBtn.classList.add("hidden");
  }

  termWrapEl.addEventListener("scroll", () => {
    autoScroll = isNearBottom();
    scrollBottomBtn.classList.toggle("hidden", autoScroll);
  });

  scrollBottomBtn.addEventListener("click", scrollToBottom);

  alertDismissEl.addEventListener("click", () => {
    setWaitingState(null);
  });

  function sendInput(data, feedbackLabel) {
    if (isReadOnly || sessionExited) return;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      showToast("Reconnecting…");
      return;
    }
    ws.send(JSON.stringify({ type: "input", data }));
    vibrate(18);
    setWaitingState(null);
    if (feedbackLabel) {
      showToast(feedbackLabel);
    }
  }

  approveBtn.addEventListener("click", () => {
    sendInput("y\r", "Sent Approve (y ↵)");
  });

  rejectBtn.addEventListener("click", () => {
    sendInput("n\r", "Sent Reject (n ↵)");
  });

  for (const btn of keyButtons) {
    btn.addEventListener("click", () => {
      const entry = QUICK_SEQS[btn.dataset.seq];
      if (entry) {
        sendInput(entry.seq, `Sent ${entry.label}`);
      }
    });
  }

  composerForm.addEventListener("submit", (ev) => {
    ev.preventDefault();
    const text = promptInput.value;
    if (!text) {
      sendInput("\r", "Sent Enter");
      return;
    }
    sendInput(`${text}\r`, "Prompt sent");
    promptInput.value = "";
  });

  function handleMessage(msg) {
    switch (msg.type) {
      case "init":
        cmdLabelEl.textContent = msg.command || "session";
        cmdLabelEl.title = msg.command || "";
        applyReadOnly(msg.read_only);
        sessionExited = Boolean(msg.exited);
        terminalView.reset();
        if (msg.buffer) {
          terminalView.write(msg.buffer);
        }
        if (msg.waiting_prompt) {
          setWaitingState(msg.waiting_prompt);
        } else {
          setWaitingState(null);
        }
        if (sessionExited) {
          const codeLabel = typeof msg.exit_code === "number" ? `Exited (${msg.exit_code})` : "Exited";
          setStatus("exited", codeLabel);
          setControlsEnabled(false);
        } else {
          setStatus("connected", "Connected");
          setControlsEnabled(true);
        }
        scrollToBottom();
        break;

      case "output":
        if (msg.data) {
          terminalView.write(msg.data);
          if (autoScroll) {
            termWrapEl.scrollTop = termWrapEl.scrollHeight;
          }
        }
        break;

      case "waiting_for_input":
        setWaitingState(msg.prompt || "Agent paused waiting for input");
        break;

      case "input_resumed":
        setWaitingState(null);
        break;

      case "exit": {
        sessionExited = true;
        setWaitingState(null);
        const codeLabel = typeof msg.code === "number" ? `Exited (${msg.code})` : "Exited";
        setStatus("exited", codeLabel);
        setControlsEnabled(false);
        showToast(`Process ${codeLabel.toLowerCase()}`);
        break;
      }

      case "error":
        if (msg.message) {
          showToast(msg.message);
        }
        break;

      case "pong":
        break;
    }
  }

  function scheduleReconnect() {
    if (sessionExited) return;
    setStatus("connecting", "Reconnecting…");
    setControlsEnabled(false);
    clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(() => {
      connect();
    }, reconnectDelay);
    reconnectDelay = Math.min(reconnectDelay * 1.8, 5000);
  }

  function connect() {
    clearTimeout(reconnectTimer);
    clearInterval(pingTimer);

    if (!token) {
      setStatus("exited", "Missing token");
      setControlsEnabled(false);
      return;
    }

    const wsProto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const url = `${wsProto}//${window.location.host}/ws?token=${encodeURIComponent(token)}`;

    setStatus("connecting", "Connecting…");
    setControlsEnabled(false);

    try {
      ws = new WebSocket(url);
    } catch (_) {
      scheduleReconnect();
      return;
    }

    ws.addEventListener("open", () => {
      reconnectDelay = 600;
      setStatus("connected", "Connected");
      pingTimer = setInterval(() => {
        if (ws && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "ping" }));
        }
      }, 20000);
    });

    ws.addEventListener("message", (event) => {
      try {
        const msg = JSON.parse(event.data);
        handleMessage(msg);
      } catch (_) {
        // Ignore malformed non-JSON messages.
      }
    });

    ws.addEventListener("close", () => {
      clearInterval(pingTimer);
      scheduleReconnect();
    });

    ws.addEventListener("error", () => {
      // `close` event handles backoff reconnect.
    });
  }

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && !sessionExited) {
      if (!ws || ws.readyState === WebSocket.CLOSED) {
        reconnectDelay = 600;
        connect();
      }
    }
  });

  connect();
})();
