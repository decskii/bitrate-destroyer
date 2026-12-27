/* HOLD-LINE 2006 — Shared PBX Console Frontend (Tauri Desktop + Local Web Mode) */

(() => {
  const isTauri = Boolean(window.__TAURI__ && window.__TAURI__.core);
  const isWindows = navigator.userAgent.includes("Windows");

  function pbxFileUrl(filePath, bust = false) {
    const q = `path=${encodeURIComponent(filePath)}${bust ? `&t=${Date.now()}` : ""}`;
    return isWindows ? `http://pbx.localhost/file?${q}` : `pbx://localhost/file?${q}`;
  }

  const HOLD_QUIPS = [
    '"Your call is very important to us. You are currently caller number 47 in the queue."',
    '"All 0 of our audio operators are currently assisting other callers. Please hold..."',
    '"Routing stereo masterpiece through 1998 copper trunk line..."',
    '"Applying 12:1 PBX automatic gain aggression and plastic handset resonance..."',
    '"Squeezing polyphonic music through a 4.75 kbps speech vocoder..."',
    '"Thank you for holding. Your estimated wait time is: yes."',
    '"Injecting authentic 150 Hz mains hum and gentle PSTN line hiss..."',
  ];

  // Authentic DTMF frequency pairs for 3x3 telephone keypad (1-9)
  const DTMF_TONES = [
    [697, 1209], // 1
    [697, 1336], // 2
    [697, 1477], // 3
    [770, 1209], // 4
    [770, 1336], // 5
    [770, 1477], // 6
    [852, 1209], // 7
    [852, 1336], // 8
    [852, 1477], // 9
  ];

  const SIGNAL_LABELS = {
    5: { text: "5/5 CLEAR", cls: "" },
    4: { text: "4/5 BLIPS", cls: "" },
    3: { text: "3/5 CHOPPY", cls: "warn" },
    2: { text: "2/5 ELEVATOR", cls: "warn" },
    1: { text: "1/5 TUNNEL!", cls: "danger" },
  };

  const DEFAULT_SETTINGS = {
    showEngineerRack: false,
    sfxEnabled: true,
    outputMode: "same", // "same" | "folder"
    outputDir: "",
    ffmpegPath: "",
    ffprobePath: "",
  };

  let settings = loadSettings();
  let presets = [];
  let selectedPresetId = "dvla-dwp";
  let signalBars = 5;
  let interruptionPath = null; // desktop path
  let interruptionFile = null; // web File object
  let rackManuallyOpen = true;
  let callerQueue = []; // { id, name, path?, file?, status, error?, result?, originalUrl?, destroyedUrl?, jobId? }
  let activeCallerId = null;
  let isProcessing = false;
  let cancelRequested = false;
  let activeAbortController = null;
  let activeWebJobId = null;
  let webStagePollInterval = null;
  let holdTimerInterval = null;
  let holdSeconds = 0;
  let quipInterval = null;
  let activeChannel = "b"; // "a" = original, "b" = destroyed
  let monitorTrimOffsetSec = 0;
  let monitorWindowSec = 0; // >0 when previewing/trimmed so A & B share the same seek scale
  let waveformDurationSec = 0;
  let waveformStartSec = 0;
  let waveformEndSec = 0;
  let waveformLoadSeq = 0;
  let lastReceiptItem = null;
  let lastModalTrigger = null;
  let analyserNode = null;
  let analyserData = null;
  let audioGraphReady = false;

  // Web Audio Synthesizer for retro PBX SFX
  let audioCtx = null;
  function getAudioCtx() {
    if (!audioCtx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      if (Ctx) audioCtx = new Ctx();
    }
    if (audioCtx && audioCtx.state === "suspended") {
      audioCtx.resume().catch(() => {});
    }
    return audioCtx;
  }

  function playDtmf(index) {
    if (!settings.sfxEnabled) return;
    const ctx = getAudioCtx();
    if (!ctx) return;
    const [f1, f2] = DTMF_TONES[index % DTMF_TONES.length];
    const now = ctx.currentTime;
    const gain = ctx.createGain();
    gain.gain.setValueAtTime(0.06, now);
    gain.gain.exponentialRampToValueAtTime(0.0001, now + 0.11);
    gain.connect(ctx.destination);

    [f1, f2].forEach((freq) => {
      const osc = ctx.createOscillator();
      osc.type = "sine";
      osc.frequency.setValueAtTime(freq, now);
      osc.connect(gain);
      osc.start(now);
      osc.stop(now + 0.11);
    });
  }

  function playReceiverClick() {
    if (!settings.sfxEnabled) return;
    const ctx = getAudioCtx();
    if (!ctx) return;
    const now = ctx.currentTime;
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = "triangle";
    osc.frequency.setValueAtTime(220, now);
    osc.frequency.exponentialRampToValueAtTime(65, now + 0.05);
    gain.gain.setValueAtTime(0.11, now);
    gain.gain.exponentialRampToValueAtTime(0.0001, now + 0.06);
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start(now);
    osc.stop(now + 0.06);
  }

  function playHoldChime() {
    if (!settings.sfxEnabled) return;
    const ctx = getAudioCtx();
    if (!ctx) return;
    const now = ctx.currentTime;
    [
      { f: 523.25, t: 0, d: 0.16 },
      { f: 659.25, t: 0.15, d: 0.24 },
    ].forEach(({ f, t, d }) => {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = "sine";
      osc.frequency.setValueAtTime(f, now + t);
      gain.gain.setValueAtTime(0.07, now + t);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + t + d);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(now + t);
      osc.stop(now + t + d);
    });
  }

  // Transport Layer (Tauri invoke OR Local Web API)
  const api = {
    async getPresets() {
      if (isTauri) return window.__TAURI__.core.invoke("get_presets");
      const r = await fetch("/api/presets");
      if (!r.ok) throw new Error(await r.text());
      return r.json();
    },

    async checkHealth() {
      if (isTauri) {
        return window.__TAURI__.core.invoke("check_health", {
          ffmpegPath: settings.ffmpegPath || null,
          ffprobePath: settings.ffprobePath || null,
        });
      }
      const r = await fetch("/api/health");
      if (!r.ok) throw new Error(await r.text());
      return r.json();
    },

    async pickFiles() {
      if (isTauri) return window.__TAURI__.core.invoke("pick_files");
      return null;
    },

    async expandPaths(paths) {
      if (isTauri) return window.__TAURI__.core.invoke("expand_paths", { paths });
      return paths;
    },

    async pickFolder() {
      if (isTauri) return window.__TAURI__.core.invoke("pick_folder");
      return null;
    },

    async pickInterruptionFile() {
      if (isTauri) return window.__TAURI__.core.invoke("pick_interruption_file");
      return null;
    },

    async destroyCaller(item, options, isPreview = false) {
      if (isTauri) {
        if (isPreview) {
          const result = await window.__TAURI__.core.invoke("preview_file", {
            inputPath: item.path,
            options,
          });
          return {
            result,
            originalUrl: pbxFileUrl(result.input_path, false),
            destroyedUrl: pbxFileUrl(result.output_path, true),
            isPreview: true,
          };
        }
        const outputDir =
          settings.outputMode === "folder" && settings.outputDir.trim()
            ? settings.outputDir.trim()
            : null;
        const result = await window.__TAURI__.core.invoke("destroy_file", {
          inputPath: item.path,
          outputDir,
          options,
        });
        return {
          result,
          originalUrl: pbxFileUrl(result.input_path, false),
          destroyedUrl: pbxFileUrl(result.output_path, true),
          isPreview: false,
        };
      } else {
        const form = new FormData();
        form.append("file", item.file, item.name);
        if (interruptionFile) {
          form.append("interruption", interruptionFile, interruptionFile.name);
        }
        form.append("options", JSON.stringify(options));
        const clientJobId = `web_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
        form.append("client_job_id", clientJobId);
        activeWebJobId = clientJobId;
        const endpoint = isPreview ? "/api/preview" : "/api/destroy";
        activeAbortController = new AbortController();
        let r;
        try {
          r = await fetch(endpoint, {
            method: "POST",
            body: form,
            signal: activeAbortController.signal,
          });
        } finally {
          activeAbortController = null;
          activeWebJobId = null;
        }
        if (!r.ok) {
          let errMsg = await r.text();
          try {
            const parsed = JSON.parse(errMsg);
            errMsg = parsed.error || errMsg;
          } catch {}
          throw new Error(errMsg);
        }
        const data = await r.json();
        return {
          result: data.result,
          jobId: data.job_id,
          originalUrl: `/api/audio/${data.job_id}/original`,
          destroyedUrl: `/api/audio/${data.job_id}/destroyed`,
          isPreview,
        };
      }
    },

    async cancelProcessing() {
      if (isTauri) {
        return window.__TAURI__.core.invoke("cancel_processing").catch(() => {});
      }
      const payload = activeWebJobId ? { job_id: activeWebJobId } : {};
      await fetch("/api/cancel", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      }).catch(() => {});
      if (activeAbortController) {
        activeAbortController.abort();
        activeAbortController = null;
      }
      activeWebJobId = null;
    },

    async saveAs(item) {
      if (isTauri) {
        return window.__TAURI__.core.invoke("save_as_copy", {
          sourcePath: item.result.output_path,
        });
      }
      if (item.jobId) {
        const a = document.createElement("a");
        a.href = `/api/download/${item.jobId}`;
        a.download = "";
        document.body.appendChild(a);
        a.click();
        a.remove();
      }
    },

    async revealInFolder(item) {
      if (isTauri && item.result?.output_path) {
        return window.__TAURI__.core.invoke("reveal_in_folder", {
          path: item.result.output_path,
        });
      }
    },
  };

  // DOM helpers
  const $ = (id) => document.getElementById(id);

  function loadSettings() {
    try {
      const raw = localStorage.getItem("holdline2006_settings");
      if (!raw) return { ...DEFAULT_SETTINGS };
      return { ...DEFAULT_SETTINGS, ...JSON.parse(raw) };
    } catch {
      return { ...DEFAULT_SETTINGS };
    }
  }

  function saveSettings() {
    try {
      localStorage.setItem("holdline2006_settings", JSON.stringify(settings));
    } catch {}
  }

  function formatBytes(b) {
    if (b < 1024) return `${b} B`;
    if (b < 1024 * 1024) return `${(b / 1024).toFixed(1)} KB`;
    return `${(b / (1024 * 1024)).toFixed(2)} MB`;
  }

  function formatTime(sec) {
    if (!Number.isFinite(sec) || sec < 0) return "0:00";
    const m = Math.floor(sec / 60);
    const s = Math.floor(sec % 60);
    return `${m}:${String(s).padStart(2, "0")}`;
  }

  function formatClock(sec) {
    const m = Math.floor(sec / 60);
    const s = sec % 60;
    return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }

  function setLcd(status, message, state = "standby") {
    $("lcd-status").textContent = status;
    if (message !== undefined) $("lcd-message").textContent = message;
    const led = $("hold-led");
    const label = $("hold-label");
    led.className = "hold-led";
    if (state === "hold") {
      led.classList.add("blinking");
      label.textContent = "ON HOLD";
    } else if (state === "done") {
      led.classList.add("done");
      label.textContent = "CONNECTED";
    } else {
      label.textContent = "STANDBY";
    }
  }

  function startHoldTimer() {
    stopHoldTimer();
    holdSeconds = 0;
    $("lcd-timer").textContent = "00:00";
    holdTimerInterval = setInterval(() => {
      holdSeconds += 1;
      $("lcd-timer").textContent = formatClock(holdSeconds);
    }, 1000);
    let qIdx = 0;
    $("lcd-message").textContent = HOLD_QUIPS[0];
    quipInterval = setInterval(() => {
      qIdx = (qIdx + 1) % HOLD_QUIPS.length;
      $("lcd-message").textContent = HOLD_QUIPS[qIdx];
    }, 2800);
  }

  function stopHoldTimer() {
    if (holdTimerInterval) clearInterval(holdTimerInterval);
    if (quipInterval) clearInterval(quipInterval);
    holdTimerInterval = null;
    quipInterval = null;
  }

  function updateRackVisibility() {
    const enabled = Boolean(settings.showEngineerRack);
    $("rack-wrapper").classList.toggle("hidden", !enabled);
    const open = enabled && rackManuallyOpen;
    $("rack-body").classList.toggle("hidden", !open);
    $("btn-toggle-rack").setAttribute("aria-expanded", String(open));
    $("rack-chevron").textContent = open ? "▲ COLLAPSE" : "▼ EXPAND";
  }

  function syncMuteUi() {
    $("mute-icon").textContent = settings.sfxEnabled ? "SFX ON" : "MUTED";
    $("btn-mute").classList.toggle("muted-on", !settings.sfxEnabled);
    $("set-sfx").checked = settings.sfxEnabled;
  }

  function renderPresets() {
    const grid = $("preset-grid");
    grid.textContent = "";
    presets.forEach((p, idx) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `preset-key${p.id === selectedPresetId ? " active" : ""}`;

      const top = document.createElement("div");
      top.className = "preset-key-top";
      const titleSpan = document.createElement("span");
      titleSpan.textContent = `[${idx + 1}] ${p.label.toUpperCase()}`;
      const rateSpan = document.createElement("span");
      rateSpan.className = "preset-key-rate";
      rateSpan.textContent = p.mp3_bitrate;
      top.append(titleSpan, rateSpan);

      const tag = document.createElement("div");
      tag.className = "preset-key-tag";
      tag.textContent = p.tagline;

      btn.append(top, tag);
      btn.addEventListener("click", () => {
        playDtmf(idx);
        selectedPresetId = p.id;
        applyPresetToRack(p);
        renderPresets();
        updateLcdPresetInfo();
      });
      grid.appendChild(btn);
    });
  }

  function applyPresetToRack(p) {
    $("adv-format").value = "mp3";
    $("adv-bitrate").value = p.mp3_bitrate;
    $("adv-g726").value = String(p.g726_bits);
    $("adv-amr").value = p.amr_bitrate;
    $("adv-overdrive").value = String(p.overdrive_db);
    $("val-overdrive").textContent = `${p.overdrive_db >= 0 ? "+" : ""}${Number(p.overdrive_db).toFixed(1)} dB`;
    $("adv-crush").value = String(p.crush_bits);
    $("val-crush").textContent = `${p.crush_bits} bits`;
    $("adv-gsm").checked = Boolean(p.use_gsm);
    $("adv-no-hiss").checked = p.hiss_amplitude <= 0;
    $("adv-no-hum").checked = p.hum_amplitude <= 0;
  }

  function updateLcdPresetInfo() {
    const p = presets.find((x) => x.id === selectedPresetId);
    const label = p ? p.label.toUpperCase() : selectedPresetId.toUpperCase();
    const keepVideo = $("opt-keep-video").checked;
    const fmt = $("adv-format").value.toUpperCase();
    const br = $("adv-bitrate").value;
    const outLabel = keepVideo ? "MP4 (VIDEO)" : fmt === "MP3" ? `${br} MP3` : fmt;
    $("lcd-preset-info").textContent = `PRESET: ${label} · ${outLabel}`;
  }

  function renderSignalBars() {
    const info = SIGNAL_LABELS[signalBars] || SIGNAL_LABELS[5];
    document.querySelectorAll("#signal-bars .sig-bar").forEach((bar) => {
      const level = Number(bar.dataset.bars);
      bar.className = "sig-bar";
      if (level <= signalBars) {
        bar.classList.add("active");
        if (info.cls) bar.classList.add(info.cls);
      }
    });
    const readout = $("signal-readout");
    readout.textContent = info.text;
    readout.className = `signal-readout ${info.cls}`;
  }

  function syncControlStates() {
    const bitrateOnly = $("opt-bitrate-only").checked;
    const keepVideo = $("opt-keep-video").checked;
    const loopEnabled = $("opt-loop-enable").checked;
    const fmt = $("adv-format").value;

    // Plain Bitrate Only disables Signal Bars, DSP torture controls, and operator interruption
    $("signal-bars").parentElement.classList.toggle("control-dimmed", bitrateOnly);
    document.querySelectorAll("#signal-bars .sig-bar").forEach((bar) => {
      bar.disabled = bitrateOnly;
    });
    ["adv-g726", "adv-amr", "adv-overdrive", "adv-crush", "adv-gsm", "adv-no-hiss", "adv-no-hum"].forEach(
      (id) => {
        const el = $(id);
        if (el) el.disabled = bitrateOnly;
      }
    );
    const intrRow = document.querySelector(".interruption-row");
    if (intrRow) intrRow.classList.toggle("control-dimmed", bitrateOnly);
    ["btn-pick-intr", "adv-intr-sec", "btn-clear-intr"].forEach((id) => {
      const el = $(id);
      if (el) el.disabled = bitrateOnly;
    });

    // Keep Video Track outputs MP4 container
    $("adv-format").disabled = keepVideo;
    $("adv-format").title = keepVideo ? "Disabled while Keep Video Track (MP4) is active" : "";

    // MP3 Bitrate only applies to MP3 (or Keep Video which encodes MP3 before remux)
    $("adv-bitrate").disabled = !keepVideo && fmt !== "mp3";

    // When Abrupt Loop is enabled, loop duration controls length while Waveform Start still works
    $("wf-end").disabled = loopEnabled;
  }

  function clampNum(val, min, max, fallback) {
    const n = Number(val);
    if (!Number.isFinite(n)) return fallback;
    return Math.min(max, Math.max(min, n));
  }

  function gatherOptions(targetItem = null) {
    const chimeEnabled = $("opt-chime-enable").checked;
    const loopEnabled = $("opt-loop-enable").checked;
    const reg = targetItem
      ? targetItem.region || { useRegion: false, startSec: 0, endSec: 0, durationSec: 0 }
      : {
          useRegion: $("opt-use-region").checked,
          startSec: waveformStartSec,
          endSec: waveformEndSec,
          durationSec: waveformDurationSec,
        };
    const useRegion = Boolean(reg.useRegion) && (reg.durationSec || 0) > 0;
    const regionStart = useRegion ? Number((reg.startSec || 0).toFixed(2)) : null;
    const regionLen =
      useRegion && (reg.endSec || 0) > (reg.startSec || 0) + 0.5
        ? Number(((reg.endSec || 0) - (reg.startSec || 0)).toFixed(2))
        : null;
    return {
      preset: selectedPresetId,
      bitrate: $("adv-bitrate").value,
      output_format: $("adv-format").value,
      trim_start_sec: regionStart,
      loop_seconds: loopEnabled
        ? clampNum($("opt-loop-sec").value, 2, 300, 30)
        : regionLen,
      loops: loopEnabled ? Math.round(clampNum($("opt-loop-count").value, 1, 20, 4)) : 1,
      chime_every: chimeEnabled ? clampNum($("opt-chime-sec").value, 3, 120, 15) : null,
      interruption_path: isTauri ? interruptionPath : null,
      interruption_every:
        interruptionPath || interruptionFile
          ? clampNum($("adv-intr-sec").value, 3, 120, 15)
          : null,
      signal_bars: signalBars,
      preserve_video: $("opt-keep-video").checked,
      bitrate_only: $("opt-bitrate-only").checked,
      overdrive_db: Number($("adv-overdrive").value),
      crush_bits: Number($("adv-crush").value),
      amr_rate: $("adv-amr").value,
      g726_bits: Number($("adv-g726").value),
      use_gsm: $("adv-gsm").checked,
      no_hiss: $("adv-no-hiss").checked,
      no_hum: $("adv-no-hum").checked,
      strict_codecs: $("adv-strict").checked,
      ffmpeg_path: settings.ffmpegPath || null,
      ffprobe_path: settings.ffprobePath || null,
    };
  }

  async function addPathsToQueue(rawPaths) {
    if (!rawPaths || !rawPaths.length) return;
    let paths = rawPaths;
    try {
      paths = await api.expandPaths(rawPaths);
    } catch {}
    if (!paths || !paths.length) {
      setLcd("NO SUPPORTED MEDIA FOUND", "Dropped folder contained no supported audio/video files.", "standby");
      return;
    }
    let skipped = 0;
    paths.forEach((p) => {
      if (callerQueue.some((c) => c.path === p)) {
        skipped += 1;
        return;
      }
      const name = p.split(/[\\/]/).pop() || p;
      callerQueue.push({
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        name,
        path: p,
        status: "queued",
      });
    });
    onQueueChanged(skipped);
  }

  function addFilesToQueue(fileList) {
    const files = Array.from(fileList || []);
    if (!files.length) return;
    let skipped = 0;
    files.forEach((f) => {
      if (callerQueue.some((c) => c.file && c.name === f.name && c.file.size === f.size)) {
        skipped += 1;
        return;
      }
      callerQueue.push({
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        name: f.name,
        file: f,
        status: "queued",
      });
    });
    onQueueChanged(skipped);
  }

  function updateDestroyButtonLabel() {
    const total = callerQueue.length;
    const destroyAll = $("opt-destroy-all").checked || total <= 1;
    const btn = $("btn-destroy");
    const top = btn.querySelector(".destroy-btn-top");
    const sub = $("destroy-btn-sub");

    if (isProcessing) {
      btn.disabled = false;
      btn.classList.add("cancel-mode");
      top.textContent = cancelRequested ? "⏳ CANCELLING…" : "✕ CANCEL QUEUE";
      sub.textContent = cancelRequested
        ? "Stopping active FFmpeg process…"
        : "Stop remaining callers in queue";
      return;
    }

    btn.classList.remove("cancel-mode");
    btn.disabled = total === 0;

    if (total === 0) {
      top.textContent = "☎ DESTROY AUDIO";
      sub.textContent = "Drop a file to patch through";
      return;
    }
    if (!destroyAll) {
      top.textContent = "☎ DESTROY SELECTED";
      const sel = callerQueue.find((c) => c.id === activeCallerId) || callerQueue[0];
      sub.textContent = sel ? `Crush only: ${sel.name.slice(0, 26)}` : "Crush selected caller";
      return;
    }
    top.textContent = total > 1 ? "☎ DESTROY ALL" : "☎ DESTROY AUDIO";
    const pending = callerQueue.filter((c) => c.status === "queued" || c.status === "error").length;
    sub.textContent =
      pending === 0
        ? "Re-destroy queue with current settings"
        : pending === 1
        ? "1 caller ready to crush"
        : `${pending} callers queued to crush`;
  }

  function onQueueChanged(skippedDupes = 0) {
    playReceiverClick();
    if (callerQueue.length > 0 && !callerQueue.some((c) => c.id === activeCallerId)) {
      activeCallerId = callerQueue[0].id;
    }
    $("destroy-all-wrap").classList.toggle("hidden", callerQueue.length <= 1);
    if (callerQueue.length <= 1) $("opt-destroy-all").checked = false;

    renderQueue();
    const total = callerQueue.length;
    $("btn-preview").disabled = isProcessing || total === 0;
    $("btn-clear-queue").disabled = isProcessing;
    updateDestroyButtonLabel();

    if (total === 0) {
      activeCallerId = null;
      $("waveform-section").classList.add("hidden");
      waveformDurationSec = 0;
      setLcd("LINE READY — AWAITING CALLER AUDIO", HOLD_QUIPS[0], "standby");
    } else {
      const selected = callerQueue.find((c) => c.id === activeCallerId) || callerQueue[0];
      const dupeNote = skippedDupes > 0 ? ` (${skippedDupes} duplicate skipped)` : "";
      setLcd(
        `INCOMING CALLER${total > 1 ? "S" : ""} (${total})${dupeNote}`,
        `"Selected: ${selected.name} — hit 5s PREVIEW or DESTROY AUDIO."`,
        "standby"
      );
      loadWaveformForCaller(selected);
    }
  }

  function renderQueue() {
    const sec = $("queue-section");
    const list = $("queue-list");
    if (callerQueue.length === 0) {
      sec.classList.add("hidden");
      list.innerHTML = "";
      return;
    }
    sec.classList.remove("hidden");
    $("queue-title").textContent = `CALLER QUEUE (${callerQueue.length})`;
    list.innerHTML = "";

    callerQueue.forEach((item, idx) => {
      const li = document.createElement("li");
      li.className = `queue-item${item.id === activeCallerId ? " selected" : ""}`;
      let badgeText = "WAITING";
      if (item.status === "processing") badgeText = "ON HOLD…";
      if (item.status === "done") {
        const pct =
          item.result && item.result.in_stats.size_bytes > 0
            ? Math.round((1 - item.result.out_stats.size_bytes / item.result.in_stats.size_bytes) * 100)
            : 0;
        badgeText = pct > 0 ? `CRUSHED -${pct}%` : "CRUSHED";
      }
      if (item.status === "error") badgeText = "DROPPED";

      const meta =
        item.status === "error"
          ? item.error
          : item.result
          ? `${formatBytes(item.result.in_stats.size_bytes)} → ${formatBytes(item.result.out_stats.size_bytes)}`
          : `Caller #${47 + idx}`;

      const left = document.createElement("div");
      const nameDiv = document.createElement("div");
      nameDiv.className = "queue-name";
      nameDiv.title = item.name;
      nameDiv.textContent = item.name;

      const metaDiv = document.createElement("div");
      metaDiv.className = "queue-meta";
      metaDiv.textContent = meta;
      left.append(nameDiv, metaDiv);

      const right = document.createElement("div");
      right.className = "queue-right";

      const badge = document.createElement("span");
      badge.className = `queue-badge ${item.status}`;
      badge.textContent = badgeText;

      const removeBtn = document.createElement("button");
      removeBtn.type = "button";
      removeBtn.className = "queue-remove-btn";
      removeBtn.title = "Remove caller from queue";
      removeBtn.setAttribute("aria-label", `Remove ${item.name}`);
      removeBtn.disabled = isProcessing;
      removeBtn.textContent = "×";
      removeBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        if (isProcessing) return;
        removeCallerFromQueue(item.id);
      });

      right.append(badge, removeBtn);
      li.append(left, right);
      li.addEventListener("click", () => {
        selectCaller(item);
      });
      list.appendChild(li);
    });
  }

  function selectCaller(item) {
    if (!item) return;
    activeCallerId = item.id;
    playReceiverClick();
    renderQueue();
    updateDestroyButtonLabel();
    loadWaveformForCaller(item);
    if (item.status === "done" && item.result) {
      loadMonitorForCaller(item);
    } else if (item.previewResult) {
      loadMonitorForCaller(item.previewResult);
    }
  }

  function removeCallerFromQueue(id) {
    callerQueue = callerQueue.filter((c) => c.id !== id);
    if (activeCallerId === id) {
      activeCallerId = null;
      stopPlayback();
      const nextDone = callerQueue.find((c) => c.status === "done");
      if (nextDone) {
        loadMonitorForCaller(nextDone);
      } else {
        lastReceiptItem = null;
        $("monitor-section").classList.add("hidden");
      }
    }
    onQueueChanged();
  }

  function startWebStagePolling() {
    if (isTauri) return;
    stopWebStagePolling();
    webStagePollInterval = setInterval(async () => {
      if (!isProcessing) return;
      try {
        const qs = activeWebJobId ? `?job_id=${encodeURIComponent(activeWebJobId)}` : "";
        const r = await fetch(`/api/stage${qs}`);
        if (!r.ok) return;
        const p = await r.json();
        if (p && p.code) {
          setChainStageActive(p.code);
          setLcd(
            `STAGE ${p.stage_index}/${p.total_stages} · ${p.label.toUpperCase()}`,
            undefined,
            "hold"
          );
        }
      } catch {}
    }, 250);
  }

  function stopWebStagePolling() {
    if (webStagePollInterval) clearInterval(webStagePollInterval);
    webStagePollInterval = null;
  }

  async function previewFirstCaller() {
    if (isProcessing || callerQueue.length === 0) return;
    const item = callerQueue.find((c) => c.id === activeCallerId) || callerQueue[0];
    if (!item) return;

    isProcessing = true;
    cancelRequested = false;
    playReceiverClick();
    resetChainStrip();
    $("btn-preview").disabled = true;
    $("btn-clear-queue").disabled = true;
    updateDestroyButtonLabel();
    startHoldTimer();
    startWebStagePolling();
    setLcd(`5s INSTANT PREVIEW — ${item.name}`, undefined, "hold");

    const opts = gatherOptions(item);
    try {
      const res = await api.destroyCaller(item, opts, true);
      markChainStagesDone(res.result.stage_codes || []);
      const previewItem = {
        ...item,
        name: `[5s PREVIEW] ${item.name}`,
        status: "done",
        result: res.result,
        jobId: res.jobId,
        originalUrl: res.originalUrl,
        destroyedUrl: res.destroyedUrl,
        trimOffsetSec: opts.trim_start_sec || 0,
        isPreview: true,
      };
      item.previewResult = previewItem;
      loadMonitorForCaller(previewItem);
      playHoldChime();
      setLcd(
        "5s PREVIEW READY — AUDITION BELOW",
        `"Like how awful it sounds? Hit DESTROY AUDIO to render the full file."`,
        "done"
      );
      ensureAnalyserGraph();
      audioB.play().catch(() => {
        showPlayError(previewItem);
      });
    } catch (err) {
      setLcd("PREVIEW FAILED", String(err?.message || err), "standby");
    } finally {
      stopWebStagePolling();
      stopHoldTimer();
      isProcessing = false;
      cancelRequested = false;
      renderQueue();
      $("btn-preview").disabled = callerQueue.length === 0;
      $("btn-clear-queue").disabled = false;
      updateDestroyButtonLabel();
    }
  }

  async function processQueue() {
    if (isProcessing) {
      cancelRequested = true;
      updateDestroyButtonLabel();
      api.cancelProcessing();
      return;
    }
    if (callerQueue.length === 0) return;

    isProcessing = true;
    cancelRequested = false;
    playReceiverClick();
    resetChainStrip();
    $("btn-preview").disabled = true;
    $("btn-clear-queue").disabled = true;
    updateDestroyButtonLabel();
    startHoldTimer();
    startWebStagePolling();

    const selectedOnly = !$("opt-destroy-all").checked && callerQueue.length > 1;
    let targets = selectedOnly
      ? [callerQueue.find((c) => c.id === activeCallerId) || callerQueue[0]].filter(Boolean)
      : callerQueue;

    // If all target items were already done, re-run them with current settings
    const hasPending = targets.some((c) => c.status === "queued" || c.status === "error");
    if (!hasPending) {
      targets.forEach((c) => {
        c.status = "queued";
        c.error = null;
      });
    }

    let successCount = 0;

    for (let i = 0; i < targets.length; i++) {
      if (cancelRequested) break;
      const item = targets[i];
      if (!selectedOnly && item.status !== "queued" && item.status !== "error") continue;
      item.status = "processing";
      item.error = null;
      renderQueue();
      setLcd(
        `ON HOLD — CALLER #${47 + i} (${i + 1}/${targets.length})`,
        undefined,
        "hold"
      );

      const opts = gatherOptions(item);
      try {
        resetChainStrip();
        const res = await api.destroyCaller(item, opts, false);
        item.status = "done";
        item.result = res.result;
        item.jobId = res.jobId;
        item.originalUrl = res.originalUrl;
        item.destroyedUrl = res.destroyedUrl;
        item.trimOffsetSec = opts.trim_start_sec || 0;
        successCount += 1;
        markChainStagesDone(res.result.stage_codes || []);
        renderQueue();
        loadMonitorForCaller(item);
      } catch (err) {
        item.status = "error";
        item.error = String(err?.message || err);
        renderQueue();
      }
    }

    const wasCancelled = cancelRequested;
    stopWebStagePolling();
    stopHoldTimer();
    isProcessing = false;
    cancelRequested = false;
    renderQueue();
    $("btn-preview").disabled = callerQueue.length === 0;
    $("btn-clear-queue").disabled = false;
    updateDestroyButtonLabel();

    if (wasCancelled) {
      setLcd(
        `QUEUE CANCELLED — ${successCount} COMPLETED`,
        `"Remaining callers were left waiting on the line."`,
        "standby"
      );
    } else if (successCount > 0) {
      playHoldChime();
      setLcd(
        `DESTRUCTION COMPLETE — ${successCount} FILE${successCount > 1 ? "S" : ""} CRUSHED`,
        `"Thank you for holding. Use the Line Monitor below to A/B audition your degraded audio."`,
        "done"
      );
    } else {
      setLcd(
        "CALL DROPPED — ENCODING FAILED",
        `"Check FFmpeg status LEDs or click Settings to inspect your FFmpeg path."`,
        "standby"
      );
    }
  }

  // Stage-by-Stage Signal-Chain LED Strip
  function resetChainStrip() {
    document.querySelectorAll("#chain-strip .chain-node").forEach((n) => {
      n.classList.remove("active", "done");
    });
  }

  function setChainStageActive(code) {
    let seen = false;
    document.querySelectorAll("#chain-strip .chain-node").forEach((n) => {
      const stage = n.dataset.stage;
      if (stage === code) {
        n.classList.remove("done");
        n.classList.add("active");
        seen = true;
      } else if (!seen && n.classList.contains("active")) {
        n.classList.remove("active");
        n.classList.add("done");
      }
    });
  }

  function markChainStagesDone(stageCodes) {
    const set = new Set(stageCodes || []);
    document.querySelectorAll("#chain-strip .chain-node").forEach((n) => {
      n.classList.remove("active");
      n.classList.toggle("done", set.has(n.dataset.stage));
    });
  }

  // Live Dot-Matrix LCD Spectrum Visualizer
  function ensureAnalyserGraph() {
    if (audioGraphReady) return;
    const ctx = getAudioCtx();
    if (!ctx) return;
    try {
      analyserNode = ctx.createAnalyser();
      analyserNode.fftSize = 256;
      analyserNode.smoothingTimeConstant = 0.72;
      analyserData = new Uint8Array(analyserNode.frequencyBinCount);

      const srcA = ctx.createMediaElementSource(audioA);
      const srcB = ctx.createMediaElementSource(audioB);
      srcA.connect(analyserNode);
      srcB.connect(analyserNode);
      analyserNode.connect(ctx.destination);
      audioGraphReady = true;
    } catch {
      // Fallback safely if media element already connected
    }
  }

  function startLcdVizLoop() {
    const canvas = $("lcd-viz");
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    const w = canvas.width;
    const h = canvas.height;
    let tick = 0;

    function frame() {
      requestAnimationFrame(frame);
      ctx.clearRect(0, 0, w, h);

      const playing = !audioA.paused || !audioB.paused;
      const labelEl = $("lcd-viz-label");

      if (playing && analyserNode && analyserData) {
        analyserNode.getByteFrequencyData(analyserData);
        const bars = 28;
        const step = Math.max(1, Math.floor(analyserData.length / bars));
        const barW = Math.floor(w / bars) - 1;
        ctx.fillStyle = "#1a2912";
        for (let i = 0; i < bars; i++) {
          const val = analyserData[i * step] / 255;
          const bh = Math.max(2, Math.round(val * (h - 6)));
          // Pixelated segmented LCD blocks
          const blocks = Math.max(1, Math.floor(bh / 4));
          for (let b = 0; b < blocks; b++) {
            ctx.fillRect(i * (barW + 1) + 2, h - 3 - (b + 1) * 4, barW - 1, 3);
          }
        }
        labelEl.textContent =
          activeChannel === "a" ? "CH-A: FULL BAND" : "CH-B: PSTN CRUSH";
      } else {
        // Calm idle carrier pulse
        tick += 0.06;
        ctx.strokeStyle = "rgba(26, 41, 18, 0.55)";
        ctx.lineWidth = 1.5;
        ctx.beginPath();
        for (let x = 0; x < w; x += 4) {
          const y = h / 2 + Math.sin(x * 0.09 + tick) * (isProcessing ? 9 : 2);
          if (x === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        ctx.stroke();
        labelEl.textContent = isProcessing ? "CRUSHING SIGNAL…" : "CARRIER IDLE";
      }
    }
    requestAnimationFrame(frame);
  }

  // Visual Waveform Trim / Loop Selector
  async function loadWaveformForCaller(item) {
    if (!item) return;
    const seq = ++waveformLoadSeq;
    waveformDurationSec = 0;
    $("waveform-section").classList.add("hidden");
    try {
      let arrayBuf = null;
      if (item.file) {
        arrayBuf = await item.file.arrayBuffer();
      } else if (isTauri && item.path) {
        const resp = await fetch(pbxFileUrl(item.path, false));
        if (resp.ok) arrayBuf = await resp.arrayBuffer();
      }
      if (!arrayBuf || seq !== waveformLoadSeq || item.id !== activeCallerId) return;

      const Ctx = window.AudioContext || window.webkitAudioContext;
      if (!Ctx) return;
      const decodeCtx = new Ctx();
      const audioBuf = await decodeCtx.decodeAudioData(arrayBuf.slice(0));
      decodeCtx.close().catch(() => {});
      if (seq !== waveformLoadSeq || item.id !== activeCallerId) return;

      waveformDurationSec = audioBuf.duration || 0;
      if (!item.region) {
        item.region = {
          useRegion: false,
          startSec: 0,
          endSec: waveformDurationSec,
          durationSec: waveformDurationSec,
        };
      } else {
        item.region.durationSec = waveformDurationSec;
        item.region.startSec = Math.min(item.region.startSec, Math.max(0, waveformDurationSec - 0.5));
        item.region.endSec = Math.min(item.region.endSec || waveformDurationSec, waveformDurationSec);
      }
      waveformStartSec = item.region.startSec;
      waveformEndSec = item.region.endSec;

      $("wf-start").max = String(waveformDurationSec.toFixed(1));
      $("wf-end").max = String(waveformDurationSec.toFixed(1));
      $("wf-start").value = String(waveformStartSec.toFixed(1));
      $("wf-end").value = String(waveformEndSec.toFixed(1));
      $("opt-use-region").checked = Boolean(item.region.useRegion);
      const shortName = item.name.length > 26 ? `${item.name.slice(0, 25)}…` : item.name;
      $("waveform-title").textContent = `WAVEFORM // ${shortName}`;
      updateWaveformSelectionUi();
      drawWaveformCanvas(audioBuf);
      $("waveform-section").classList.remove("hidden");
    } catch {
      // Non-decodable video/codec containers gracefully skip visual waveform
    }
  }

  function drawWaveformCanvas(audioBuf) {
    const canvas = $("waveform-canvas");
    const ctx = canvas.getContext("2d");
    const w = canvas.width;
    const h = canvas.height;
    ctx.clearRect(0, 0, w, h);

    const data = audioBuf.getChannelData(0);
    const bars = 120;
    const blockSize = Math.max(1, Math.floor(data.length / bars));
    const barW = w / bars;
    ctx.fillStyle = "#9cb376";
    for (let i = 0; i < bars; i++) {
      let peak = 0;
      const start = i * blockSize;
      for (let j = 0; j < blockSize; j += 8) {
        const v = Math.abs(data[start + j] || 0);
        if (v > peak) peak = v;
      }
      const bh = Math.max(2, peak * (h - 8));
      ctx.fillRect(i * barW + 0.5, (h - bh) / 2, Math.max(1.5, barW - 1), bh);
    }
  }

  function updateWaveformSelectionUi() {
    $("wf-start-val").textContent = `${waveformStartSec.toFixed(1)}s`;
    $("wf-end-val").textContent = `${waveformEndSec.toFixed(1)}s`;
    const sel = $("wf-selection");
    if (waveformDurationSec > 0) {
      const leftPct = (waveformStartSec / waveformDurationSec) * 100;
      const widthPct = Math.max(
        1,
        ((waveformEndSec - waveformStartSec) / waveformDurationSec) * 100
      );
      sel.style.left = `${leftPct}%`;
      sel.style.width = `${widthPct}%`;
    }
  }

  // Shareable Call-Centre Thermal Destruction Receipt
  function buildAsciiReceipt(item) {
    const r = item.result;
    const inKb = (r.in_stats.bitrate_bps / 1000).toFixed(1);
    const outKb = (r.out_stats.bitrate_bps / 1000).toFixed(1);
    const deltaPct =
      r.in_stats.size_bytes > 0
        ? (1 - r.out_stats.size_bytes / r.in_stats.size_bytes) * 100
        : 0;
    const sizeLine =
      deltaPct >= 0
        ? `BANDWIDTH OBLITERATED : ${deltaPct.toFixed(1)}%`
        : `SIZE CHANGE           : +${Math.abs(deltaPct).toFixed(1)}% (larger)`;
    const dignity = Math.min(100, Math.max(0, 100 - deltaPct)).toFixed(1);
    const bars = "█".repeat(r.signal_bars || 5) + "░".repeat(5 - (r.signal_bars || 5));
    return [
      "================================",
      "       HOLD-LINE 2006 PBX       ",
      "   AUDIO DESTRUCTION RECEIPT    ",
      "================================",
      `FILE    : ${item.name}`,
      `PRESET  : ${r.preset_id.toUpperCase()}`,
      `SIGNAL  : ${bars} (${r.signal_bars || 5}/5)`,
      `SIZE    : ${formatBytes(r.in_stats.size_bytes)} -> ${formatBytes(r.out_stats.size_bytes)}`,
      `BITRATE : ${inKb}k -> ${outKb} kbps`,
      `HOPS    : ${(r.stage_codes || []).join(" -> ").toUpperCase()}`,
      "--------------------------------",
      sizeLine,
      `DIGNITY REMAINING     : ${dignity}%`,
      "--------------------------------",
      "THANK YOU FOR HOLDING. CALLER #47",
      "================================",
    ].join("\n");
  }

  function drawThermalReceipt(item) {
    const canvas = $("receipt-canvas");
    const ctx = canvas.getContext("2d");
    const w = canvas.width;
    const h = canvas.height;
    const r = item.result;

    // Warm thermal paper background
    ctx.fillStyle = "#f7f3e8";
    ctx.fillRect(0, 0, w, h);

    // Subtle paper edge perforation
    ctx.fillStyle = "#242629";
    for (let x = 0; x < w; x += 14) {
      ctx.beginPath();
      ctx.arc(x + 7, 0, 4, 0, Math.PI);
      ctx.fill();
      ctx.beginPath();
      ctx.arc(x + 7, h, 4, Math.PI, Math.PI * 2);
      ctx.fill();
    }

    ctx.fillStyle = "#1e1d1a";
    ctx.textAlign = "center";
    ctx.font = "bold 20px Consolas, monospace";
    ctx.fillText("HOLD-LINE 2006 PBX", w / 2, 42);
    ctx.font = "bold 12px Consolas, monospace";
    ctx.fillText("OFFICIAL AUDIO DESTRUCTION RECEIPT", w / 2, 62);
    ctx.fillText("====================================", w / 2, 80);

    const inKb = (r.in_stats.bitrate_bps / 1000).toFixed(1);
    const outKb = (r.out_stats.bitrate_bps / 1000).toFixed(1);
    const deltaPct =
      r.in_stats.size_bytes > 0
        ? (1 - r.out_stats.size_bytes / r.in_stats.size_bytes) * 100
        : 0;
    const dignity = Math.min(100, Math.max(0, 100 - deltaPct)).toFixed(1);
    const receiptHeadline =
      deltaPct >= 0
        ? `BANDWIDTH CRUSHED: ${deltaPct.toFixed(1)}%`
        : `SIZE CHANGE: +${Math.abs(deltaPct).toFixed(1)}%`;
    const bars = "█".repeat(r.signal_bars || 5) + "░".repeat(5 - (r.signal_bars || 5));

    ctx.textAlign = "left";
    ctx.font = "13px Consolas, monospace";
    const rows = [
      ["CALLER FILE", item.name.slice(0, 24)],
      ["PRESET LINE", r.preset_id.toUpperCase()],
      ["CELL SIGNAL", `${bars} (${r.signal_bars || 5}/5)`],
      ["ORIGINAL", `${formatBytes(r.in_stats.size_bytes)} @ ${inKb}k`],
      ["DESTROYED", `${formatBytes(r.out_stats.size_bytes)} @ ${outKb}k`],
      ["FORMAT", r.preserved_video ? "MP4 (VIDEO KEPT)" : r.output_format.toUpperCase()],
      ["CODEC HOPS", `${r.stages_run} STAGES`],
    ];

    let y = 108;
    rows.forEach(([k, v]) => {
      ctx.fillStyle = "#5a564c";
      ctx.fillText(k, 24, y);
      ctx.fillStyle = "#1e1d1a";
      ctx.textAlign = "right";
      ctx.fillText(v, w - 24, y);
      ctx.textAlign = "left";
      y += 28;
    });

    ctx.textAlign = "center";
    ctx.fillStyle = "#5a564c";
    ctx.fillText("------------------------------------", w / 2, y + 6);

    ctx.fillStyle = "#c9382b";
    ctx.font = "bold 18px Consolas, monospace";
    ctx.fillText(receiptHeadline, w / 2, y + 36);
    ctx.fillStyle = "#1e1d1a";
    ctx.font = "bold 13px Consolas, monospace";
    ctx.fillText(`ESTIMATED DIGNITY REMAINING: ${dignity}%`, w / 2, y + 60);

    // Faux thermal barcode
    const bx = 56;
    const by = y + 80;
    ctx.fillStyle = "#1e1d1a";
    for (let i = 0; i < 66; i++) {
      const bw = ((i * 7 + r.out_stats.size_bytes) % 3) + 1;
      if (i % 2 === 0) ctx.fillRect(bx + i * 4, by, bw, 36);
    }
    ctx.font = "11px Consolas, monospace";
    ctx.fillText("CALLER #47 · THANK YOU FOR HOLDING", w / 2, by + 54);
  }

  function trapFocusInModal(modalEl, e) {
    if (e.key !== "Tab") return;
    const focusables = Array.from(
      modalEl.querySelectorAll(
        'button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])'
      )
    ).filter((el) => el.offsetParent !== null);
    if (focusables.length === 0) return;
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  }

  function closeAllModals() {
    $("settings-modal").classList.add("hidden");
    $("receipt-modal").classList.add("hidden");
    if (lastModalTrigger && typeof lastModalTrigger.focus === "function") {
      lastModalTrigger.focus();
      lastModalTrigger = null;
    }
  }

  function openReceiptModal(item) {
    lastReceiptItem = item;
    lastModalTrigger = document.activeElement;
    drawThermalReceipt(item);
    $("receipt-feedback").textContent = "";
    $("receipt-modal").classList.remove("hidden");
    $("btn-close-receipt").focus();
  }

  // A/B Line Monitor
  const audioA = $("audio-a");
  const audioB = $("audio-b");

  function stopPlayback() {
    audioA.pause();
    audioB.pause();
    $("btn-play").textContent = "▶ PLAY";
  }

  function currentAudio() {
    return activeChannel === "a" ? audioA : audioB;
  }

  function loadMonitorForCaller(item) {
    activeCallerId = item.id;
    lastReceiptItem = item;
    monitorTrimOffsetSec = Number(item.trimOffsetSec || 0);
    monitorWindowSec =
      item.isPreview || monitorTrimOffsetSec > 0
        ? Number(item.result?.out_stats?.duration_sec || 0)
        : 0;
    renderQueue();
    stopPlayback();

    $("monitor-section").classList.remove("hidden");
    $("monitor-title").textContent = `LINE MONITOR // ${item.name}`;
    $("btn-reveal").classList.toggle("hidden", !isTauri);
    $("btn-save-as").textContent = isTauri ? "Save As…" : "Download";

    audioA.src = item.originalUrl;
    audioB.src = item.destroyedUrl;
    audioA.currentTime = monitorTrimOffsetSec;
    audioB.currentTime = 0;
    setAbChannel("b", false);

    const r = item.result;
    const inKb = (r.in_stats.bitrate_bps / 1000).toFixed(1);
    const outKb = (r.out_stats.bitrate_bps / 1000).toFixed(1);
    const deltaPct =
      r.in_stats.size_bytes > 0
        ? (1 - r.out_stats.size_bytes / r.in_stats.size_bytes) * 100
        : 0;
    const sizeText =
      deltaPct >= 0
        ? `${deltaPct.toFixed(1)}% smaller`
        : `+${Math.abs(deltaPct).toFixed(1)}% larger`;

    const grid = $("telemetry-grid");
    grid.textContent = "";
    const cards = [
      ["SIZE CRUSH", `${formatBytes(r.in_stats.size_bytes)} → ${formatBytes(r.out_stats.size_bytes)}`, false],
      ["BITRATE", `${inKb}k → ${outKb} kbps`, false],
      ["DIGNITY REMOVED", sizeText, deltaPct >= 0],
      ["CODEC / HOPS", `${r.out_stats.codec_name.toUpperCase()} (${r.stages_run} stages)`, false],
    ];
    cards.forEach(([label, val, good]) => {
      const card = document.createElement("div");
      card.className = "stat-card";
      const lbl = document.createElement("div");
      lbl.className = "stat-label";
      lbl.textContent = label;
      const valDiv = document.createElement("div");
      valDiv.className = good ? "stat-value good" : "stat-value";
      valDiv.textContent = val;
      card.append(lbl, valDiv);
      grid.appendChild(card);
    });

    const wb = $("warnings-box");
    if (r.warnings && r.warnings.length > 0) {
      wb.classList.remove("hidden");
      wb.textContent = `PBX Notice: ${r.warnings.join(" | ")}`;
    } else {
      wb.classList.add("hidden");
    }
  }

  function setAbChannel(ch, keepPlaying = true) {
    const prevCh = activeChannel;
    const prev = currentAudio();
    const wasPlaying = !prev.paused;
    const t = prev.currentTime || 0;
    prev.pause();

    activeChannel = ch;
    $("btn-ab-a").classList.toggle("active", ch === "a");
    $("btn-ab-b").classList.toggle("active", ch === "b");

    const next = currentAudio();
    // Map timestamps cleanly across trimOffsetSec so A and B stay phrase-synced
    let targetTime = t;
    if (prevCh === "b" && ch === "a") {
      targetTime = t + monitorTrimOffsetSec;
    } else if (prevCh === "a" && ch === "b") {
      targetTime = Math.max(0, t - monitorTrimOffsetSec);
    }
    try {
      if (Number.isFinite(next.duration) && targetTime < next.duration) {
        next.currentTime = targetTime;
      } else {
        next.currentTime = ch === "a" ? monitorTrimOffsetSec : 0;
      }
    } catch {}

    if (keepPlaying && wasPlaying) {
      next.play().catch(() => {});
    }
  }

  function showPlayError(item = lastReceiptItem) {
    if (activeChannel === "b" && item?.result?.output_format === "amr") {
      const wb = $("warnings-box");
      wb.classList.remove("hidden");
      wb.textContent = "Browser cannot natively play AMR audio — use Download / Save As.";
    }
  }

  function bindAudioEvents(el) {
    el.addEventListener("loadedmetadata", () => {
      if (el === audioA && monitorTrimOffsetSec > 0 && Number.isFinite(el.duration)) {
        try {
          el.currentTime = Math.min(monitorTrimOffsetSec, Math.max(0, el.duration - 0.1));
        } catch {}
      }
    });
    el.addEventListener("play", () => {
      if (el === currentAudio()) $("btn-play").textContent = "❚❚ PAUSE";
    });
    el.addEventListener("pause", () => {
      if (el === currentAudio()) $("btn-play").textContent = "▶ PLAY";
    });
    el.addEventListener("timeupdate", () => {
      if (el !== currentAudio()) return;
      if (activeChannel === "a" && monitorWindowSec > 0) {
        const rel = Math.max(0, el.currentTime - monitorTrimOffsetSec);
        if (rel >= monitorWindowSec) {
          el.pause();
          el.currentTime = monitorTrimOffsetSec;
          $("btn-play").textContent = "▶ PLAY";
          $("seek-bar").value = 0;
          $("time-readout").textContent = `0:00 / ${formatTime(monitorWindowSec)}`;
          return;
        }
        $("seek-bar").value = (rel / monitorWindowSec) * 100;
        $("time-readout").textContent = `${formatTime(rel)} / ${formatTime(monitorWindowSec)}`;
      } else {
        const dur = el.duration || 0;
        $("seek-bar").value = dur > 0 ? (el.currentTime / dur) * 100 : 0;
        $("time-readout").textContent = `${formatTime(el.currentTime)} / ${formatTime(dur)}`;
      }
    });
    el.addEventListener("ended", () => {
      if (el === currentAudio()) $("btn-play").textContent = "▶ PLAY";
    });
  }

  async function refreshHealth() {
    try {
      const h = await api.checkHealth();
      const setLed = (id, ok, warn = false) => {
        const el = $(id);
        el.className = "led " + (ok ? "ok" : warn ? "warn" : "err");
      };
      setLed("led-ffmpeg", h.ffmpeg_found && h.ffprobe_found);
      setLed("led-amr", h.has_amrnb, true);
      setLed("led-gsm", h.has_gsm, true);
      setLed("led-g726", h.has_g726, true);
      setLed("led-mp3", h.has_mp3);

      const summary = h.ffmpeg_version
        ? h.ffmpeg_version
        : h.error || "FFmpeg not found on PATH";
      $("led-bank").title = summary;
      $("settings-ffmpeg-msg").textContent = summary;

      // Smart Missing-FFmpeg Helper Banner
      const missing = !h.ffmpeg_found || !h.ffprobe_found;
      $("ffmpeg-banner").classList.toggle("hidden", !missing);
      if (missing) {
        const isMac = navigator.userAgent.includes("Mac");
        $("ffmpeg-install-cmd").textContent = isWindows
          ? "winget install Gyan.FFmpeg"
          : isMac
          ? "brew install ffmpeg"
          : "sudo apt install ffmpeg";
      }
    } catch (e) {
      $("settings-ffmpeg-msg").textContent = `Health check failed: ${e}`;
    }
  }

  function wireEvents() {
    $("mode-pill").textContent = isTauri ? "DESKTOP" : "WEB MODE";
    $("desktop-only-settings").classList.toggle("hidden", !isTauri);
    $("desktop-ffmpeg-paths").classList.toggle("hidden", !isTauri);
    $("web-ffmpeg-note").classList.toggle("hidden", isTauri);
    $("btn-banner-settings").classList.toggle("hidden", !isTauri);
    if (!isTauri) {
      const host = (window.location.hostname || "").toLowerCase();
      const isLoopback = ["127.0.0.1", "localhost", "[::1]", "::1"].includes(host);
      if (!isLoopback) {
        $("footer-note").textContent = "SELF-HOSTED PBX PROCESSING · EPHEMERAL SESSION";
      }
    }

    // Mute button
    $("btn-mute").addEventListener("click", () => {
      settings.sfxEnabled = !settings.sfxEnabled;
      saveSettings();
      syncMuteUi();
      if (settings.sfxEnabled) playDtmf(0);
    });

    // Settings Modal
    $("btn-settings").addEventListener("click", () => {
      lastModalTrigger = document.activeElement;
      $("set-show-rack").checked = Boolean(settings.showEngineerRack);
      $("set-sfx").checked = settings.sfxEnabled;
      $("set-output-mode").value = settings.outputMode;
      $("set-output-dir").value = settings.outputDir;
      $("set-ffmpeg").value = settings.ffmpegPath;
      $("set-ffprobe").value = settings.ffprobePath;
      $("custom-folder-row").classList.toggle("hidden", settings.outputMode !== "folder");
      $("settings-modal").classList.remove("hidden");
      $("btn-close-settings").focus();
    });

    $("btn-close-settings").addEventListener("click", closeAllModals);
    $("settings-modal").addEventListener("click", (e) => {
      if (e.target === $("settings-modal")) closeAllModals();
    });
    $("settings-modal").addEventListener("keydown", (e) =>
      trapFocusInModal($("settings-modal"), e)
    );

    $("set-show-rack").addEventListener("change", (e) => {
      settings.showEngineerRack = e.target.checked;
      if (settings.showEngineerRack) rackManuallyOpen = true;
      saveSettings();
      updateRackVisibility();
    });
    $("set-sfx").addEventListener("change", (e) => {
      settings.sfxEnabled = e.target.checked;
      saveSettings();
      syncMuteUi();
    });
    $("set-output-mode").addEventListener("change", (e) => {
      settings.outputMode = e.target.value;
      $("custom-folder-row").classList.toggle("hidden", settings.outputMode !== "folder");
      saveSettings();
    });
    $("set-output-dir").addEventListener("input", (e) => {
      settings.outputDir = e.target.value;
      saveSettings();
    });
    $("btn-pick-folder").addEventListener("click", async () => {
      const folder = await api.pickFolder();
      if (folder) {
        settings.outputDir = folder;
        $("set-output-dir").value = folder;
        saveSettings();
      }
    });
    $("set-ffmpeg").addEventListener("change", (e) => {
      settings.ffmpegPath = e.target.value.trim();
      saveSettings();
      refreshHealth();
    });
    $("set-ffprobe").addEventListener("change", (e) => {
      settings.ffprobePath = e.target.value.trim();
      saveSettings();
      refreshHealth();
    });
    $("btn-recheck-ffmpeg").addEventListener("click", refreshHealth);

    // Rack drawer toggle
    $("btn-toggle-rack").addEventListener("click", () => {
      rackManuallyOpen = !rackManuallyOpen;
      updateRackVisibility();
    });

    $("adv-overdrive").addEventListener("input", (e) => {
      const v = Number(e.target.value);
      $("val-overdrive").textContent = `${v >= 0 ? "+" : ""}${v.toFixed(1)} dB`;
    });
    $("adv-crush").addEventListener("input", (e) => {
      $("val-crush").textContent = `${e.target.value} bits`;
    });
    $("adv-format").addEventListener("change", () => {
      updateLcdPresetInfo();
      syncControlStates();
    });
    $("adv-bitrate").addEventListener("change", updateLcdPresetInfo);
    $("opt-bitrate-only").addEventListener("change", syncControlStates);
    $("opt-keep-video").addEventListener("change", () => {
      updateLcdPresetInfo();
      syncControlStates();
    });
    $("opt-loop-enable").addEventListener("change", syncControlStates);
    $("opt-destroy-all").addEventListener("change", updateDestroyButtonLabel);

    $("btn-reset-rack").addEventListener("click", () => {
      const p = presets.find((x) => x.id === selectedPresetId);
      if (p) applyPresetToRack(p);
      updateLcdPresetInfo();
      syncControlStates();
    });

    // Browse & Drop Zone (mouse + keyboard Enter/Space)
    const dropZone = $("drop-zone");
    const openPicker = async () => {
      if (isTauri) {
        const picked = await api.pickFiles();
        if (picked && picked.length) addPathsToQueue(picked);
      } else {
        $("file-input").click();
      }
    };
    dropZone.addEventListener("click", openPicker);
    dropZone.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        openPicker();
      }
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        closeAllModals();
      }
    });
    $("btn-browse").addEventListener("click", openPicker);
    $("file-input").addEventListener("change", (e) => {
      addFilesToQueue(e.target.files);
      e.target.value = "";
    });

    // Browser HTML5 drag-and-drop (Web mode)
    ["dragenter", "dragover"].forEach((ev) => {
      dropZone.addEventListener(ev, (e) => {
        e.preventDefault();
        dropZone.classList.add("drag-over");
      });
    });
    ["dragleave", "drop"].forEach((ev) => {
      dropZone.addEventListener(ev, (e) => {
        e.preventDefault();
        dropZone.classList.remove("drag-over");
      });
    });
    dropZone.addEventListener("drop", (e) => {
      if (!isTauri && e.dataTransfer?.files?.length) {
        addFilesToQueue(e.dataTransfer.files);
      }
    });

    // Tauri native OS drag-and-drop
    if (isTauri && window.__TAURI__.webview?.getCurrentWebview) {
      window.__TAURI__.webview
        .getCurrentWebview()
        .onDragDropEvent((event) => {
          const payload = event.payload;
          if (payload.type === "over" || payload.type === "enter") {
            dropZone.classList.add("drag-over");
          } else if (payload.type === "leave") {
            dropZone.classList.remove("drag-over");
          } else if (payload.type === "drop") {
            dropZone.classList.remove("drag-over");
            if (payload.paths?.length) {
              addPathsToQueue(payload.paths);
            }
          }
        })
        .catch(() => {});
    }

    // Queue & Destroy
    $("btn-clear-queue").addEventListener("click", () => {
      if (isProcessing) return;
      callerQueue = [];
      activeCallerId = null;
      lastReceiptItem = null;
      stopPlayback();
      $("monitor-section").classList.add("hidden");
      onQueueChanged();
    });
    $("btn-destroy").addEventListener("click", processQueue);
    $("btn-preview").addEventListener("click", previewFirstCaller);

    // Signal Bars ("Tunnel Mode")
    document.querySelectorAll("#signal-bars .sig-bar").forEach((bar) => {
      bar.addEventListener("click", () => {
        signalBars = Number(bar.dataset.bars);
        playDtmf(signalBars - 1);
        renderSignalBars();
      });
    });

    // Custom Operator Interruption Clip
    $("btn-pick-intr").addEventListener("click", async () => {
      if (isTauri) {
        const picked = await api.pickInterruptionFile();
        if (picked) {
          interruptionPath = picked;
          $("intr-file-name").textContent = picked.split(/[\\/]/).pop() || picked;
          $("btn-clear-intr").classList.remove("hidden");
        }
      } else {
        $("intr-file-input").click();
      }
    });
    $("intr-file-input").addEventListener("change", (e) => {
      const f = e.target.files?.[0];
      if (f) {
        interruptionFile = f;
        $("intr-file-name").textContent = f.name;
        $("btn-clear-intr").classList.remove("hidden");
      }
      e.target.value = "";
    });
    $("btn-clear-intr").addEventListener("click", () => {
      interruptionPath = null;
      interruptionFile = null;
      $("intr-file-name").textContent = "None (optional voice/jingle mixed through codecs)";
      $("btn-clear-intr").classList.add("hidden");
    });

    // Tauri stage-by-stage progress listener
    if (isTauri && window.__TAURI__.event?.listen) {
      window.__TAURI__.event
        .listen("destroy-stage", (ev) => {
          const p = ev.payload;
          if (p && isProcessing) {
            setChainStageActive(p.code);
            setLcd(
              `STAGE ${p.stage_index}/${p.total_stages} · ${p.label.toUpperCase()}`,
              undefined,
              "hold"
            );
          }
        })
        .catch(() => {});
    }

    // Missing-FFmpeg banner actions
    $("btn-copy-ffmpeg-cmd").addEventListener("click", async () => {
      const cmd = $("ffmpeg-install-cmd").textContent;
      try {
        await navigator.clipboard.writeText(cmd);
        $("btn-copy-ffmpeg-cmd").textContent = "Copied!";
        setTimeout(() => ($("btn-copy-ffmpeg-cmd").textContent = "Copy Command"), 1800);
      } catch {}
    });
    $("btn-banner-settings").addEventListener("click", () => $("btn-settings").click());

    // Waveform Trim / Loop sliders (persisted per-caller)
    const saveActiveRegion = () => {
      const active = callerQueue.find((c) => c.id === activeCallerId);
      if (active) {
        active.region = {
          useRegion: $("opt-use-region").checked,
          startSec: waveformStartSec,
          endSec: waveformEndSec,
          durationSec: waveformDurationSec,
        };
      }
    };
    $("wf-start").addEventListener("input", (e) => {
      waveformStartSec = Math.min(Number(e.target.value), Math.max(0, waveformEndSec - 0.5));
      e.target.value = String(waveformStartSec);
      $("opt-use-region").checked = true;
      updateWaveformSelectionUi();
      saveActiveRegion();
    });
    $("wf-end").addEventListener("input", (e) => {
      waveformEndSec = Math.max(Number(e.target.value), waveformStartSec + 0.5);
      e.target.value = String(waveformEndSec);
      $("opt-use-region").checked = true;
      updateWaveformSelectionUi();
      saveActiveRegion();
    });
    $("opt-use-region").addEventListener("change", saveActiveRegion);

    // Receipt Modal actions
    $("btn-receipt").addEventListener("click", () => {
      const active = callerQueue.find((c) => c.id === activeCallerId);
      const item =
        (lastReceiptItem && lastReceiptItem.result ? lastReceiptItem : null) ||
        (active && active.result ? active : null) ||
        (active && active.previewResult ? active.previewResult : null);
      if (item && item.result) openReceiptModal(item);
    });
    $("btn-close-receipt").addEventListener("click", closeAllModals);
    $("receipt-modal").addEventListener("click", (e) => {
      if (e.target === $("receipt-modal")) closeAllModals();
    });
    $("receipt-modal").addEventListener("keydown", (e) =>
      trapFocusInModal($("receipt-modal"), e)
    );
    $("btn-copy-receipt-txt").addEventListener("click", async () => {
      if (!lastReceiptItem) return;
      try {
        await navigator.clipboard.writeText(buildAsciiReceipt(lastReceiptItem));
        $("receipt-feedback").textContent = "ASCII receipt copied to clipboard!";
      } catch {
        $("receipt-feedback").textContent = "Clipboard unavailable in this context.";
      }
    });
    $("btn-download-receipt").addEventListener("click", () => {
      $("receipt-canvas").toBlob(async (blob) => {
        if (!blob) return;
        if (isTauri) {
          try {
            const buf = await blob.arrayBuffer();
            const saved = await window.__TAURI__.core.invoke("save_receipt_png", {
              pngBytes: Array.from(new Uint8Array(buf)),
            });
            $("receipt-feedback").textContent = saved
              ? `Saved receipt to ${saved}`
              : "Save cancelled.";
          } catch (e) {
            $("receipt-feedback").textContent = `Save failed: ${e}`;
          }
        } else {
          const a = document.createElement("a");
          a.download = "holdline2006_receipt.png";
          a.href = URL.createObjectURL(blob);
          a.click();
          setTimeout(() => URL.revokeObjectURL(a.href), 1000);
          $("receipt-feedback").textContent = "Downloaded PNG receipt!";
        }
      }, "image/png");
    });
    $("btn-copy-receipt-img").addEventListener("click", () => {
      $("receipt-canvas").toBlob(async (blob) => {
        if (!blob || !navigator.clipboard?.write || typeof ClipboardItem === "undefined") {
          $("receipt-feedback").textContent = "Image clipboard unsupported — use Download PNG!";
          return;
        }
        try {
          await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
          $("receipt-feedback").textContent = "Receipt PNG copied to clipboard!";
        } catch {
          $("receipt-feedback").textContent = "Clipboard blocked — use Download PNG!";
        }
      }, "image/png");
    });

    // A/B Player controls
    $("btn-ab-a").addEventListener("click", () => setAbChannel("a", true));
    $("btn-ab-b").addEventListener("click", () => setAbChannel("b", true));
    $("btn-play").addEventListener("click", () => {
      ensureAnalyserGraph();
      const el = currentAudio();
      if (el.paused) {
        el.play().catch(() => {
          showPlayError(lastReceiptItem);
        });
      } else {
        el.pause();
      }
    });
    $("seek-bar").addEventListener("input", (e) => {
      const el = currentAudio();
      const pct = Number(e.target.value) / 100;
      if (activeChannel === "a" && monitorWindowSec > 0) {
        el.currentTime = monitorTrimOffsetSec + pct * monitorWindowSec;
      } else if (Number.isFinite(el.duration) && el.duration > 0) {
        el.currentTime = pct * el.duration;
      }
    });
    bindAudioEvents(audioA);
    bindAudioEvents(audioB);

    $("btn-save-as").addEventListener("click", () => {
      const item = lastReceiptItem || callerQueue.find((c) => c.id === activeCallerId);
      if (item && item.result) api.saveAs(item);
    });
    $("btn-reveal").addEventListener("click", () => {
      const item = lastReceiptItem || callerQueue.find((c) => c.id === activeCallerId);
      if (item && item.result) api.revealInFolder(item);
    });
  }

  async function init() {
    syncMuteUi();
    updateRackVisibility();
    renderSignalBars();
    syncControlStates();
    wireEvents();
    startLcdVizLoop();

    try {
      const CORE_PRESET_IDS = ["dvla-dwp", "nuclear", "nokia-3310", "office-pbx"];
      const all = await api.getPresets();
      presets = all.filter((p) => CORE_PRESET_IDS.includes(p.id));
      renderPresets();
      const def = presets.find((p) => p.id === selectedPresetId) || presets[0];
      if (def) {
        selectedPresetId = def.id;
        applyPresetToRack(def);
        updateLcdPresetInfo();
      }
    } catch (e) {
      setLcd("BOOT ERROR", `Failed to load presets: ${e}`, "standby");
    }

    refreshHealth();
  }

  init();
})();
