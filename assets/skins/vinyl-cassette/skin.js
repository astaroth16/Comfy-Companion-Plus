(function () {
  "use strict";

  let bars = [];
  let sdk = null;
  let isPlaying = false;
  let isDemo = false;
  let phase = 0;

  function injectTurntable(root) {
    const artWrap = root && root.querySelector(".nb-artwork-wrap");
    if (!artWrap || artWrap.querySelector(".orn-vinyl-disc")) return;

    const disc = document.createElement("div");
    disc.className = "orn-vinyl-disc";
    disc.setAttribute("aria-hidden", "true");
    artWrap.insertBefore(disc, artWrap.firstChild);

    const arm = document.createElement("div");
    arm.className = "orn-tonearm";
    arm.setAttribute("aria-hidden", "true");
    arm.innerHTML =
      '<svg width="24" height="54" viewBox="0 0 24 54">' +
      '<circle cx="18" cy="6" r="5" fill="#d4d4d8" stroke="#27272a" stroke-width="1.5"/>' +
      '<path d="M18,8 L14,34 L7,46" fill="none" stroke="#e4e4e7" stroke-width="2.4" stroke-linecap="round"/>' +
      '<rect x="3" y="44" width="6" height="8" rx="1.5" transform="rotate(24 6 48)" fill="#f4a261" stroke="#27272a" stroke-width="1"/>' +
      "</svg>";
    artWrap.appendChild(arm);
  }

  let rafId = null;

  function schedule() {
    if (!rafId && !document.hidden) rafId = requestAnimationFrame(tickVu);
  }

  function tickVu() {
    rafId = null;
    if (document.hidden) return;
    phase += 0.24;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);

    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const idx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        const pct = Math.max(18, Math.min(100, Math.round(audio.bands[idx] || 0)));
        bars[i].style.height = pct + "%";
      } else if (isPlaying || isDemo) {
        const wave = 0.5 + 0.44 * Math.sin(phase + i * 0.7) * Math.cos(phase * 0.4 - i * 0.35);
        const pct = Math.max(18, Math.min(96, Math.round(wave * 100)));
        bars[i].style.height = pct + "%";
      } else {
        bars[i].style.height = "18%";
      }
    }
    if (hasReal || isPlaying || isDemo) rafId = requestAnimationFrame(tickVu);
  }

  window.NowBarSkin = {
    onInit(ctx) {
      sdk = ctx;
      injectTurntable(ctx.root);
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
