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
      '<div class="orn-jp">音楽 ♪</div>' +
      '<div class="orn-petals">' +
      '<span class="p1"></span><span class="p2"></span><span class="p3"></span>' +
      '<span class="p4"></span><span class="p5"></span>' +
      "</div>" +
      '<div class="orn-hud">' +
      '<span class="h-tl"></span><span class="h-tr"></span>' +
      '<span class="h-bl"></span><span class="h-br"></span>' +
      "</div>";
    card.insertBefore(orn, card.firstChild);
  }

  let rafId = null;

  function schedule() {
    if (!rafId && !document.hidden) rafId = requestAnimationFrame(animateWave);
  }

  function animateWave() {
    rafId = null;
    if (document.hidden) return;
    phase += 0.095;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);

    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const bandIdx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        const pct = Math.max(14, Math.min(100, Math.round(audio.bands[bandIdx] || 0)));
        bars[i].style.height = pct + "%";
      } else if (isDemo || isPlaying) {
        const v = 0.5 + 0.44 * Math.sin(phase + i * 0.58) * Math.cos(phase * 0.45 - i * 0.25);
        bars[i].style.height = Math.max(18, Math.min(96, Math.round(v * 100))) + "%";
      } else {
        bars[i].style.height = "16%";
      }
    }
    if (hasReal || isDemo || isPlaying) rafId = requestAnimationFrame(animateWave);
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
