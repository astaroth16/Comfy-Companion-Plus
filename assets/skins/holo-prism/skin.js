(function () {
  "use strict";
  let bars = []; let sdk = null; let isPlaying = false; let isDemo = false; let rafId = null; let phase = 0;

  function injectOrnaments(root) {
    const card = root && root.querySelector(".nb-card");
    if (!card || card.querySelector(".nb-ornaments")) return;
    const orn = document.createElement("div");
    orn.className = "nb-ornaments";
    orn.setAttribute("aria-hidden", "true");
    orn.innerHTML = '<div class="orn-facets"></div><div class="orn-foil"></div><div class="orn-stardust"><span class="d1"></span><span class="d2"></span><span class="d3"></span></div>';
    card.insertBefore(orn, card.firstChild);
  }
  function schedule() { if (!rafId && !document.hidden) rafId = requestAnimationFrame(animate); }
  function animate() {
    rafId = null;
    if (document.hidden) return;
    phase += isPlaying ? 0.12 : 0.03;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);
    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const idx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        bars[i].style.height = Math.max(16, Math.min(100, Math.round(audio.bands[idx] || 0))) + "%";
      } else if (isPlaying || isDemo) {
        const w = Math.sin(phase * 1.4 + i * 0.6) * 0.4 + 0.55;
        bars[i].style.height = Math.max(16, Math.min(100, Math.round(w * 92))) + "%";
      } else {
        bars[i].style.height = "16%";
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
