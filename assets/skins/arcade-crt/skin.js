(function () {
  "use strict";
  let bars = []; let sdk = null; let isPlaying = false; let isDemo = false; let rafId = null; let phase = 0;

  function injectOrnaments(root) {
    const card = root && root.querySelector(".nb-card");
    if (!card || card.querySelector(".nb-ornaments")) return;
    const orn = document.createElement("div");
    orn.className = "nb-ornaments";
    orn.setAttribute("aria-hidden", "true");
    orn.innerHTML = '<div class="orn-scan"></div><div class="orn-coin">1P · COIN</div><div class="orn-buttons"><span class="b1"></span><span class="b2"></span><span class="b3"></span></div>';
    card.insertBefore(orn, card.firstChild);
  }
  function schedule() { if (!rafId && !document.hidden) rafId = requestAnimationFrame(animate); }
  function animate() {
    rafId = null;
    if (document.hidden) return;
    phase += isPlaying ? 0.16 : 0.04;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);
    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const idx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        const pct = Math.max(15, Math.min(100, Math.round((audio.bands[idx] || 0) / 14) * 14));
        bars[i].style.height = pct + "%";
      } else if (isPlaying || isDemo) {
        const pct = Math.max(15, Math.min(100, Math.round((0.5 + 0.42 * Math.sin(phase + i * 0.8)) * 7) * 14));
        bars[i].style.height = pct + "%";
      } else {
        bars[i].style.height = "15%";
      }
    }
    if (hasReal || isPlaying || isDemo) rafId = requestAnimationFrame(animate);
  }
  window.NowBarSkin = {
    onInit(ctx) {
      sdk = ctx;
      injectOrnaments(ctx.root);
      if (ctx.slots.visualizer) bars = Array.from(ctx.slots.visualizer.querySelectorAll("span"));
      document.addEventListener("visibilitychange", () => { if (!document.hidden && (isPlaying || isDemo)) schedule(); });
      window.addEventListener("pagehide", () => { if (rafId) { cancelAnimationFrame(rafId); rafId = null; } });
    },
    onState(payload) {
      isPlaying = Boolean(payload && payload.media && payload.media.status === "playing");
      isDemo = Boolean(payload && payload.demo_mode);
      schedule();
    },
  };
})();
