/* NowBar Modular Widget SDK (100% offline, SSE + 60fps progress + album color extraction) */
(function () {
  "use strict";

  const root = document.getElementById("nb-root");
  if (!root) return;

  const params = new URLSearchParams(window.location.search);
  const pinnedSkin = params.get("skin") || "";
  const aspectParam = params.get("aspect") || "";
  const initialSkin = root.getAttribute("data-skin") || "";

  const slots = {
    artwork: root.querySelector('[data-slot="artwork"]'),
    source: root.querySelector('[data-slot="source"]'),
    statusLabel: root.querySelector('[data-slot="status-label"]'),
    visualizer: root.querySelector('[data-slot="visualizer"]'),
    title: root.querySelector('[data-slot="title"]'),
    artist: root.querySelector('[data-slot="artist"]'),
    album: root.querySelector('[data-slot="album"]'),
    progressFill: root.querySelector('[data-slot="progress-fill"]'),
    timeCurrent: root.querySelector('[data-slot="time-current"]'),
    timeTotal: root.querySelector('[data-slot="time-total"]'),
  };

  let latestPayload = null;
  let lastTrackKey = "";
  let lastArtworkKey = "";
  let lastSyncLocalMs = performance.now();
  let lastSyncPositionMs = 0;
  let sse = null;
  let reconnectTimer = null;
  let audioSse = null;
  let audioReconnectTimer = null;
  let audioState = {
    active: false,
    level: 0,
    bands: new Array(16).fill(0),
    wave: new Array(32).fill(0),
    updatedAt: 0,
  };
  let animFrameId = null;
  let lastPctStr = "";
  let lastCurrStr = "";
  let lastTotalStr = "";
  let isWidgetHidden = false;
  let cachedVizColors = ["#a855f7", "#ec4899", "#38bdf8"];
  let cachedArtBox = { valid: false, left: 0, top: 0, aw: 0, ah: 0, radius: 0, display: true };
  let cachedCardDisplay = true;
  let cachedCardSize = { cw: 0, ch: 0 };
  let cardResizeObserver = null;
  let settledZero = false;

  const STATUS_TEXT = {
    playing: "SONANDO",
    paused: "PAUSA",
    stopped: "DETENIDO",
  };

  function formatTime(ms) {
    const totalSec = Math.max(0, Math.floor((ms || 0) / 1000));
    const hrs = Math.floor(totalSec / 3600);
    const mins = Math.floor((totalSec % 3600) / 60);
    const secs = totalSec % 60;
    const secStr = secs < 10 ? "0" + secs : String(secs);
    if (hrs > 0) {
      const minStr = mins < 10 ? "0" + mins : String(mins);
      return hrs + ":" + minStr + ":" + secStr;
    }
    return mins + ":" + secStr;
  }

  function updateMarquee(el) {
    if (!el || !el.parentElement) return;
    const wrap = el.parentElement;
    wrap.classList.remove("nb-is-scrolling");
    wrap.style.removeProperty("--nb-marquee-distance");
    wrap.style.removeProperty("--nb-marquee-duration");

    requestAnimationFrame(() => {
      const overflow = el.scrollWidth - wrap.clientWidth;
      if (overflow > 6) {
        const dist = -(overflow + 12);
        const duration = Math.max(7, Math.min(26, overflow / 18 + 5));
        wrap.style.setProperty("--nb-marquee-distance", dist + "px");
        wrap.style.setProperty("--nb-marquee-duration", duration.toFixed(1) + "s");
        wrap.classList.add("nb-is-scrolling");
      }
    });
  }

  function extractAlbumColor(imgEl) {
    try {
      const canvas = document.createElement("canvas");
      canvas.width = 16;
      canvas.height = 16;
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      if (!ctx) return;
      ctx.drawImage(imgEl, 0, 0, 16, 16);
      const data = ctx.getImageData(0, 0, 16, 16).data;

      let bestR = 124;
      let bestG = 108;
      let bestB = 255;
      let bestScore = -1;

      for (let i = 0; i < data.length; i += 4) {
        const r = data[i];
        const g = data[i + 1];
        const b = data[i + 2];
        const a = data[i + 3];
        if (a < 128) continue;

        const max = Math.max(r, g, b);
        const min = Math.min(r, g, b);
        const lum = (max + min) / 510;
        const sat = max === 0 ? 0 : (max - min) / max;

        // Avoid near-black and near-white pixels
        if (lum < 0.14 || lum > 0.90) continue;

        const score = sat * 2.2 + (1 - Math.abs(lum - 0.55));
        if (score > bestScore) {
          bestScore = score;
          bestR = r;
          bestG = g;
          bestB = b;
        }
      }

      const hex =
        "#" +
        [bestR, bestG, bestB]
          .map((n) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0"))
          .join("");

      document.documentElement.style.setProperty("--album-color", hex);
      document.documentElement.style.setProperty(
        "--album-color-rgb",
        `${Math.round(bestR)}, ${Math.round(bestG)}, ${Math.round(bestB)}`
      );
    } catch (_) {
      // Ignore canvas taint/decode failures
    }
  }

  function applySkinOptions(payload) {
    const skinId = pinnedSkin || payload.active_skin || initialSkin;
    const skins = Array.isArray(payload.skins) ? payload.skins : [];
    const manifest = skins.find((s) => s.id === skinId);
    const savedMap = (payload.config && payload.config.skin_options && payload.config.skin_options[skinId]) || {};
    const merged = {};

    if (manifest && Array.isArray(manifest.options)) {
      for (const opt of manifest.options) {
        merged[opt.key] = opt.key in savedMap ? savedMap[opt.key] : opt.default;
      }
    }
    if (!manifest || !manifest.builtin) {
      for (const k of Object.keys(savedMap)) {
        if (!(k in merged)) merged[k] = savedMap[k];
      }
    }

    const activeAttrs = new Set(
      Object.keys(merged)
        .map((k) => k.replace(/[^a-zA-Z0-9_-]/g, "").toLowerCase())
        .filter(Boolean)
        .map((k) => "data-opt-" + k)
    );
    for (const attr of Array.from(root.attributes)) {
      if (attr.name.startsWith("data-opt-") && !activeAttrs.has(attr.name)) {
        root.removeAttribute(attr.name);
      }
    }

    for (const [k, val] of Object.entries(merged)) {
      const safeKey = k.replace(/[^a-zA-Z0-9_-]/g, "");
      if (!safeKey) continue;
      root.style.setProperty("--opt-" + safeKey, String(val));
      root.setAttribute("data-opt-" + safeKey.toLowerCase(), String(val));
    }

    if (window.NowBarSkin && typeof window.NowBarSkin.onOptions === "function") {
      try {
        window.NowBarSkin.onOptions(merged, root);
      } catch (e) {
        console.error("NowBarSkin.onOptions error:", e);
      }
    }
  }

  function updateArtwork(media) {
    if (!slots.artwork) return;
    const hasArt = Boolean(media.has_artwork && media.artwork_id);
    root.setAttribute("data-has-artwork", hasArt ? "true" : "false");

    if (!hasArt) {
      lastArtworkKey = "";
      slots.artwork.removeAttribute("src");
      document.documentElement.style.setProperty("--album-color", "#7c6cff");
      document.documentElement.style.setProperty("--album-color-rgb", "124, 108, 255");
      return;
    }

    const artKey = media.artwork_id + (media.demo ? "-demo" : "");
    if (artKey !== lastArtworkKey) {
      lastArtworkKey = artKey;
      slots.artwork.onload = () => extractAlbumColor(slots.artwork);
      slots.artwork.src = "/api/artwork?v=" + encodeURIComponent(media.artwork_id);
    }
  }

  function applyState(payload) {
    if (!payload) return;
    latestPayload = payload;

    // Hot-swap to new active skin when not pinned via ?skin=
    if (!pinnedSkin && payload.active_skin && payload.active_skin !== initialSkin) {
      window.location.reload();
      return;
    }

    const media = payload.media || {};
    const cfg = payload.config || {};
    const status = media.status || "stopped";

    root.setAttribute("data-state", status);
    root.setAttribute("data-demo", payload.demo_mode ? "true" : "false");
    root.setAttribute("data-show-artwork", cfg.show_artwork !== false ? "true" : "false");
    root.setAttribute("data-show-progress", cfg.show_progress !== false ? "true" : "false");
    root.setAttribute("data-show-source", cfg.show_source_badge !== false ? "true" : "false");
    const prevAspect = root.getAttribute("data-aspect") || "horizontal";
    const nextAspect = aspectParam || cfg.layout_aspect || "horizontal";
    root.setAttribute("data-aspect", nextAspect);
    root.setAttribute("data-viz-style", cfg.viz_style || "auto");
    root.setAttribute("data-viz-pos", cfg.viz_position || "both");
    root.setAttribute("data-show-album", cfg.show_album !== false ? "true" : "false");
    root.setAttribute("data-border-fx", cfg.card_border_effect || "none");
    root.setAttribute("data-cover-fx", cfg.cover_effect || "none");
    root.setAttribute("data-track-anim", cfg.track_transition || "fade");
    root.setAttribute("data-progress-style", cfg.progress_style || "default");

    const scale = typeof cfg.widget_scale === "number" ? cfg.widget_scale : 1.0;
    document.documentElement.style.setProperty("--nb-scale", String(scale));
    const opacity = typeof cfg.widget_opacity === "number" ? cfg.widget_opacity : 1.0;
    document.documentElement.style.setProperty("--nb-opacity", String(Math.min(1, Math.max(0.4, opacity))));

    const shouldHide =
      !payload.demo_mode &&
      ((status === "paused" && cfg.hide_when_paused) ||
        (status === "stopped" && cfg.hide_when_stopped));
    isWidgetHidden = shouldHide;
    root.setAttribute("data-hidden", shouldHide ? "true" : "false");

    const titleText = media.title || (status === "stopped" ? "Sin reproducción" : "Pista desconocida");
    const artistText = media.artist || (status === "stopped" ? "Reproduce música en tu PC" : "Artista desconocido");
    const albumText = media.album || "";
    const sourceText = media.source_name || media.source_app || "NowBar";

    if (slots.title && slots.title.textContent !== titleText) {
      slots.title.textContent = titleText;
      updateMarquee(slots.title);
    }
    if (slots.artist && slots.artist.textContent !== artistText) {
      slots.artist.textContent = artistText;
      updateMarquee(slots.artist);
    }
    if (slots.album && slots.album.textContent !== albumText) {
      slots.album.textContent = albumText;
      updateMarquee(slots.album);
    }
    if (slots.source) {
      slots.source.textContent = sourceText;
    }
    if (slots.statusLabel) {
      slots.statusLabel.textContent = STATUS_TEXT[status] || status.toUpperCase();
    }

    lastSyncPositionMs = Number(media.position_ms || 0);
    lastSyncLocalMs = performance.now();

    updateArtwork(media);
    applySkinOptions(payload);
    if (nextAspect !== prevAspect) {
      requestAnimationFrame(() => refreshStaticVizCache());
    }
    refreshStaticVizCache();
    if (resolveVizStyle() === "off") {
      disconnectAudioSSE();
    } else if (!audioSse && !audioReconnectTimer) {
      connectAudioSSE();
    }
    ensureRafRunning();

    const trackKey = [media.source_app || "", titleText, artistText, albumText].join("|");
    const trackChanged = trackKey !== lastTrackKey;
    if (trackChanged) {
      lastTrackKey = trackKey;
      root.classList.remove("nb-track-change");
      void root.offsetWidth;
      root.classList.add("nb-track-change");

      if (window.NowBarSkin && typeof window.NowBarSkin.onTrackChange === "function") {
        try {
          window.NowBarSkin.onTrackChange(payload, sdkContext);
        } catch (e) {
          console.error("NowBarSkin.onTrackChange error:", e);
        }
      }
    }

    if (window.NowBarSkin && typeof window.NowBarSkin.onState === "function") {
      try {
        window.NowBarSkin.onState(payload, sdkContext);
      } catch (e) {
        console.error("NowBarSkin.onState error:", e);
      }
    }
  }

  // ==================== UNIFIED GLOWING CANVAS VISUALIZER ENGINE ====================
  const vizCardCanvas = document.createElement("canvas");
  vizCardCanvas.className = "nb-card-viz-canvas";
  vizCardCanvas.setAttribute("aria-hidden", "true");

  const vizArtCanvas = document.createElement("canvas");
  vizArtCanvas.className = "nb-art-viz-canvas";
  vizArtCanvas.setAttribute("aria-hidden", "true");

  const cardEl = root.querySelector(".nb-card");
  const artWrapEl = root.querySelector(".nb-artwork-wrap");
  if (cardEl) {
    cardEl.insertBefore(vizCardCanvas, cardEl.firstChild);
    cardEl.insertBefore(vizArtCanvas, vizCardCanvas.nextSibling);
  }

  let vizBands = new Array(16).fill(0);
  let vizPeaks = new Array(16).fill(0);
  let vizWave = new Array(32).fill(0);
  let vizPhase = 0;

  function resolveVizStyle() {
    const raw = (root.getAttribute("data-viz-style") || "auto").toLowerCase();
    if (raw !== "auto") return raw;
    const skin = (pinnedSkin || (latestPayload && latestPayload.active_skin) || initialSkin || "").toLowerCase();
    if (skin === "retrowave") return "mirror";
    if (skin === "pixelart") return "dots";
    if (skin === "cyber-sakura") return "waves";
    if (skin === "frutiger-aero") return "waves";
    if (skin === "minimalist") return "bars";
    if (skin === "vinyl-cassette") return "bars";
    return "bars";
  }

  function resolveVizColors() {
    const skin = (pinnedSkin || (latestPayload && latestPayload.active_skin) || initialSkin || "").toLowerCase();
    const cs = getComputedStyle(root);
    const pick = (name) => (cs.getPropertyValue(name) || "").trim();

    if (skin === "pixelart") {
      return [
        pick("--px-accent") || "#a855f7",
        pick("--px-accent-2") || "#ec4899",
        pick("--px-sub") || "#38bdf8",
      ];
    }
    if (skin === "cyber-sakura") {
      return [
        pick("--cs-accent") || "#c084fc",
        "#ec4899",
        pick("--cs-accent-2") || "#38bdf8",
      ];
    }
    if (skin === "frutiger-aero") {
      return [
        pick("--fa-accent-2") || "#4ade80",
        pick("--fa-accent") || "#38bdf8",
        "#a855f7",
      ];
    }
    if (skin === "vinyl-cassette") {
      return [
        pick("--vc-label") || "#e76f51",
        pick("--vc-accent") || "#f4a261",
        pick("--vc-accent-2") || "#38bdf8",
      ];
    }
    if (skin === "retrowave") {
      return [
        pick("--rw-accent") || "#ff2a85",
        "#a855f7",
        pick("--rw-cyan") || "#00f0ff",
      ];
    }
    if (skin === "minimalist") {
      return [
        pick("--mn-accent") || "#7c6cff",
        "#ec4899",
        "#38bdf8",
      ];
    }
    if (skin === "holo-prism") {
      return [
        pick("--hp-accent") || "#ff71ce",
        pick("--hp-accent-2") || "#01cdfe",
        "#b967ff",
      ];
    }
    if (skin === "arcade-crt") {
      return [
        pick("--ac-accent") || "#39ff14",
        pick("--ac-accent-2") || "#ffcc00",
        "#00e5ff",
      ];
    }
    if (skin === "kawaii-pastel") {
      return [
        pick("--kp-accent") || "#ff8fab",
        pick("--kp-accent-2") || "#a2d2ff",
        "#cdb4db",
      ];
    }
    if (skin === "tactical-mecha") {
      return [
        pick("--tm-accent") || "#00f0ff",
        pick("--tm-accent-2") || "#ff9f1c",
        "#f43f5e",
      ];
    }
    if (skin === "lofi-polaroid") {
      return [
        pick("--lp-accent") || "#e07a5f",
        pick("--lp-accent-2") || "#81b29a",
        "#f2cc8f",
      ];
    }
    return ["#a855f7", "#ec4899", "#38bdf8"];
  }

  function refreshStaticVizCache() {
    cachedVizColors = resolveVizColors();
    cachedCardDisplay = Boolean(cardEl && getComputedStyle(vizCardCanvas).display !== "none");
    if (cardEl) {
      cachedCardSize = {
        cw: Math.max(200, cardEl.clientWidth),
        ch: Math.max(90, cardEl.clientHeight),
      };
    }
    if (artWrapEl && cardEl) {
      const artDisplay = getComputedStyle(vizArtCanvas).display !== "none";
      const aw = artWrapEl.offsetWidth;
      const ah = artWrapEl.offsetHeight;
      const pad = 16;
      const radius = parseFloat(getComputedStyle(artWrapEl).borderTopLeftRadius) || 0;
      const left = artWrapEl.offsetLeft - pad;
      const top = artWrapEl.offsetTop - pad;
      const w = aw + pad * 2;
      const h = ah + pad * 2;
      cachedArtBox = { valid: aw >= 20 && ah >= 20, left, top, aw, ah, w, h, radius, display: artDisplay };
      if (cachedArtBox.valid) {
        vizArtCanvas.style.left = left + "px";
        vizArtCanvas.style.top = top + "px";
        vizArtCanvas.style.width = w + "px";
        vizArtCanvas.style.height = h + "px";
      }
    }
  }

  function updateVizSignal() {
    vizPhase += 0.085;
    const status = (latestPayload && latestPayload.media && latestPayload.media.status) || "stopped";
    const isDemo = Boolean(latestPayload && latestPayload.demo_mode);
    const hasReal = Boolean(audioState && audioState.active);
    const shouldAnimate = hasReal || status === "playing" || isDemo;

    for (let i = 0; i < 16; i++) {
      let target = 0;
      if (hasReal && audioState.bands) {
        target = Number(audioState.bands[i] || 0);
      } else if (shouldAnimate) {
        const beat = Math.pow(Math.max(0, Math.sin(vizPhase * 1.45)), 3) * (i < 5 ? 36 : 14);
        const harm =
          0.45 +
          0.32 * Math.sin(vizPhase * 1.2 + i * 0.62) +
          0.23 * Math.cos(vizPhase * 2.1 - i * 0.44);
        target = Math.max(10, Math.min(98, harm * 68 + beat));
      }
      vizBands[i] = target >= vizBands[i] ? vizBands[i] * 0.35 + target * 0.65 : vizBands[i] * 0.78 + target * 0.22;
      if (vizBands[i] > vizPeaks[i]) {
        vizPeaks[i] = vizBands[i];
      } else {
        vizPeaks[i] = Math.max(0, vizPeaks[i] - 0.85);
      }
    }

    for (let i = 0; i < 32; i++) {
      let targetW = 0;
      if (hasReal && audioState.wave) {
        targetW = Number(audioState.wave[i] || 0);
      } else if (shouldAnimate) {
        targetW =
          (Math.sin(vizPhase * 1.8 + i * 0.42) * 0.56 +
            Math.sin(vizPhase * 3.3 - i * 0.75) * 0.36 +
            Math.cos(vizPhase * 0.9 + i * 0.22) * 0.2) *
          68;
      }
      vizWave[i] = vizWave[i] * 0.45 + targetW * 0.55;
    }

    return shouldAnimate;
  }

  function makeHorizGrad(ctx, w, colors) {
    const g = ctx.createLinearGradient(0, 0, w, 0);
    g.addColorStop(0, colors[0]);
    g.addColorStop(0.5, colors[1]);
    g.addColorStop(1, colors[2]);
    return g;
  }

  function drawCardVisualizer(style, colors, active) {
    if (!cardEl || !cachedCardDisplay) return;
    const cw = cachedCardSize.cw || 200;
    const ch = cachedCardSize.ch || 90;
    if (vizCardCanvas.width !== cw || vizCardCanvas.height !== ch) {
      vizCardCanvas.width = cw;
      vizCardCanvas.height = ch;
    }
    const ctx = vizCardCanvas.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, cw, ch);
    if (!active && vizBands.every((v) => v < 1.5)) return;

    const grad = makeHorizGrad(ctx, cw, colors);
    const baseY = ch - 18;
    const maxH = ch * 0.46;

    if (style === "bars") {
      const cols = 28;
      const gap = 3;
      const bw = Math.max(4, (cw - 24 - (cols - 1) * gap) / cols);
      const startX = 12;
      ctx.save();
      for (let i = 0; i < cols; i++) {
        const bIdx = Math.min(15, Math.floor((i / (cols - 1)) * 15));
        const val = vizBands[bIdx] / 100;
        const barH = val * maxH;
        const x = startX + i * (bw + gap);
        const segH = 3.5;
        const segGap = 2;
        const numSegs = Math.floor(barH / (segH + segGap));

        ctx.fillStyle = grad;
        ctx.globalAlpha = 0.28;
        for (let s = 0; s < numSegs; s++) {
          const sy = baseY - (s + 1) * (segH + segGap);
          ctx.fillRect(x, sy, bw, segH);
        }

        // Peak cap
        const peakY = baseY - (vizPeaks[bIdx] / 100) * maxH - 4;
        ctx.globalAlpha = 0.45;
        ctx.fillStyle = "#ffffff";
        ctx.fillRect(x, peakY, bw, 2);

        // Soft bottom mirror reflection
        ctx.fillStyle = grad;
        ctx.globalAlpha = 0.12;
        ctx.fillRect(x, baseY + 2, bw, Math.min(14, barH * 0.28));
      }
      ctx.restore();
    } else if (style === "dots") {
      const cols = 26;
      const stepX = (cw - 24) / cols;
      ctx.save();
      ctx.fillStyle = grad;
      for (let i = 0; i < cols; i++) {
        const bIdx = Math.min(15, Math.floor((i / (cols - 1)) * 15));
        const val = vizBands[bIdx] / 100;
        const rows = Math.max(1, Math.round(val * 10));
        const x = 14 + i * stepX;
        for (let r = 0; r < rows; r++) {
          const y = baseY - r * 6 - 3;
          ctx.globalAlpha = 0.18 + (r / 10) * 0.24;
          ctx.beginPath();
          ctx.arc(x, y, 2.2, 0, Math.PI * 2);
          ctx.fill();
        }
        // Bright peak dot + reflection
        ctx.globalAlpha = 0.5;
        ctx.fillStyle = "#ffffff";
        ctx.beginPath();
        ctx.arc(x, baseY - rows * 6 - 3, 2.3, 0, Math.PI * 2);
        ctx.fill();
        ctx.fillStyle = grad;
        ctx.globalAlpha = 0.10;
        for (let r = 0; r < Math.min(3, rows); r++) {
          ctx.beginPath();
          ctx.arc(x, baseY + 4 + r * 5, 2, 0, Math.PI * 2);
          ctx.fill();
        }
      }
      ctx.restore();
    } else if (style === "waves") {
      const amp = ch * 0.26;
      const midY = ch - 30;
      ctx.save();
      for (let layer = 0; layer < 3; layer++) {
        ctx.beginPath();
        ctx.lineWidth = layer === 0 ? 2.4 : 1.6;
        ctx.strokeStyle = layer === 1 ? "#ffffff" : grad;
        ctx.globalAlpha = layer === 0 ? 0.52 : layer === 1 ? 0.30 : 0.38;
        const pts = 32;
        const step = cw / (pts - 1);
        for (let i = 0; i < pts; i++) {
          const x = i * step;
          const env = Math.sin((i / (pts - 1)) * Math.PI);
          const idx = (i + layer * 3) % 32;
          const bandBoost = vizBands[Math.floor(i / 2)] / 100;
          const wv = vizWave[idx] / 100;
          const y = midY + (wv * (0.65 + layer * 0.2) - bandBoost * 0.28) * amp * (0.35 + 0.65 * env);
          if (i === 0) ctx.moveTo(x, y);
          else {
            const px = (i - 1) * step;
            const pIdx = (i - 1 + layer * 3) % 32;
            const pEnv = Math.sin(((i - 1) / (pts - 1)) * Math.PI);
            const pBand = vizBands[Math.floor((i - 1) / 2)] / 100;
            const py = midY + ((vizWave[pIdx] / 100) * (0.65 + layer * 0.2) - pBand * 0.28) * amp * (0.35 + 0.65 * pEnv);
            ctx.quadraticCurveTo(px, py, (px + x) * 0.5, (py + y) * 0.5);
          }
        }
        ctx.stroke();
      }
      ctx.restore();
    } else if (style === "mirror") {
      const cols = 42;
      const midY = ch * 0.54;
      const stepX = (cw - 20) / cols;
      ctx.save();
      ctx.fillStyle = grad;
      ctx.globalAlpha = 0.28;
      for (let i = 0; i < cols; i++) {
        const bIdx = Math.min(15, Math.floor((i / (cols - 1)) * 15));
        const val = vizBands[bIdx] / 100;
        const hHalf = Math.max(3, val * (ch * 0.34));
        const x = 10 + i * stepX;
        ctx.fillRect(x, midY - hHalf, 3, hHalf * 2);
      }
      ctx.globalAlpha = 0.42;
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(10, midY - 0.7, cw - 20, 1.4);
      ctx.restore();
    } else if (style === "spikes") {
      const cols = 46;
      const stepX = (cw - 20) / cols;
      ctx.save();
      for (let i = 0; i < cols; i++) {
        const bIdx = Math.min(15, Math.floor((i / (cols - 1)) * 15));
        const val = vizBands[bIdx] / 100;
        const h = val * maxH;
        const x = 10 + i * stepX;
        ctx.fillStyle = grad;
        ctx.globalAlpha = 0.36;
        ctx.fillRect(x, baseY - h, 2.5, h);
        ctx.fillStyle = "#ffffff";
        ctx.globalAlpha = 0.55;
        ctx.fillRect(x, baseY - h - 2.5, 2.5, 2);
        ctx.fillStyle = grad;
        ctx.globalAlpha = 0.12;
        ctx.fillRect(x, baseY + 2, 2.5, h * 0.25);
      }
      ctx.restore();
    } else if (style === "pulse-ring") {
      const bass = (vizBands[0] + vizBands[1] + vizBands[2]) / 300;
      const mid = (vizBands[5] + vizBands[6] + vizBands[7]) / 300;
      const cx = cw * 0.5;
      const cy = ch * 0.5;
      const maxR = Math.max(cw, ch) * 0.48;
      ctx.save();
      for (let rIdx = 0; rIdx < 3; rIdx++) {
        const energy = rIdx === 0 ? bass : rIdx === 1 ? mid : (bass + mid) * 0.5;
        const rad = Math.max(14, (0.28 + rIdx * 0.26 + energy * 0.35) * maxR);
        ctx.strokeStyle = colors[rIdx % colors.length];
        ctx.globalAlpha = 0.16 + energy * 0.24;
        ctx.lineWidth = 2 + energy * 2.5;
        ctx.beginPath();
        ctx.ellipse(cx, cy, rad, rad * 0.44, 0, 0, Math.PI * 2);
        ctx.stroke();
      }
      ctx.restore();
    } else if (style === "aurora-ribbon") {
      ctx.save();
      const ribbonGrad = ctx.createLinearGradient(0, ch * 0.25, cw, ch);
      ribbonGrad.addColorStop(0, colors[0]);
      ribbonGrad.addColorStop(0.5, colors[1]);
      ribbonGrad.addColorStop(1, colors[2]);
      ctx.fillStyle = ribbonGrad;
      ctx.globalAlpha = 0.26;
      ctx.beginPath();
      ctx.moveTo(0, ch);
      const pts = 28;
      for (let i = 0; i < pts; i++) {
        const x = (i / (pts - 1)) * cw;
        const bVal = vizBands[Math.min(15, Math.floor((i / (pts - 1)) * 15))] / 100;
        const wv = vizWave[i % 32] / 100;
        const y = ch * 0.62 - bVal * (ch * 0.42) + wv * 12;
        ctx.lineTo(x, y);
      }
      ctx.lineTo(cw, ch);
      ctx.closePath();
      ctx.fill();
      ctx.restore();
    } else if (style === "pixel-blocks") {
      const cols = 18;
      const bw = Math.max(6, (cw - 24) / cols - 4);
      const stepX = (cw - 24) / cols;
      ctx.save();
      for (let i = 0; i < cols; i++) {
        const bIdx = Math.min(15, Math.floor((i / (cols - 1)) * 15));
        const val = vizBands[bIdx] / 100;
        const blocks = Math.max(1, Math.round(val * 8));
        const x = 12 + i * stepX;
        ctx.fillStyle = colors[i % colors.length];
        ctx.globalAlpha = 0.34;
        for (let b = 0; b < blocks; b++) {
          ctx.fillRect(x, baseY - (b + 1) * 7, bw, 5);
        }
        const pkBlocks = Math.max(blocks, Math.round((vizPeaks[bIdx] / 100) * 8));
        ctx.fillStyle = "#ffffff";
        ctx.globalAlpha = 0.55;
        ctx.fillRect(x, baseY - (pkBlocks + 1) * 7, bw, 4);
      }
      ctx.restore();
    } else if (style === "spectrum-arc") {
      ctx.save();
      ctx.beginPath();
      ctx.moveTo(0, ch);
      const pts = 32;
      for (let i = 0; i < pts; i++) {
        const x = (i / (pts - 1)) * cw;
        const bIdx = Math.min(15, Math.floor((i / (pts - 1)) * 15));
        const val = vizBands[bIdx] / 100;
        const arch = Math.sin((i / (pts - 1)) * Math.PI);
        const y = ch - 8 - val * (ch * 0.56) * (0.45 + 0.55 * arch);
        ctx.lineTo(x, y);
      }
      ctx.lineTo(cw, ch);
      ctx.closePath();
      ctx.fillStyle = grad;
      ctx.globalAlpha = 0.24;
      ctx.fill();
      ctx.strokeStyle = "#ffffff";
      ctx.globalAlpha = 0.45;
      ctx.lineWidth = 1.6;
      ctx.stroke();
      ctx.restore();
    }
  }

  function drawArtworkVisualizer(style, colors, active) {
    if (!artWrapEl || !cardEl || !cachedArtBox.display || !cachedArtBox.valid) return;
    const { aw, ah, w, h, radius } = cachedArtBox;
    const pad = 16;

    if (vizArtCanvas.width !== w || vizArtCanvas.height !== h) {
      vizArtCanvas.width = w;
      vizArtCanvas.height = h;
    }
    const ctx = vizArtCanvas.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, w, h);
    if (!active && vizBands.every((v) => v < 1.5)) return;

    const isCircle = radius >= aw * 0.38;

    ctx.save();
    if (isCircle) {
      const cx = w * 0.5;
      const cy = h * 0.5;
      const baseR = Math.min(aw, ah) * 0.5 + 2;
      const count = 44;
      for (let i = 0; i < count; i++) {
        const angle = (i / count) * Math.PI * 2 - Math.PI * 0.5;
        const bIdx = Math.floor(((i % 22) / 22) * 16);
        const val = vizBands[bIdx] / 100;
        const len = 3 + val * (pad - 3);
        const c = colors[i % colors.length];

        const x0 = cx + Math.cos(angle) * baseR;
        const y0 = cy + Math.sin(angle) * baseR;
        const x1 = cx + Math.cos(angle) * (baseR + len);
        const y1 = cy + Math.sin(angle) * (baseR + len);

        ctx.strokeStyle = c;
        ctx.lineWidth = style === "spikes" ? 2 : 3;
        ctx.lineCap = style === "dots" ? "round" : "butt";

        if (style === "dots" || style === "pixel-blocks") {
          ctx.fillStyle = c;
          ctx.beginPath();
          ctx.arc(x1, y1, style === "pixel-blocks" ? 2.5 : 2.1, 0, Math.PI * 2);
          ctx.fill();
        } else {
          ctx.beginPath();
          ctx.moveTo(x0, y0);
          ctx.lineTo(x1, y1);
          ctx.stroke();
        }
      }
      if (style === "pulse-ring") {
        const avg = (vizBands[0] + vizBands[2] + vizBands[4]) / 300;
        ctx.strokeStyle = colors[0];
        ctx.lineWidth = 2.2;
        ctx.globalAlpha = 0.4 + avg * 0.45;
        ctx.beginPath();
        ctx.arc(cx, cy, baseR + 4 + avg * (pad - 6), 0, Math.PI * 2);
        ctx.stroke();
      }
    } else {
      // Draw illuminated equalizer bars around all 4 sides of the cover art
      const perSide = 12;
      const innerLeft = pad - 1;
      const innerTop = pad - 1;
      const innerRight = pad + aw + 1;
      const innerBottom = pad + ah + 1;

      const drawTick = (x0, y0, dx, dy, val, c) => {
        const len = 3 + val * (pad - 4);
        ctx.strokeStyle = c;
        ctx.fillStyle = c;
        ctx.lineWidth = style === "spikes" ? 2 : 3.2;
        if (style === "dots" || style === "pixel-blocks") {
          const dotsN = Math.max(1, Math.round(val * 3));
          for (let d = 0; d < dotsN; d++) {
            const dist = 3 + d * 4.2;
            if (style === "pixel-blocks") {
              ctx.fillRect(x0 + dx * dist - 1.8, y0 + dy * dist - 1.8, 3.6, 3.6);
            } else {
              ctx.beginPath();
              ctx.arc(x0 + dx * dist, y0 + dy * dist, 1.8, 0, Math.PI * 2);
              ctx.fill();
            }
          }
        } else {
          ctx.beginPath();
          ctx.moveTo(x0, y0);
          ctx.lineTo(x0 + dx * len, y0 + dy * len);
          ctx.stroke();
          // Peak cap
          if (val > 0.25) {
            ctx.fillStyle = "#ffffff";
            ctx.fillRect(x0 + dx * (len + 2) - 1, y0 + dy * (len + 2) - 1, 2, 2);
          }
        }
      };

      for (let i = 0; i < perSide; i++) {
        const t = (i + 0.5) / perSide;
        const val = vizBands[(i * 2) % 16] / 100;
        const c = colors[i % colors.length];
        drawTick(innerLeft + t * aw, innerTop, 0, -1, val, c);
        drawTick(innerLeft + t * aw, innerBottom, 0, 1, val, colors[(i + 1) % colors.length]);
        drawTick(innerLeft, innerTop + t * ah, -1, 0, val, colors[(i + 2) % colors.length]);
        drawTick(innerRight, innerTop + t * ah, 1, 0, val, c);
      }
      if (style === "pulse-ring") {
        const avg = (vizBands[0] + vizBands[2] + vizBands[4]) / 300;
        ctx.strokeStyle = colors[0];
        ctx.lineWidth = 2;
        ctx.globalAlpha = 0.35 + avg * 0.5;
        const ex = 4 + avg * (pad - 6);
        ctx.strokeRect(innerLeft - ex, innerTop - ex, aw + 2 + ex * 2, ah + 2 + ex * 2);
      }
    }
    ctx.restore();
  }

  function ensureRafRunning() {
    if (document.hidden || isWidgetHidden) return;
    if (!animFrameId) {
      settledZero = false;
      animFrameId = requestAnimationFrame(tickProgress);
    }
  }

  function tickProgress() {
    animFrameId = null;
    if (document.hidden || isWidgetHidden) return;

    let isPlayingNow = false;
    let isDemoNow = false;
    if (latestPayload && latestPayload.media) {
      const media = latestPayload.media;
      isPlayingNow = media.status === "playing";
      isDemoNow = Boolean(latestPayload.demo_mode);
      const duration = Math.max(0, Number(media.duration_ms || 0));
      let pos = lastSyncPositionMs;

      if (isPlayingNow) {
        pos += performance.now() - lastSyncLocalMs;
      }
      if (duration > 0) {
        pos = Math.max(0, Math.min(duration, pos));
      } else {
        pos = Math.max(0, pos);
      }

      const pctVal = duration > 0 ? Math.max(0, Math.min(100, (pos / duration) * 100)) : 0;
      const pctStr = pctVal.toFixed(1) + "%";
      if (pctStr !== lastPctStr) {
        lastPctStr = pctStr;
        document.documentElement.style.setProperty("--nb-progress", pctStr);
        if (slots.progressFill) {
          slots.progressFill.style.width = pctStr;
        }
      }
      const currStr = formatTime(pos);
      if (currStr !== lastCurrStr) {
        lastCurrStr = currStr;
        if (slots.timeCurrent) slots.timeCurrent.textContent = currStr;
      }
      const totalStr = formatTime(duration);
      if (totalStr !== lastTotalStr) {
        lastTotalStr = totalStr;
        if (slots.timeTotal) slots.timeTotal.textContent = totalStr;
      }
    }

    const active = updateVizSignal();
    const borderFx = root.getAttribute("data-border-fx");
    const coverFx = root.getAttribute("data-cover-fx");
    if (borderFx === "beat-react" || coverFx === "beat-pulse") {
      const bassNorm = Math.min(1, Math.max(0, (vizBands[0] + vizBands[1] + vizBands[2]) / 240));
      document.documentElement.style.setProperty("--nb-beat", bassNorm.toFixed(2));
    } else if (document.documentElement.style.getPropertyValue("--nb-beat") !== "") {
      document.documentElement.style.removeProperty("--nb-beat");
    }

    const style = resolveVizStyle();
    const hasResidualViz = vizBands.some((v) => v > 1.2) || vizPeaks.some((v) => v > 1.2);
    if (style !== "off") {
      if (active || hasResidualViz || !settledZero) {
        drawCardVisualizer(style, cachedVizColors, active);
        drawArtworkVisualizer(style, cachedVizColors, active);
        settledZero = !active && !hasResidualViz;
      }
    }

    const shouldContinue = isPlayingNow || isDemoNow || Boolean(audioState.active) || (style !== "off" && hasResidualViz);
    if (shouldContinue && !document.hidden && !isWidgetHidden) {
      animFrameId = requestAnimationFrame(tickProgress);
    }
  }

  function connectSSE() {
    if (sse) {
      try { sse.close(); } catch (_) {}
      sse = null;
    }

    sse = new EventSource("/api/events");
    sse.addEventListener("state", (ev) => {
      try {
        const data = JSON.parse(ev.data);
        applyState(data);
      } catch (e) {
        console.error("Invalid SSE state JSON:", e);
      }
    });

    sse.addEventListener("reload", () => {
      window.location.reload();
    });

    sse.onerror = () => {
      if (sse) {
        try { sse.close(); } catch (_) {}
        sse = null;
      }
      if (!reconnectTimer) {
        reconnectTimer = setTimeout(() => {
          reconnectTimer = null;
          connectSSE();
        }, 2000);
      }
    };
  }

  function disconnectAudioSSE() {
    if (audioReconnectTimer) {
      clearTimeout(audioReconnectTimer);
      audioReconnectTimer = null;
    }
    if (audioSse) {
      try { audioSse.close(); } catch (_) {}
      audioSse = null;
    }
  }

  function connectAudioSSE() {
    if (resolveVizStyle() === "off") return;
    disconnectAudioSSE();

    audioSse = new EventSource("/api/audio-stream");
    audioSse.addEventListener("audio", (ev) => {
      try {
        const d = JSON.parse(ev.data);
        const lvl = Number(d.l || 0);
        audioState = {
          active: Boolean(d.a),
          level: lvl,
          bands: Array.isArray(d.b) && d.b.length ? d.b : audioState.bands,
          wave: Array.isArray(d.w) && d.w.length ? d.w : audioState.wave,
          updatedAt: performance.now(),
        };
        root.style.setProperty("--nb-audio-level", (lvl / 100).toFixed(3));
        if (audioState.active) ensureRafRunning();
        if (window.NowBarSkin && typeof window.NowBarSkin.onAudio === "function") {
          window.NowBarSkin.onAudio(audioState, sdkContext);
        }
      } catch (_) {}
    });

    audioSse.onerror = () => {
      if (audioSse) {
        try { audioSse.close(); } catch (_) {}
        audioSse = null;
      }
      if (!audioReconnectTimer && resolveVizStyle() !== "off") {
        audioReconnectTimer = setTimeout(() => {
          audioReconnectTimer = null;
          connectAudioSSE();
        }, 2500);
      }
    };
  }

  const sdkContext = {
    root,
    slots,
    formatTime,
    getState: () => latestPayload,
    getAudio: () => audioState,
    getVizData: () => ({ bands: vizBands, peaks: vizPeaks, wave: vizWave }),
  };

  window.NowBarSDK = sdkContext;

  let booted = false;
  function cleanupWidget() {
    if (reconnectTimer) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    if (sse) {
      try { sse.close(); } catch (_) {}
      sse = null;
    }
    disconnectAudioSSE();
    if (animFrameId) {
      cancelAnimationFrame(animFrameId);
      animFrameId = null;
    }
    if (cardResizeObserver) {
      cardResizeObserver.disconnect();
      cardResizeObserver = null;
    }
  }

  function bootWidget() {
    if (booted) return;
    booted = true;

    if (window.NowBarSkin && typeof window.NowBarSkin.onInit === "function") {
      try {
        window.NowBarSkin.onInit(sdkContext);
      } catch (e) {
        console.error("NowBarSkin.onInit error:", e);
      }
    }

    refreshStaticVizCache();
    if (typeof ResizeObserver !== "undefined" && cardEl) {
      cardResizeObserver = new ResizeObserver(() => refreshStaticVizCache());
      cardResizeObserver.observe(cardEl);
      if (artWrapEl) cardResizeObserver.observe(artWrapEl);
    }

    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) ensureRafRunning();
    });
    window.addEventListener("pagehide", cleanupWidget);

    fetch("/api/state", { cache: "no-store" })
      .then((r) => r.json())
      .then(applyState)
      .catch(() => {});

    connectSSE();
    if (resolveVizStyle() !== "off") {
      connectAudioSSE();
    }
    ensureRafRunning();
  }

  // Wait until skin.js (loaded right after base-widget.js) has finished executing
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", bootWidget, { once: true });
  } else {
    setTimeout(bootWidget, 0);
  }
})();
