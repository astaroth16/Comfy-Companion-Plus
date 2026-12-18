(function () {
  "use strict";

  let bars = [];
  let sdk = null;
  let isPlaying = false;
  let isDemo = false;
  let stepCount = 0;

  function heartSvg() {
    return (
      '<svg width="16" height="14" viewBox="0 0 9 8" shape-rendering="crispEdges">' +
      '<rect x="1" y="0" width="2" height="1" fill="#0b0814"/>' +
      '<rect x="6" y="0" width="2" height="1" fill="#0b0814"/>' +
      '<rect x="0" y="1" width="1" height="3" fill="#0b0814"/>' +
      '<rect x="3" y="1" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="4" y="2" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="5" y="1" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="8" y="1" width="1" height="3" fill="#0b0814"/>' +
      '<rect x="1" y="4" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="7" y="4" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="2" y="5" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="6" y="5" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="3" y="6" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="5" y="6" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="4" y="7" width="1" height="1" fill="#0b0814"/>' +
      '<rect x="1" y="1" width="2" height="1" fill="#ff3b5c"/>' +
      '<rect x="6" y="1" width="2" height="1" fill="#ff3b5c"/>' +
      '<rect x="1" y="2" width="3" height="1" fill="#ff3b5c"/>' +
      '<rect x="5" y="2" width="3" height="1" fill="#ff3b5c"/>' +
      '<rect x="1" y="3" width="7" height="1" fill="#ff3b5c"/>' +
      '<rect x="2" y="4" width="5" height="1" fill="#e11d48"/>' +
      '<rect x="3" y="5" width="3" height="1" fill="#e11d48"/>' +
      '<rect x="4" y="6" width="1" height="1" fill="#be123c"/>' +
      '<rect x="2" y="1" width="1" height="1" fill="#ffffff"/>' +
      '<rect x="1" y="2" width="1" height="1" fill="#ffb3c1"/>' +
      "</svg>"
    );
  }

  function injectOrnaments(root) {
    const card = root && root.querySelector(".nb-card");
    if (!card || card.querySelector(".nb-ornaments")) return;
    const orn = document.createElement("div");
    orn.className = "nb-ornaments";
    orn.setAttribute("aria-hidden", "true");
    orn.innerHTML =
      '<div class="orn-rivets"><span class="r-tl"></span><span class="r-tr"></span><span class="r-bl"></span><span class="r-br"></span></div>' +
      '<div class="orn-stars"><span class="s1"></span><span class="s2"></span><span class="s3"></span></div>' +
      '<div class="orn-hearts">' + heartSvg() + heartSvg() + heartSvg() + "</div>" +
      '<div class="orn-crt"></div>';
    card.insertBefore(orn, card.firstChild);
  }

  let timerId = null;

  function ensureTimer() {
    if (!timerId && !document.hidden) {
      timerId = setInterval(tick8Bit, 90);
    }
  }

  function stopTimer() {
    if (timerId) {
      clearInterval(timerId);
      timerId = null;
    }
  }

  function tick8Bit() {
    if (document.hidden) {
      stopTimer();
      return;
    }
    stepCount++;
    const audio = sdk && typeof sdk.getAudio === "function" ? sdk.getAudio() : null;
    const hasReal = Boolean(audio && audio.active);

    for (let i = 0; i < bars.length; i++) {
      if (hasReal && audio.bands) {
        const idx = Math.min(15, Math.floor((i / Math.max(1, bars.length - 1)) * 14));
        const val = (audio.bands[idx] || 0) / 100;
        const quantized = Math.max(1, Math.min(5, Math.round(val * 5)));
        bars[i].style.height = quantized * 20 + "%";
      } else if (isPlaying || isDemo) {
        const raw = Math.abs(Math.sin(stepCount * 0.65 + i * 0.9) + Math.cos(stepCount * 0.35 - i * 0.5)) * 0.5;
        const quantized = Math.max(1, Math.min(5, Math.round(raw * 5)));
        bars[i].style.height = quantized * 20 + "%";
      } else {
        bars[i].style.height = "20%";
      }
    }
    if (!hasReal && !isPlaying && !isDemo) {
      stopTimer();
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
        if (document.hidden) stopTimer();
        else if (isPlaying || isDemo) ensureTimer();
      });
      window.addEventListener("pagehide", stopTimer);
      tick8Bit();
    },
    onAudio(audio) {
      if (audio && audio.active) ensureTimer();
    },
    onState(payload) {
      isPlaying = Boolean(payload && payload.media && payload.media.status === "playing");
      isDemo = Boolean(payload && payload.demo_mode);
      if (isPlaying || isDemo) ensureTimer();
      else tick8Bit();
    },
  };
})();
