(function () {
  "use strict";

  let bars = [];
  let sdk = null;
  let isPlaying = false;
  let isDemo = false;
  let phase = 0;

  function injectOrnaments(root) {
    const card = root && root.querySelector(".nb-card");
    if (!card || card.querySelector(".nb-ornaments")) return;
    const orn = document.createElement("div");
    orn.className = "nb-ornaments";
    orn.setAttribute("aria-hidden", "true");
    orn.innerHTML =
      '<div class="orn-aurora"></div>' +
      '<div class="orn-wave">' +
      '<svg viewBox="0 0 500 60" preserveAspectRatio="none">' +
      '<path d="M0,28 C120,54 240,6 370,30 C435,42 475,24 500,20 L500,60 L0,60 Z" fill="rgba(255,255,255,0.42)"/>' +
      '<path d="M0,38 C140,12 280,58 500,28 L500,60 L0,60 Z" fill="rgba(56,189,248,0.28)"/>' +
      "</svg>" +
      "</div>" +
      '<div class="orn-flares"><span class="f1"></span><span class="f2"></span><span class="f3"></span></div>';
    card.insertBefore(orn, card.firstChild);
  }

  let rafId = null;

  function schedule() {
    if (!rafId && !document.hidden) rafId = requestAnimationFrame(tickLiquidEq);
  }

  function tickLiquidEq() {
    rafId = null;
    if (document.hidden) return;
    phase += 0.085;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);

    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const idx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        const pct = Math.max(18, Math.min(100, Math.round(audio.bands[idx] || 0)));
        bars[i].style.height = pct + "%";
      } else if (isPlaying || isDemo) {
        const wave = 0.5 + 0.44 * Math.sin(phase + i * 0.65) * Math.cos(phase * 0.5 - i * 0.3);
        const pct = Math.max(20, Math.min(96, Math.round(wave * 100)));
        bars[i].style.height = pct + "%";
      } else {
        bars[i].style.height = "18%";
      }
    }
    if (hasReal || isPlaying || isDemo) rafId = requestAnimationFrame(tickLiquidEq);
  }

  window.NowBarSkin = {
    onInit(ctx) {
      sdk = ctx;
      injectOrnaments(ctx.root);
      if (ctx.slots.visualizer) {
        bars = Array.from(ctx.slots.visualizer.querySelectorAll("span"));
      }
      document.addEventListener("visibilitychange", () => {
        if (!document.hidden && (isPlaying || isDemo)) schedule();
      });
      window.addEventListener("pagehide", () => {
        if (rafId) {
          cancelAnimationFrame(rafId);
          rafId = null;
        }
      });
      schedule();
    },
    onAudio(audio) {
      if (audio && audio.active) schedule();
    },
    onState(payload) {
      isPlaying = Boolean(payload && payload.media && payload.media.status === "playing");
      isDemo = Boolean(payload && payload.demo_mode);
      schedule();
    },
  };
})();
