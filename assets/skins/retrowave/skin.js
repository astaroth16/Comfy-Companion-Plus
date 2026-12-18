(function () {
  "use strict";

  let bars = [];
  let sdk = null;
  let isPlaying = false;
  let isDemo = false;
  let rafId = null;
  let phase = 0;

  function injectOrnaments(root) {
    const card = root && root.querySelector(".nb-card");
    if (!card || card.querySelector(".nb-ornaments")) return;
    const orn = document.createElement("div");
    orn.className = "nb-ornaments";
    orn.setAttribute("aria-hidden", "true");
    orn.innerHTML =
      '<div class="orn-sun"></div>' +
      '<div class="orn-corners">' +
      '<span class="c-tl"></span><span class="c-tr"></span>' +
      '<span class="c-bl"></span><span class="c-br"></span>' +
      "</div>";
    card.insertBefore(orn, card.firstChild);
  }

  function schedule() {
    if (!rafId && !document.hidden) {
      rafId = requestAnimationFrame(animate);
    }
  }

  function animate() {
    rafId = null;
    if (document.hidden) return;
    phase += isPlaying ? 0.14 : 0.04;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);

    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const idx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        const pct = Math.max(16, Math.min(100, Math.round(audio.bands[idx] || 0)));
        bars[i].style.height = pct + "%";
      } else if (isPlaying || isDemo) {
        const wave =
          Math.sin(phase * 1.4 + i * 0.72) * 0.38 +
          Math.cos(phase * 2.3 - i * 0.48) * 0.28 +
          0.52;
        const pct = Math.max(16, Math.min(100, Math.round(wave * 95)));
        bars[i].style.height = pct + "%";
      } else {
        bars[i].style.height = "16%";
      }
    }
    if (hasReal || isPlaying || isDemo) {
      rafId = requestAnimationFrame(animate);
    }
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
    onOptions(opts, root) {
      if (opts.accentColor) {
        root.style.setProperty("--rw-accent", opts.accentColor);
      }
      if (opts.secondaryColor) {
        root.style.setProperty("--rw-cyan", opts.secondaryColor);
      }
    },
  };
})();
