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
    alwaysOpenRack: false,
    sfxEnabled: true,
    outputMode: "same", // "same" | "folder"
    outputDir: "",
    ffmpegPath: "",
    ffprobePath: "",
  };

  let settings = loadSettings();
  let presets = [];
  let selectedPresetId = "hold-queue";
  let signalBars = 5;
  let interruptionPath = null; // desktop path
  let interruptionFile = null; // web File object
  let rackManuallyOpen = false;
  let callerQueue = []; // { id, name, path?, file?, status, error?, result?, originalUrl?, destroyedUrl?, jobId? }
  let activeCallerId = null;
  let isProcessing = false;
  let holdTimerInterval = null;
  let holdSeconds = 0;
  let quipInterval = null;
  let activeChannel = "b"; // "a" = original, "b" = destroyed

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
      const params = new URLSearchParams();
      if (settings.ffmpegPath) params.set("ffmpeg_path", settings.ffmpegPath);
      if (settings.ffprobePath) params.set("ffprobe_path", settings.ffprobePath);
      const r = await fetch(`/api/health?${params.toString()}`);
      if (!r.ok) throw new Error(await r.text());
      return r.json();
    },

    async pickFiles() {
      if (isTauri) return window.__TAURI__.core.invoke("pick_files");
      return null;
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
        const endpoint = isPreview ? "/api/preview" : "/api/destroy";
        const r = await fetch(endpoint, { method: "POST", body: form });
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
    const open = settings.alwaysOpenRack || rackManuallyOpen;
    $("rack-body").classList.toggle("hidden", !open);
    $("btn-toggle-rack").setAttribute("aria-expanded", String(open));
    $("rack-chevron").textContent = settings.alwaysOpenRack
      ? "PINNED OPEN (SETTINGS)"
      : open
      ? "▲ COLLAPSE"
      : "▼ EXPAND";
  }

  function syncMuteUi() {
    $("mute-icon").textContent = settings.sfxEnabled ? "SFX ON" : "MUTED";
    $("btn-mute").classList.toggle("muted-on", !settings.sfxEnabled);
    $("set-sfx").checked = settings.sfxEnabled;
  }

  function renderPresets() {
    const grid = $("preset-grid");
    grid.innerHTML = "";
    presets.forEach((p, idx) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `preset-key${p.id === selectedPresetId ? " active" : ""}`;
      btn.innerHTML = `
        <div class="preset-key-top">
          <span>[${idx + 1}] ${p.label.toUpperCase()}</span>
          <span class="preset-key-rate">${p.mp3_bitrate}</span>
        </div>
        <div class="preset-key-tag">${p.tagline}</div>
      `;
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
    const fmt = $("adv-format").value.toUpperCase();
    const br = $("adv-bitrate").value;
    $("lcd-preset-info").textContent = `PRESET: ${label} · ${fmt === "MP3" ? `${br} MP3` : fmt}`;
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

  function gatherOptions() {
    const chimeEnabled = $("opt-chime-enable").checked;
    const loopEnabled = $("opt-loop-enable").checked;
    return {
      preset: selectedPresetId,
      bitrate: $("adv-bitrate").value,
      output_format: $("adv-format").value,
      trim_start_sec: null,
      loop_seconds: loopEnabled ? Number($("opt-loop-sec").value) || 30 : null,
      loops: loopEnabled ? Math.max(1, Number($("opt-loop-count").value) || 1) : 1,
      chime_every: chimeEnabled ? Number($("opt-chime-sec").value) || 15 : null,
      interruption_path: isTauri ? interruptionPath : null,
      interruption_every:
        interruptionPath || interruptionFile
          ? Number($("adv-intr-sec").value) || 15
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

  function addPathsToQueue(paths) {
    if (!paths || !paths.length) return;
    paths.forEach((p) => {
      const name = p.split(/[\\/]/).pop() || p;
      callerQueue.push({
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        name,
        path: p,
        status: "queued",
      });
    });
    onQueueChanged();
  }

  function addFilesToQueue(fileList) {
    const files = Array.from(fileList || []);
    if (!files.length) return;
    files.forEach((f) => {
      callerQueue.push({
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        name: f.name,
        file: f,
        status: "queued",
      });
    });
    onQueueChanged();
  }

  function onQueueChanged() {
    playReceiverClick();
    renderQueue();
    const pending = callerQueue.filter((c) => c.status === "queued" || c.status === "error").length;
    const total = callerQueue.length;
    $("btn-destroy").disabled = isProcessing || total === 0;
    $("btn-preview").disabled = isProcessing || total === 0;
    if (total === 0) {
      $("destroy-btn-sub").textContent = "Drop a file to patch through";
      setLcd("LINE READY — AWAITING CALLER AUDIO", HOLD_QUIPS[0], "standby");
    } else if (pending > 0) {
      $("destroy-btn-sub").textContent =
        pending === 1 ? `1 caller ready to crush` : `${pending} callers queued to crush`;
      setLcd(
        `INCOMING CALLER${total > 1 ? "S" : ""} (${total})`,
        `"Press DESTROY AUDIO to route ${total === 1 ? callerQueue[0].name : `${total} files`} through the PBX."`,
        "standby"
      );
    } else {
      $("destroy-btn-sub").textContent = "Re-destroy queue with current settings";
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

      li.innerHTML = `
        <div>
          <div class="queue-name" title="${item.name}">${item.name}</div>
          <div class="queue-meta">${meta}</div>
        </div>
        <span class="queue-badge ${item.status}">${badgeText}</span>
      `;
      li.addEventListener("click", () => {
        if (item.status === "done") {
          loadMonitorForCaller(item);
        }
      });
      list.appendChild(li);
    });
  }

  async function previewFirstCaller() {
    if (isProcessing || callerQueue.length === 0) return;
    const item = callerQueue.find((c) => c.id === activeCallerId) || callerQueue[0];
    if (!item) return;

    isProcessing = true;
    playReceiverClick();
    $("btn-destroy").disabled = true;
    $("btn-preview").disabled = true;
    startHoldTimer();
    setLcd(`5s INSTANT PREVIEW — ${item.name}`, undefined, "hold");

    try {
      const res = await api.destroyCaller(item, gatherOptions(), true);
      const previewItem = {
        ...item,
        name: `[5s PREVIEW] ${item.name}`,
        status: "done",
        result: res.result,
        jobId: res.jobId,
        originalUrl: res.originalUrl,
        destroyedUrl: res.destroyedUrl,
        isPreview: true,
      };
      loadMonitorForCaller(previewItem);
      playHoldChime();
      setLcd(
        "5s PREVIEW READY — AUDITION BELOW",
        `"Like how awful it sounds? Hit DESTROY AUDIO to render the full file."`,
        "done"
      );
      audioB.play().catch(() => {});
      $("btn-play").textContent = "❚❚ PAUSE";
    } catch (err) {
      setLcd("PREVIEW FAILED", String(err?.message || err), "standby");
    } finally {
      stopHoldTimer();
      isProcessing = false;
      $("btn-destroy").disabled = callerQueue.length === 0;
      $("btn-preview").disabled = callerQueue.length === 0;
    }
  }

  async function processQueue() {
    if (isProcessing || callerQueue.length === 0) return;
    isProcessing = true;
    playReceiverClick();
    $("btn-destroy").disabled = true;
    $("btn-preview").disabled = true;
    startHoldTimer();

    // If all items were already done, re-run them with new settings
    const hasPending = callerQueue.some((c) => c.status === "queued" || c.status === "error");
    if (!hasPending) {
      callerQueue.forEach((c) => {
        c.status = "queued";
        c.error = null;
      });
    }

    const options = gatherOptions();
    let successCount = 0;

    for (let i = 0; i < callerQueue.length; i++) {
      const item = callerQueue[i];
      if (item.status !== "queued" && item.status !== "error") continue;
      item.status = "processing";
      item.error = null;
      renderQueue();
      setLcd(
        `ON HOLD — CALLER #${47 + i} (${i + 1}/${callerQueue.length})`,
        undefined,
        "hold"
      );

      try {
        const res = await api.destroyCaller(item, options);
        item.status = "done";
        item.result = res.result;
        item.jobId = res.jobId;
        item.originalUrl = res.originalUrl;
        item.destroyedUrl = res.destroyedUrl;
        successCount += 1;
        renderQueue();
        loadMonitorForCaller(item);
      } catch (err) {
        item.status = "error";
        item.error = String(err?.message || err);
        renderQueue();
      }
    }

    stopHoldTimer();
    isProcessing = false;
    $("btn-destroy").disabled = callerQueue.length === 0;
    $("btn-preview").disabled = callerQueue.length === 0;
    $("destroy-btn-sub").textContent = "Re-destroy queue with current settings";

    if (successCount > 0) {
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
    renderQueue();
    stopPlayback();

    $("monitor-section").classList.remove("hidden");
    $("monitor-title").textContent = `LINE MONITOR // ${item.name}`;
    $("btn-reveal").classList.toggle("hidden", !isTauri);
    $("btn-save-as").textContent = isTauri ? "Save As…" : "Download";

    audioA.src = item.originalUrl;
    audioB.src = item.destroyedUrl;
    audioA.currentTime = 0;
    audioB.currentTime = 0;
    setAbChannel("b", false);

    const r = item.result;
    const inKb = (r.in_stats.bitrate_bps / 1000).toFixed(1);
    const outKb = (r.out_stats.bitrate_bps / 1000).toFixed(1);
    const savedPct =
      r.in_stats.size_bytes > 0
        ? ((1 - r.out_stats.size_bytes / r.in_stats.size_bytes) * 100).toFixed(1)
        : "0.0";

    $("telemetry-grid").innerHTML = `
      <div class="stat-card">
        <div class="stat-label">SIZE CRUSH</div>
        <div class="stat-value">${formatBytes(r.in_stats.size_bytes)} &rarr; ${formatBytes(r.out_stats.size_bytes)}</div>
      </div>
      <div class="stat-card">
        <div class="stat-label">BITRATE</div>
        <div class="stat-value">${inKb}k &rarr; ${outKb} kbps</div>
      </div>
      <div class="stat-card">
        <div class="stat-label">DIGNITY REMOVED</div>
        <div class="stat-value good">${savedPct}% smaller</div>
      </div>
      <div class="stat-card">
        <div class="stat-label">CODEC / HOPS</div>
        <div class="stat-value">${r.out_stats.codec_name.toUpperCase()} (${r.stages_run} stages)</div>
      </div>
    `;

    const wb = $("warnings-box");
    if (r.warnings && r.warnings.length > 0) {
      wb.classList.remove("hidden");
      wb.textContent = `PBX Notice: ${r.warnings.join(" | ")}`;
    } else {
      wb.classList.add("hidden");
    }
  }

  function setAbChannel(ch, keepPlaying = true) {
    const prev = currentAudio();
    const wasPlaying = !prev.paused;
    const t = prev.currentTime || 0;
    prev.pause();

    activeChannel = ch;
    $("btn-ab-a").classList.toggle("active", ch === "a");
    $("btn-ab-b").classList.toggle("active", ch === "b");

    const next = currentAudio();
    try {
      if (Number.isFinite(next.duration) && t < next.duration) {
        next.currentTime = t;
      } else {
        next.currentTime = 0;
      }
    } catch {}

    if (keepPlaying && wasPlaying) {
      next.play().catch(() => {});
    }
  }

  function bindAudioEvents(el) {
    el.addEventListener("timeupdate", () => {
      if (el !== currentAudio()) return;
      const dur = el.duration || 0;
      $("seek-bar").value = dur > 0 ? (el.currentTime / dur) * 100 : 0;
      $("time-readout").textContent = `${formatTime(el.currentTime)} / ${formatTime(dur)}`;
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
    } catch (e) {
      $("settings-ffmpeg-msg").textContent = `Health check failed: ${e}`;
    }
  }

  function wireEvents() {
    $("mode-pill").textContent = isTauri ? "DESKTOP" : "WEB MODE";
    $("desktop-only-settings").classList.toggle("hidden", !isTauri);

    // Mute button
    $("btn-mute").addEventListener("click", () => {
      settings.sfxEnabled = !settings.sfxEnabled;
      saveSettings();
      syncMuteUi();
      if (settings.sfxEnabled) playDtmf(0);
    });

    // Settings Modal
    $("btn-settings").addEventListener("click", () => {
      $("set-always-rack").checked = settings.alwaysOpenRack;
      $("set-sfx").checked = settings.sfxEnabled;
      $("set-output-mode").value = settings.outputMode;
      $("set-output-dir").value = settings.outputDir;
      $("set-ffmpeg").value = settings.ffmpegPath;
      $("set-ffprobe").value = settings.ffprobePath;
      $("custom-folder-row").classList.toggle("hidden", settings.outputMode !== "folder");
      $("settings-modal").classList.remove("hidden");
    });

    const closeModal = () => $("settings-modal").classList.add("hidden");
    $("btn-close-settings").addEventListener("click", closeModal);
    $("settings-modal").addEventListener("click", (e) => {
      if (e.target === $("settings-modal")) closeModal();
    });

    $("set-always-rack").addEventListener("change", (e) => {
      settings.alwaysOpenRack = e.target.checked;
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
      if (settings.alwaysOpenRack) return;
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
    $("adv-format").addEventListener("change", updateLcdPresetInfo);
    $("adv-bitrate").addEventListener("change", updateLcdPresetInfo);

    $("btn-reset-rack").addEventListener("click", () => {
      const p = presets.find((x) => x.id === selectedPresetId);
      if (p) applyPresetToRack(p);
      updateLcdPresetInfo();
    });

    // Browse & Drop Zone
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
            setLcd(
              `STAGE ${p.stage_index}/${p.total_stages} · ${p.label.toUpperCase()}`,
              undefined,
              "hold"
            );
          }
        })
        .catch(() => {});
    }

    // A/B Player controls
    $("btn-ab-a").addEventListener("click", () => setAbChannel("a", true));
    $("btn-ab-b").addEventListener("click", () => setAbChannel("b", true));
    $("btn-play").addEventListener("click", () => {
      const el = currentAudio();
      if (el.paused) {
        el.play().catch(() => {});
        $("btn-play").textContent = "❚❚ PAUSE";
      } else {
        el.pause();
        $("btn-play").textContent = "▶ PLAY";
      }
    });
    $("seek-bar").addEventListener("input", (e) => {
      const el = currentAudio();
      if (Number.isFinite(el.duration) && el.duration > 0) {
        el.currentTime = (Number(e.target.value) / 100) * el.duration;
      }
    });
    bindAudioEvents(audioA);
    bindAudioEvents(audioB);

    $("btn-save-as").addEventListener("click", () => {
      const item = callerQueue.find((c) => c.id === activeCallerId);
      if (item && item.status === "done") api.saveAs(item);
    });
    $("btn-reveal").addEventListener("click", () => {
      const item = callerQueue.find((c) => c.id === activeCallerId);
      if (item && item.status === "done") api.revealInFolder(item);
    });
  }

  async function init() {
    syncMuteUi();
    updateRackVisibility();
    renderSignalBars();
    wireEvents();

    try {
      presets = await api.getPresets();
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
