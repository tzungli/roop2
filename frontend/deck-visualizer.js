// ============================================================================
// rooPlayer — Hi-Fi Deck & VU Visualiser (Vinyl / Reel-to-Reel / Cassette)
// ============================================================================
(function () {
  'use strict';

  const DECK_PREF_KEY = 'rooplayer_deck_appearance';
  const VU_STYLE_KEY = 'rooplayer_deck_vu_style';

  const VU_STYLES = [
    { id: 'optical', label: 'Optical Linear VU' },
    { id: 'analog', label: 'Dual Analog VU' },
    { id: 'mcintosh', label: 'McIntosh Blue VU' },
    { id: 'vfd', label: 'VFD Dual Bar VU' },
    { id: 'led', label: 'LED Studio Ladder' },
    { id: 'mirror', label: 'Mirror Center VU' },
    { id: 'scope', label: 'CRT Scope VU' },
  ];

  // Optical Linear VU scale mapping (-20 dB .. +3 dB, non-linear like real VU)
  const VU_TICKS = [
    { db: -20, pos: 0.00, major: true, label: '-20' },
    { db: -18, pos: 0.05, major: false },
    { db: -16, pos: 0.10, major: false },
    { db: -14, pos: 0.15, major: false },
    { db: -12, pos: 0.20, major: false },
    { db: -10, pos: 0.26, major: true, label: '-10' },
    { db: -9,  pos: 0.30, major: false },
    { db: -8,  pos: 0.34, major: false },
    { db: -7,  pos: 0.38, major: true, label: '-7' },
    { db: -6,  pos: 0.43, major: false },
    { db: -5,  pos: 0.48, major: true, label: '-5' },
    { db: -4,  pos: 0.54, major: false },
    { db: -3,  pos: 0.60, major: true, label: '-3' },
    { db: -2,  pos: 0.66, major: false },
    { db: -1,  pos: 0.72, major: true, label: '-1' },
    { db: 0,   pos: 0.78, major: true, label: '0' },
    { db: 1,   pos: 0.85, major: true, label: '+1', red: true },
    { db: 2,   pos: 0.925, major: true, label: '+2', red: true },
    { db: 3,   pos: 1.00, major: true, label: '+3', red: true },
  ];

  function dbToVuPos(db) {
    if (!Number.isFinite(db) || db <= -20) return 0;
    if (db >= 3) return 1;
    for (let i = 1; i < VU_TICKS.length; i++) {
      const prev = VU_TICKS[i - 1];
      const curr = VU_TICKS[i];
      if (db <= curr.db) {
        const t = (db - prev.db) / (curr.db - prev.db);
        return prev.pos + t * (curr.pos - prev.pos);
      }
    }
    return 1;
  }

  let deckPref = (() => {
    try {
      const saved = localStorage.getItem(DECK_PREF_KEY);
      return ['auto', 'vinyl', 'tape', 'cassette'].includes(saved) ? saved : 'auto';
    } catch (_) {
      return 'auto';
    }
  })();

  let vuStyleIdx = (() => {
    try {
      const saved = parseInt(localStorage.getItem(VU_STYLE_KEY) || '0', 10);
      return (saved >= 0 && saved < VU_STYLES.length) ? saved : 0;
    } catch (_) {
      return 0;
    }
  })();

  let isVisible = false;
  let rafId = null;
  let pollTimer = null;
  let pollInFlight = false;
  let lastFrameTs = 0;

  // Rotation angles (degrees) & smooth motor inertia
  let vinylAngle = 0;
  let reelAngle = 0;
  let cassetteAngle = 0;
  let spinSpeed = 0; // 0..1

  // Latest raw meter targets (in dB, -60..+3)
  let targetDbL = -60;
  let targetDbR = -60;
  let targetPeakL = -60;
  let targetPeakR = -60;
  let rustMeterActive = false;

  // Smoothed display values (0..1 VU scale) & dB readout
  let dispPosL = 0;
  let dispPosR = 0;
  let dispDbL = -60;
  let dispDbR = -60;
  let dispDbMono = -60;
  let peakHoldPos = 0;
  let peakHoldTimer = 0;
  let peakHoldL = 0;
  let peakHoldR = 0;
  let peakHoldTimerL = 0;
  let peakHoldTimerR = 0;

  // Rolling envelope history for CRT Scope VU
  const SCOPE_LEN = 128;
  const scopeHistL = new Float32Array(SCOPE_LEN);
  const scopeHistR = new Float32Array(SCOPE_LEN);
  let scopeHead = 0;
  let scopeAccum = 0;

  // WebAudio AnalyserNode fallback for browser <audio> playback
  let webAnalyser = null;
  let webTimeData = null;

  // Smooth sub-second playback clock tracker for DLNA / Progressive timeline sync
  let lastReportedSec = -1;
  let lastReportedTs = 0;

  function getTauriInvoke() {
    if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
      return window.__TAURI__.core.invoke;
    }
    if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {
      return window.__TAURI_INTERNALS__.invoke;
    }
    return null;
  }

  function getSmoothPlaybackPosMs() {
    let sec = -1;
    try {
      if (typeof getCurrentPlaybackTime === 'function') {
        const v = Number(getCurrentPlaybackTime());
        if (Number.isFinite(v) && v >= 0) sec = v;
      }
    } catch (_) {}
    if (sec < 0) {
      const audioEl = document.getElementById('nativeAudio');
      if (audioEl && Number.isFinite(audioEl.currentTime)) sec = audioEl.currentTime;
    }
    if (sec < 0) return null;

    const now = performance.now();
    if (Math.abs(sec - lastReportedSec) > 0.005) {
      lastReportedSec = sec;
      lastReportedTs = now;
      return sec * 1000;
    }
    if (isCurrentlyPlaying() && lastReportedTs > 0) {
      const extraMs = Math.min(980, Math.max(0, now - lastReportedTs));
      return sec * 1000 + extraMs;
    }
    return sec * 1000;
  }

  function isCurrentlyPlaying() {
    try {
      if (typeof state !== 'undefined' && state && state.isPlaying) return true;
    } catch (_) {}
    const audioEl = document.getElementById('nativeAudio');
    if (audioEl && !audioEl.paused && !audioEl.ended && audioEl.readyState > 1) return true;
    return false;
  }

  function resolveDeckMode() {
    if (deckPref !== 'auto') return deckPref;
    try {
      if (typeof state !== 'undefined' && state && state.dsp) {
        const enabled = state.dsp.analogProcessingEnabled !== false;
        const m = String(state.dsp.analogMode || 'off').toLowerCase();
        if (enabled && (m === 'vinyl' || m === 'tape' || m === 'cassette')) {
          return m;
        }
      }
    } catch (_) {}
    return 'vinyl';
  }

  function applyDeckModeUI() {
    const chassis = document.getElementById('npDeckChassis');
    const resolved = resolveDeckMode();
    if (chassis) {
      chassis.classList.remove('mode-vinyl', 'mode-tape', 'mode-cassette');
      chassis.classList.add(`mode-${resolved}`);
      chassis.dataset.deckMode = resolved;
    }
    const bar = document.getElementById('npDeckModeBar');
    if (bar) {
      bar.querySelectorAll('.np-deck-mode-btn').forEach((btn) => {
        btn.classList.toggle('active', btn.dataset.deckSelect === deckPref);
      });
    }
  }

  function applyVuStyleUI() {
    const style = VU_STYLES[vuStyleIdx] || VU_STYLES[0];
    const labelEl = document.getElementById('npVuModeLabel');
    if (labelEl) labelEl.textContent = style.label;
    const dotsWrap = document.getElementById('npVuDots');
    if (dotsWrap) {
      dotsWrap.querySelectorAll('.np-vu-dot').forEach((dot) => {
        dot.classList.toggle('active', parseInt(dot.dataset.vuIdx || '0', 10) === vuStyleIdx);
      });
    }
  }

  function syncNowPlayingInfo() {
    const titleSrc = document.getElementById('nowPlayingTrackTitle');
    const artistSrc = document.getElementById('nowPlayingArtistName');
    const albumSrc = document.getElementById('nowPlayingAlbumName');
    const coverSrc = document.getElementById('nowPlayingCoverImg');
    const badgeSrc = document.getElementById('nowPlayingFormatBadge');
    const zoneSrc = document.getElementById('npBottomZoneName');

    const titleDst = document.getElementById('npDeckTrackTitle');
    const subDst = document.getElementById('npDeckTrackSubtitle');
    const badgeDst = document.getElementById('npDeckFormatBadge');
    const outputDst = document.getElementById('npDeckOutputMeta');

    if (titleDst && titleSrc) {
      titleDst.textContent = titleSrc.textContent || '曲目名稱';
    }
    if (subDst) {
      const a = (artistSrc && artistSrc.textContent || '').trim();
      const al = (albumSrc && albumSrc.textContent || '').trim();
      subDst.textContent = (a && al) ? `${a} · ${al}` : (a || al || '--');
    }
    if (badgeDst && badgeSrc) {
      badgeDst.textContent = (badgeSrc.textContent || 'PCM').trim();
    }
    if (outputDst && zoneSrc) {
      outputDst.textContent = (zoneSrc.textContent || 'System Output').trim();
    }

    const artUrl = (coverSrc && coverSrc.getAttribute('src')) || 'default_cover.png';
    ['npDeckVinylArt', 'npDeckReelArt', 'npDeckCassetteArt'].forEach((id) => {
      const img = document.getElementById(id);
      if (img && img.getAttribute('src') !== artUrl) {
        img.src = artUrl;
      }
    });

    applyDeckModeUI();
  }

  function ensureWebAudioAnalyser() {
    if (webAnalyser) return webAnalyser;
    try {
      // Tap existing global audioCtx & sourceNode created in app.js if available
      if (typeof audioCtx !== 'undefined' && audioCtx && typeof sourceNode !== 'undefined' && sourceNode) {
        const analyser = audioCtx.createAnalyser();
        analyser.fftSize = 256;
        analyser.smoothingTimeConstant = 0.65;
        sourceNode.connect(analyser);
        webAnalyser = analyser;
        webTimeData = new Float32Array(analyser.fftSize);
        return webAnalyser;
      }
    } catch (_) {}
    return null;
  }

  function sampleWebAudioLevels() {
    const analyser = ensureWebAudioAnalyser();
    if (!analyser || !webTimeData) return false;
    try {
      analyser.getFloatTimeDomainData(webTimeData);
      let sumSq = 0;
      let peak = 0;
      for (let i = 0; i < webTimeData.length; i++) {
        const v = Math.abs(webTimeData[i]);
        sumSq += v * v;
        if (v > peak) peak = v;
      }
      const rms = Math.sqrt(sumSq / webTimeData.length);
      if (rms < 1e-6 && peak < 1e-6) return false;
      // Add slight stereo micro-variation for dual meter realism on mono analyser tap
      const baseDb = Math.max(-60, Math.min(3, 20 * Math.log10(rms) + 3.0));
      const pkDb = Math.max(-60, Math.min(3, 20 * Math.log10(peak)));
      targetDbL = baseDb;
      targetDbR = Math.max(-60, Math.min(3, baseDb + (Math.sin(performance.now() * 0.008) * 0.45)));
      targetPeakL = pkDb;
      targetPeakR = pkDb;
      return true;
    } catch (_) {
      return false;
    }
  }

  async function pollRustVuMeter() {
    if (!isVisible || pollInFlight) return;
    const invoke = getTauriInvoke();
    if (!invoke) return;
    pollInFlight = true;
    try {
      const posMs = isCurrentlyPlaying() ? getSmoothPlaybackPosMs() : null;
      const snap = await invoke('audio_get_vu_meter', { posMs });
      if (snap && snap.active) {
        rustMeterActive = true;
        // Calibration: -18 dBFS RMS ~= 0 VU (+6 dB visual headroom for typical mastered music)
        targetDbL = Math.max(-60, Math.min(3, (snap.dbL ?? -60) + 6.0));
        targetDbR = Math.max(-60, Math.min(3, (snap.dbR ?? -60) + 6.0));
        targetPeakL = snap.peakL > 1e-6 ? Math.max(-60, Math.min(3, 20 * Math.log10(snap.peakL))) : -60;
        targetPeakR = snap.peakR > 1e-6 ? Math.max(-60, Math.min(3, 20 * Math.log10(snap.peakR))) : -60;
      } else {
        rustMeterActive = false;
      }
    } catch (_) {
      rustMeterActive = false;
    } finally {
      pollInFlight = false;
    }
  }

  function setRustMeterEnabled(enabled) {
    const invoke = getTauriInvoke();
    if (!invoke) return;
    invoke('audio_set_vu_meter_enabled', { enabled: !!enabled }).catch(() => {});
  }

  // ---- Canvas Renderer 1: Optical Linear VU (reference screenshot style) ----
  function drawOpticalLinearVu(ctx, w, h, posL, posR, dbReadout) {
    ctx.clearRect(0, 0, w, h);

    // Deep recessed optical glass panel
    const bgGrad = ctx.createLinearGradient(0, 0, 0, h);
    bgGrad.addColorStop(0, '#090a0d');
    bgGrad.addColorStop(0.5, '#0e1015');
    bgGrad.addColorStop(1, '#08090c');
    ctx.fillStyle = bgGrad;
    ctx.fillRect(0, 0, w, h);

    // Subtle glass top highlight
    const glassGrad = ctx.createLinearGradient(0, 0, 0, h * 0.42);
    glassGrad.addColorStop(0, 'rgba(255, 255, 255, 0.045)');
    glassGrad.addColorStop(1, 'rgba(255, 255, 255, 0)');
    ctx.fillStyle = glassGrad;
    ctx.fillRect(0, 0, w, h * 0.42);

    const padLeft = Math.round(w * 0.055);
    const padRight = Math.round(w * 0.195);
    const scaleW = Math.max(120, w - padLeft - padRight);
    const scaleTop = Math.round(h * 0.24);
    const scaleBot = Math.round(h * 0.62);
    const scaleMid = (scaleTop + scaleBot) * 0.5;
    const labelY = Math.round(h * 0.80);

    // Ambient warm optical glow behind active beam
    const monoPos = Math.max(posL, posR);
    const beamX = padLeft + monoPos * scaleW;
    const isRedZone = monoPos >= 0.78;
    if (monoPos > 0.004) {
      const glowRadius = Math.max(46, scaleW * 0.14);
      const glow = ctx.createRadialGradient(beamX, scaleMid, 2, beamX, scaleMid, glowRadius);
      if (isRedZone) {
        glow.addColorStop(0, 'rgba(255, 160, 120, 0.52)');
        glow.addColorStop(0.45, 'rgba(239, 68, 68, 0.22)');
        glow.addColorStop(1, 'rgba(239, 68, 68, 0)');
      } else {
        glow.addColorStop(0, 'rgba(255, 224, 165, 0.46)');
        glow.addColorStop(0.45, 'rgba(245, 178, 86, 0.18)');
        glow.addColorStop(1, 'rgba(245, 178, 86, 0)');
      }
      ctx.fillStyle = glow;
      ctx.fillRect(padLeft - 24, 4, scaleW + 48, h - 8);
    }

    // Graduated tick marks
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.max(10, Math.round(h * 0.088))}px ui-monospace, SFMono-Regular, Consolas, monospace`;

    for (const tick of VU_TICKS) {
      const x = Math.round(padLeft + tick.pos * scaleW) + 0.5;
      const dist = Math.abs(x - beamX);
      const proximity = monoPos > 0.004 ? Math.max(0, 1 - dist / 46) : 0;

      const tickH = tick.major ? (scaleBot - scaleTop) : (scaleBot - scaleTop) * 0.58;
      const y0 = scaleMid - tickH * 0.5;
      const y1 = scaleMid + tickH * 0.5;

      ctx.beginPath();
      ctx.moveTo(x, y0);
      ctx.lineTo(x, y1);
      ctx.lineWidth = tick.major ? 1.5 : 1;
      if (tick.red) {
        ctx.strokeStyle = `rgba(239, 68, 68, ${0.52 + proximity * 0.48})`;
      } else {
        ctx.strokeStyle = `rgba(226, 232, 240, ${0.26 + proximity * 0.65})`;
      }
      ctx.stroke();

      if (tick.label) {
        ctx.fillStyle = tick.red
          ? `rgba(248, 113, 113, ${0.65 + proximity * 0.35})`
          : `rgba(203, 213, 225, ${0.46 + proximity * 0.50})`;
        ctx.fillText(tick.label, x, labelY);
      }
    }

    // Peak-hold subtle filament
    if (peakHoldPos > 0.01) {
      const px = padLeft + peakHoldPos * scaleW;
      ctx.fillStyle = peakHoldPos >= 0.78 ? 'rgba(248, 113, 113, 0.72)' : 'rgba(255, 226, 174, 0.55)';
      ctx.fillRect(px - 0.75, scaleTop + 2, 1.5, scaleBot - scaleTop - 4);
    }

    // Secondary channel ghost beam (stereo L/R depth)
    const minPos = Math.min(posL, posR);
    if (minPos > 0.004 && Math.abs(posL - posR) > 0.008) {
      const gx = padLeft + minPos * scaleW;
      ctx.fillStyle = 'rgba(255, 214, 148, 0.32)';
      ctx.fillRect(gx - 1, scaleTop - 2, 2, scaleBot - scaleTop + 4);
    }

    // Primary optical light column
    const beamTop = Math.round(h * 0.13);
    const beamBot = Math.round(h * 0.70);
    ctx.save();
    ctx.shadowColor = isRedZone ? 'rgba(255, 110, 90, 0.95)' : 'rgba(255, 216, 140, 0.95)';
    ctx.shadowBlur = 16;
    const colGrad = ctx.createLinearGradient(0, beamTop, 0, beamBot);
    colGrad.addColorStop(0, 'rgba(255, 244, 214, 0.35)');
    colGrad.addColorStop(0.2, isRedZone ? '#ffd5cc' : '#fff8e7');
    colGrad.addColorStop(0.8, isRedZone ? '#ffb3a3' : '#ffe8b8');
    colGrad.addColorStop(1, 'rgba(255, 216, 140, 0.25)');
    ctx.fillStyle = colGrad;
    ctx.fillRect(beamX - 1.75, beamTop, 3.5, beamBot - beamTop);
    ctx.restore();

    // Right-side "VU -8.8 dB" readout
    const dividerX = padLeft + scaleW + Math.round(w * 0.025);
    ctx.strokeStyle = 'rgba(255, 255, 255, 0.1)';
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(dividerX, Math.round(h * 0.22));
    ctx.lineTo(dividerX, Math.round(h * 0.78));
    ctx.stroke();

    const readoutX = dividerX + Math.round(w * 0.022);
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.max(10, Math.round(h * 0.075))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(148, 163, 184, 0.65)';
    ctx.fillText('VU', readoutX, Math.round(h * 0.35));

    const dbText = dbReadout <= -55 ? '-∞ dB' : `${dbReadout >= 0 ? '+' : ''}${dbReadout.toFixed(1)} dB`;
    ctx.font = `600 ${Math.max(13, Math.round(h * 0.125))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = isRedZone ? '#f87171' : 'rgba(241, 245, 249, 0.9)';
    ctx.fillText(dbText, readoutX, Math.round(h * 0.60));
  }

  // ---- Canvas Renderer 2: Dual Analog Backlit Needle VU Meters ----
  function drawSingleAnalogMeter(ctx, x, y, w, h, pos, peakDb, chLabel) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();

    // Warm classic amber-ivory backlit faceplate
    const cx = x + w * 0.5;
    const cy = y + h * 1.16;
    const faceGrad = ctx.createRadialGradient(cx, y + h * 0.35, w * 0.08, cx, y + h * 0.55, w * 0.72);
    faceGrad.addColorStop(0, '#f5e4be');
    faceGrad.addColorStop(0.58, '#e3c78e');
    faceGrad.addColorStop(1, '#a98548');
    ctx.fillStyle = faceGrad;
    ctx.fillRect(x, y, w, h);

    // Subtle recessed inner vignette
    ctx.strokeStyle = 'rgba(20, 14, 6, 0.55)';
    ctx.lineWidth = 4;
    ctx.strokeRect(x + 1, y + 1, w - 2, h - 2);

    const radius = Math.min(w * 0.68, h * 0.96);
    const startAng = -Math.PI * 0.72; // -20 dB
    const endAng = -Math.PI * 0.28;   // +3 dB
    const zeroAng = startAng + 0.78 * (endAng - startAng);

    // Main black arc (-20..0)
    ctx.beginPath();
    ctx.arc(cx, cy, radius, startAng, zeroAng);
    ctx.strokeStyle = '#1f1a14';
    ctx.lineWidth = 1.6;
    ctx.stroke();

    // Red overload arc (0..+3)
    ctx.beginPath();
    ctx.arc(cx, cy, radius, zeroAng, endAng);
    ctx.strokeStyle = '#b91c1c';
    ctx.lineWidth = 3.2;
    ctx.stroke();

    // Ticks & labels
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.max(9, Math.round(h * 0.082))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    for (const tick of VU_TICKS) {
      const ang = startAng + tick.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      const rIn = radius - (tick.major ? 9 : 5);
      const rOut = radius + (tick.major ? 3 : 1);
      ctx.beginPath();
      ctx.moveTo(cx + cos * rIn, cy + sin * rIn);
      ctx.lineTo(cx + cos * rOut, cy + sin * rOut);
      ctx.strokeStyle = tick.red ? '#b91c1c' : '#1f1a14';
      ctx.lineWidth = tick.major ? 1.5 : 1;
      ctx.stroke();

      if (tick.label && ['-20', '-10', '-7', '-5', '-3', '0', '+3'].includes(tick.label)) {
        const rLbl = radius + 13;
        ctx.fillStyle = tick.red ? '#b91c1c' : '#261e14';
        ctx.fillText(tick.label, cx + cos * rLbl, cy + sin * rLbl);
      }
    }

    // "VU" & Channel markings
    ctx.font = `800 ${Math.max(12, Math.round(h * 0.12))}px system-ui, sans-serif`;
    ctx.fillStyle = 'rgba(31, 26, 20, 0.78)';
    ctx.fillText('VU', cx, y + h * 0.64);

    ctx.font = `700 ${Math.max(10, Math.round(h * 0.085))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(31, 26, 20, 0.65)';
    ctx.fillText(chLabel, x + 18, y + h - 14);

    // Peak LED indicator (top-right corner)
    const peakHot = peakDb >= -1.2;
    ctx.beginPath();
    ctx.arc(x + w - 16, y + 16, 3.8, 0, Math.PI * 2);
    ctx.fillStyle = peakHot ? '#ef4444' : 'rgba(60, 20, 18, 0.35)';
    ctx.fill();
    if (peakHot) {
      ctx.save();
      ctx.shadowColor = '#ef4444';
      ctx.shadowBlur = 10;
      ctx.fill();
      ctx.restore();
    }

    // Needle with subtle drop shadow
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const needleLen = radius + 5;
    const nx = cx + Math.cos(needleAng) * needleLen;
    const ny = cy + Math.sin(needleAng) * needleLen;

    ctx.beginPath();
    ctx.moveTo(cx + 2, cy + 2);
    ctx.lineTo(nx + 2, ny + 2);
    ctx.strokeStyle = 'rgba(0, 0, 0, 0.22)';
    ctx.lineWidth = 2.4;
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(cx, cy);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#14110f';
    ctx.lineWidth = 1.9;
    ctx.lineCap = 'round';
    ctx.stroke();

    // Lower pivot bezel mask
    ctx.beginPath();
    ctx.arc(cx, y + h + 4, 20, Math.PI, 0);
    ctx.fillStyle = '#181a20';
    ctx.fill();

    ctx.restore();
  }

  function drawDualAnalogVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = '#0c0d11';
    ctx.fillRect(0, 0, w, h);

    const pad = 8;
    const gap = 10;
    const meterW = Math.floor((w - pad * 2 - gap) / 2);
    const meterH = h - pad * 2;
    drawSingleAnalogMeter(ctx, pad, pad, meterW, meterH, posL, targetPeakL, 'L');
    drawSingleAnalogMeter(ctx, pad + meterW + gap, pad, meterW, meterH, posR, targetPeakR, 'R');
  }

  // ---- Canvas Renderer 3: McIntosh Sapphire-Blue Dual Analog VU ----
  function drawSingleBlueMeter(ctx, x, y, w, h, pos, peakDb, chLabel) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();

    const cx = x + w * 0.5;
    const cy = y + h * 1.16;
    const faceGrad = ctx.createRadialGradient(cx, y + h * 0.34, w * 0.06, cx, y + h * 0.55, w * 0.72);
    faceGrad.addColorStop(0, '#1e64e8');
    faceGrad.addColorStop(0.55, '#0b3a9c');
    faceGrad.addColorStop(1, '#04153d');
    ctx.fillStyle = faceGrad;
    ctx.fillRect(x, y, w, h);

    ctx.strokeStyle = 'rgba(2, 8, 24, 0.78)';
    ctx.lineWidth = 4;
    ctx.strokeRect(x + 1, y + 1, w - 2, h - 2);

    const radius = Math.min(w * 0.68, h * 0.96);
    const startAng = -Math.PI * 0.72;
    const endAng = -Math.PI * 0.28;
    const zeroAng = startAng + 0.78 * (endAng - startAng);

    ctx.beginPath();
    ctx.arc(cx, cy, radius, startAng, zeroAng);
    ctx.strokeStyle = 'rgba(224, 242, 254, 0.9)';
    ctx.lineWidth = 1.6;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, cy, radius, zeroAng, endAng);
    ctx.strokeStyle = '#ff4d6d';
    ctx.lineWidth = 3.2;
    ctx.stroke();

    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.max(9, Math.round(h * 0.08))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    for (const tick of VU_TICKS) {
      const ang = startAng + tick.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      const rIn = radius - (tick.major ? 9 : 5);
      const rOut = radius + (tick.major ? 3 : 1);
      ctx.beginPath();
      ctx.moveTo(cx + cos * rIn, cy + sin * rIn);
      ctx.lineTo(cx + cos * rOut, cy + sin * rOut);
      ctx.strokeStyle = tick.red ? '#ff5c77' : 'rgba(224, 242, 254, 0.88)';
      ctx.lineWidth = tick.major ? 1.5 : 1;
      ctx.stroke();

      if (tick.label && ['-20', '-10', '-7', '-5', '-3', '0', '+3'].includes(tick.label)) {
        const rLbl = radius + 13;
        ctx.fillStyle = tick.red ? '#ff758f' : '#e0f2fe';
        ctx.fillText(tick.label, cx + cos * rLbl, cy + sin * rLbl);
      }
    }

    ctx.font = `700 ${Math.max(10, Math.round(h * 0.095))}px system-ui, sans-serif`;
    ctx.fillStyle = 'rgba(186, 230, 253, 0.82)';
    ctx.fillText('DECIBELS', cx, y + h * 0.62);

    ctx.font = `700 ${Math.max(9, Math.round(h * 0.08))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(186, 230, 253, 0.72)';
    ctx.fillText(chLabel, x + 22, y + h - 14);

    // Peak glow LED
    const peakHot = peakDb >= -1.2;
    ctx.beginPath();
    ctx.arc(x + w - 16, y + 16, 3.6, 0, Math.PI * 2);
    ctx.fillStyle = peakHot ? '#ff4d6d' : 'rgba(15, 23, 42, 0.5)';
    ctx.fill();
    if (peakHot) {
      ctx.save();
      ctx.shadowColor = '#ff4d6d';
      ctx.shadowBlur = 10;
      ctx.fill();
      ctx.restore();
    }

    // Crisp luminous white needle
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const needleLen = radius + 5;
    const nx = cx + Math.cos(needleAng) * needleLen;
    const ny = cy + Math.sin(needleAng) * needleLen;

    ctx.save();
    ctx.shadowColor = 'rgba(186, 230, 253, 0.75)';
    ctx.shadowBlur = 6;
    ctx.beginPath();
    ctx.moveTo(cx, cy);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#f8fafc';
    ctx.lineWidth = 2.0;
    ctx.lineCap = 'round';
    ctx.stroke();
    ctx.restore();

    ctx.beginPath();
    ctx.arc(cx, y + h + 4, 20, Math.PI, 0);
    ctx.fillStyle = '#070a12';
    ctx.fill();

    ctx.restore();
  }

  function drawMcIntoshBlueVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = '#05070c';
    ctx.fillRect(0, 0, w, h);

    const pad = 8;
    const gap = 10;
    const meterW = Math.floor((w - pad * 2 - gap) / 2);
    const meterH = h - pad * 2;
    drawSingleBlueMeter(ctx, pad, pad, meterW, meterH, posL, targetPeakL, 'LEFT');
    drawSingleBlueMeter(ctx, pad + meterW + gap, pad, meterW, meterH, posR, targetPeakR, 'RIGHT');
  }

  // ---- Canvas Renderer 4: Classic VFD Dual Bar Phosphor VU ----
  function drawVfdDualBarVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = '#06090c';
    ctx.fillRect(0, 0, w, h);

    const padLeft = 36;
    const padRight = 76;
    const barW = Math.max(120, w - padLeft - padRight);
    const segs = 32;
    const segGap = 3;
    const segW = (barW - segGap * (segs - 1)) / segs;
    const rowH = Math.round(h * 0.21);
    const yL = Math.round(h * 0.22);
    const yR = Math.round(h * 0.62);
    const scaleY = Math.round(h * 0.50);

    // Center dB scale between L and R bars
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.max(9, Math.round(h * 0.08))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    for (const tick of VU_TICKS) {
      if (!tick.label || !['-20', '-10', '-7', '-5', '-3', '-1', '0', '+1', '+2', '+3'].includes(tick.label)) continue;
      const x = padLeft + tick.pos * barW;
      ctx.fillStyle = tick.red ? 'rgba(255, 107, 82, 0.85)' : 'rgba(94, 234, 212, 0.68)';
      ctx.fillText(tick.label, x, scaleY);
    }

    const drawVfdRow = (y, pos, pkPos, ch, dbVal) => {
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      ctx.font = `700 ${Math.max(11, Math.round(h * 0.095))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = 'rgba(94, 234, 212, 0.85)';
      ctx.fillText(ch, 13, y + rowH * 0.5);

      const litCount = Math.round(pos * segs);
      const pkIdx = Math.min(segs - 1, Math.round(pkPos * segs) - 1);

      for (let i = 0; i < segs; i++) {
        const sx = padLeft + i * (segW + segGap);
        const frac = (i + 1) / segs;
        const isRed = frac > 0.78;
        const isLit = i < litCount;
        const isPeak = pkIdx >= 0 && i === pkIdx && pkPos > 0.02;

        if (isLit || isPeak) {
          ctx.save();
          ctx.fillStyle = isRed ? '#ff5b3c' : '#38f2d4';
          ctx.shadowColor = isRed ? 'rgba(255, 91, 60, 0.85)' : 'rgba(56, 242, 212, 0.8)';
          ctx.shadowBlur = isPeak ? 10 : 6;
          ctx.fillRect(sx, y, segW, rowH);
          ctx.restore();
        } else {
          ctx.fillStyle = isRed ? 'rgba(255, 91, 60, 0.10)' : 'rgba(56, 242, 212, 0.09)';
          ctx.fillRect(sx, y, segW, rowH);
        }
      }

      const txt = dbVal <= -55 ? '-∞' : `${dbVal >= 0 ? '+' : ''}${dbVal.toFixed(1)}`;
      ctx.textAlign = 'right';
      ctx.font = `600 ${Math.max(11, Math.round(h * 0.095))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = pos >= 0.78 ? '#ff755c' : 'rgba(167, 243, 208, 0.9)';
      ctx.fillText(txt, w - 12, y + rowH * 0.5);
    };

    drawVfdRow(yL, posL, peakHoldL, 'L', dispDbL);
    drawVfdRow(yR, posR, peakHoldR, 'R', dispDbR);
  }

  // ---- Canvas Renderer 5: Pro Studio LED Ladder ----
  function drawLedStudioLadderVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = '#0c0d10';
    ctx.fillRect(0, 0, w, h);

    const padLeft = 36;
    const padRight = 76;
    const barW = Math.max(120, w - padLeft - padRight);
    const segs = 28;
    const segGap = 4;
    const segW = (barW - segGap * (segs - 1)) / segs;
    const rowH = Math.round(h * 0.18);
    const yL = Math.round(h * 0.23);
    const yR = Math.round(h * 0.60);
    const scaleY = Math.round(h * 0.87);

    const drawLedRow = (y, pos, pkPos, ch, dbVal) => {
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      ctx.font = `700 ${Math.max(11, Math.round(h * 0.09))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = 'rgba(203, 213, 225, 0.75)';
      ctx.fillText(ch, 14, y + rowH * 0.5);

      const litCount = Math.round(pos * segs);
      const pkIdx = Math.min(segs - 1, Math.round(pkPos * segs) - 1);

      for (let i = 0; i < segs; i++) {
        const sx = padLeft + i * (segW + segGap);
        const frac = (i + 1) / segs;
        const colorOn = frac > 0.82 ? '#ef4444' : (frac > 0.62 ? '#f59e0b' : '#22c55e');
        const colorOff = frac > 0.82 ? 'rgba(239, 68, 68, 0.14)' : (frac > 0.62 ? 'rgba(245, 158, 11, 0.13)' : 'rgba(34, 197, 94, 0.12)');
        const isLit = i < litCount;
        const isPeak = pkIdx >= 0 && i === pkIdx && pkPos > 0.02;

        if (isLit || isPeak) {
          ctx.save();
          ctx.fillStyle = colorOn;
          ctx.shadowColor = colorOn;
          ctx.shadowBlur = isPeak ? 10 : 6;
          ctx.fillRect(sx, y, segW, rowH);
          ctx.restore();
        } else {
          ctx.fillStyle = colorOff;
          ctx.fillRect(sx, y, segW, rowH);
        }
      }

      const txt = dbVal <= -55 ? '-∞ dB' : `${dbVal >= 0 ? '+' : ''}${dbVal.toFixed(1)}`;
      ctx.textAlign = 'right';
      ctx.font = `600 ${Math.max(10.5, Math.round(h * 0.09))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = pos > 0.82 ? '#f87171' : 'rgba(226, 232, 240, 0.85)';
      ctx.fillText(txt, w - 12, y + rowH * 0.5);
    };

    drawLedRow(yL, posL, peakHoldL, 'L', dispDbL);
    drawLedRow(yR, posR, peakHoldR, 'R', dispDbR);

    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.max(9, Math.round(h * 0.078))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    for (const tick of VU_TICKS) {
      if (!tick.label || !['-20', '-10', '-7', '-5', '-3', '0', '+3'].includes(tick.label)) continue;
      const x = padLeft + tick.pos * barW;
      ctx.fillStyle = tick.red ? 'rgba(248, 113, 113, 0.78)' : 'rgba(148, 163, 184, 0.65)';
      ctx.fillText(tick.label, x, scaleY);
    }
  }

  // ---- Canvas Renderer 6: Mirror Center Symmetrical Stereo VU ----
  function drawMirrorCenterVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    const bg = ctx.createLinearGradient(0, 0, 0, h);
    bg.addColorStop(0, '#0a0b0f');
    bg.addColorStop(1, '#101218');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    const cx = w * 0.5;
    const halfW = w * 0.41;
    const barY = Math.round(h * 0.30);
    const barH = Math.round(h * 0.34);

    // Base recessed track
    ctx.fillStyle = 'rgba(255, 255, 255, 0.04)';
    ctx.fillRect(cx - halfW, barY, halfW * 2, barH);

    // Left channel expands left from center; Right channel expands right
    const lenL = Math.max(0, Math.min(1, posL)) * halfW;
    const lenR = Math.max(0, Math.min(1, posR)) * halfW;

    if (lenL > 1) {
      const gL = ctx.createLinearGradient(cx, 0, cx - halfW, 0);
      gL.addColorStop(0, '#fde68a');
      gL.addColorStop(0.72, '#f59e0b');
      gL.addColorStop(1, '#ef4444');
      ctx.save();
      ctx.shadowColor = 'rgba(245, 158, 11, 0.55)';
      ctx.shadowBlur = 12;
      ctx.fillStyle = gL;
      ctx.fillRect(cx - lenL - 1, barY, lenL, barH);
      ctx.restore();
    }

    if (lenR > 1) {
      const gR = ctx.createLinearGradient(cx, 0, cx + halfW, 0);
      gR.addColorStop(0, '#fde68a');
      gR.addColorStop(0.72, '#f59e0b');
      gR.addColorStop(1, '#ef4444');
      ctx.save();
      ctx.shadowColor = 'rgba(245, 158, 11, 0.55)';
      ctx.shadowBlur = 12;
      ctx.fillStyle = gR;
      ctx.fillRect(cx + 1, barY, lenR, barH);
      ctx.restore();
    }

    // Peak wings
    if (peakHoldL > 0.015) {
      const px = cx - peakHoldL * halfW - 1;
      ctx.fillStyle = peakHoldL >= 0.78 ? '#f87171' : '#fef3c7';
      ctx.fillRect(px - 1, barY - 4, 2, barH + 8);
    }
    if (peakHoldR > 0.015) {
      const px = cx + peakHoldR * halfW + 1;
      ctx.fillStyle = peakHoldR >= 0.78 ? '#f87171' : '#fef3c7';
      ctx.fillRect(px - 1, barY - 4, 2, barH + 8);
    }

    // Center axis divider
    ctx.fillStyle = 'rgba(255, 255, 255, 0.45)';
    ctx.fillRect(cx - 1, barY - 8, 2, barH + 16);

    // Mirrored tick labels
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.max(9, Math.round(h * 0.08))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    const lblY = Math.round(h * 0.80);
    ctx.fillStyle = 'rgba(203, 213, 225, 0.62)';
    ctx.fillText('L', cx - halfW - 18, barY + barH * 0.5);
    ctx.fillText('R', cx + halfW + 18, barY + barH * 0.5);

    for (const mark of [{ p: 0.26, t: '-10' }, { p: 0.60, t: '-3' }, { p: 0.78, t: '0' }, { p: 1.0, t: '+3', red: true }]) {
      ctx.fillStyle = mark.red ? 'rgba(248, 113, 113, 0.75)' : 'rgba(148, 163, 184, 0.62)';
      ctx.fillText(mark.t, cx - mark.p * halfW, lblY);
      ctx.fillText(mark.t, cx + mark.p * halfW, lblY);
    }

    // Top telemetry
    ctx.font = `600 ${Math.max(10, Math.round(h * 0.082))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(226, 232, 240, 0.78)';
    ctx.textAlign = 'left';
    ctx.fillText(`L ${dispDbL <= -55 ? '-∞' : dispDbL.toFixed(1)} dB`, 14, 16);
    ctx.textAlign = 'right';
    ctx.fillText(`R ${dispDbR <= -55 ? '-∞' : dispDbR.toFixed(1)} dB`, w - 14, 16);
  }

  // ---- Canvas Renderer 7: CRT Phosphor Oscilloscope Envelope VU ----
  function drawCrtScopeVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);

    // Deep CRT phosphor screen
    const bg = ctx.createRadialGradient(w * 0.5, h * 0.5, 10, w * 0.5, h * 0.5, w * 0.65);
    bg.addColorStop(0, '#071b16');
    bg.addColorStop(1, '#040a09');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    // Graticule grid
    ctx.strokeStyle = 'rgba(52, 211, 153, 0.11)';
    ctx.lineWidth = 1;
    const cols = 10;
    const rows = 4;
    for (let c = 1; c < cols; c++) {
      const x = Math.round((w / cols) * c) + 0.5;
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, h);
      ctx.stroke();
    }
    for (let r = 1; r < rows; r++) {
      const y = Math.round((h / rows) * r) + 0.5;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(w, y);
      ctx.stroke();
    }

    // Center baselines for L (top half) and R (bottom half)
    const midL = h * 0.30;
    const midR = h * 0.72;
    const ampMax = h * 0.19;
    const phaseNow = performance.now() * 0.016;

    const drawTrace = (hist, midY, color, glowColor, phaseOffset) => {
      ctx.save();
      // Filled ribbon envelope
      ctx.beginPath();
      for (let i = 0; i < SCOPE_LEN; i++) {
        const idx = (scopeHead + i) % SCOPE_LEN;
        const x = (i / (SCOPE_LEN - 1)) * w;
        const amp = hist[idx] * ampMax;
        const wave = Math.sin(i * 0.52 + phaseNow + phaseOffset) * amp;
        const y = midY - wave;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.strokeStyle = color;
      ctx.lineWidth = 1.8;
      ctx.shadowColor = glowColor;
      ctx.shadowBlur = 9;
      ctx.stroke();

      // Soft mirror envelope outline
      ctx.beginPath();
      for (let i = 0; i < SCOPE_LEN; i++) {
        const idx = (scopeHead + i) % SCOPE_LEN;
        const x = (i / (SCOPE_LEN - 1)) * w;
        const amp = hist[idx] * ampMax * 0.82;
        if (i === 0) ctx.moveTo(x, midY - amp);
        else ctx.lineTo(x, midY - amp);
      }
      for (let i = SCOPE_LEN - 1; i >= 0; i--) {
        const idx = (scopeHead + i) % SCOPE_LEN;
        const x = (i / (SCOPE_LEN - 1)) * w;
        const amp = hist[idx] * ampMax * 0.82;
        ctx.lineTo(x, midY + amp);
      }
      ctx.closePath();
      ctx.fillStyle = color.replace('1)', '0.11)');
      ctx.shadowBlur = 0;
      ctx.fill();
      ctx.restore();
    };

    drawTrace(scopeHistL, midL, 'rgba(52, 211, 153, 1)', 'rgba(16, 185, 129, 0.9)', 0);
    drawTrace(scopeHistR, midR, 'rgba(56, 189, 248, 1)', 'rgba(14, 165, 233, 0.9)', 1.7);

    // Channel labels & live dB badges
    ctx.font = `700 ${Math.max(10, Math.round(h * 0.082))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.textBaseline = 'top';
    ctx.textAlign = 'left';
    ctx.fillStyle = 'rgba(110, 231, 183, 0.85)';
    ctx.fillText(`CH1 L  ${dispDbL <= -55 ? '-∞' : dispDbL.toFixed(1)} dB`, 10, 8);
    ctx.fillStyle = 'rgba(125, 211, 252, 0.85)';
    ctx.fillText(`CH2 R  ${dispDbR <= -55 ? '-∞' : dispDbR.toFixed(1)} dB`, 10, h * 0.52);

    ctx.textAlign = 'right';
    ctx.fillStyle = 'rgba(110, 231, 183, 0.55)';
    ctx.fillText('CRT · DUAL TRACE', w - 10, 8);
  }

  // ---- Main 60 FPS Animation Loop ----
  function renderFrame(ts) {
    if (!isVisible) {
      rafId = null;
      return;
    }
    const dt = lastFrameTs ? Math.min(0.05, (ts - lastFrameTs) / 1000) : 0.016;
    lastFrameTs = ts;

    const playing = isCurrentlyPlaying();

    // 1. Update hardware deck spin inertia & tonearm state
    const targetSpin = playing ? 1 : 0;
    spinSpeed += (targetSpin - spinSpeed) * Math.min(1, dt * (playing ? 3.5 : 2.2));
    if (spinSpeed < 0.002 && !playing) spinSpeed = 0;

    const chassis = document.getElementById('npDeckChassis');
    if (chassis) {
      chassis.classList.toggle('is-playing', playing);
    }

    if (spinSpeed > 0.001) {
      vinylAngle = (vinylAngle + dt * 200 * spinSpeed) % 360;    // 33 1/3 RPM = 200 deg/s
      reelAngle = (reelAngle + dt * 135 * spinSpeed) % 360;
      cassetteAngle = (cassetteAngle + dt * 155 * spinSpeed) % 360;

      const disc = document.getElementById('npVinylDisc');
      if (disc) disc.style.transform = `rotate(${vinylAngle.toFixed(2)}deg)`;

      const reelL = document.getElementById('npReelLeft');
      const reelR = document.getElementById('npReelRight');
      if (reelL) reelL.style.transform = `rotate(${reelAngle.toFixed(2)}deg)`;
      if (reelR) reelR.style.transform = `rotate(${(reelAngle * 1.12).toFixed(2)}deg)`;

      const hubL = document.getElementById('npCassetteHubL');
      const hubR = document.getElementById('npCassetteHubR');
      if (hubL) hubL.style.transform = `rotate(${cassetteAngle.toFixed(2)}deg)`;
      if (hubR) hubR.style.transform = `rotate(${(cassetteAngle * 1.08).toFixed(2)}deg)`;
    }

    // 2. Sample audio levels (Rust atomic telemetry first, then WebAudio fallback)
    if (!playing) {
      targetDbL = -60;
      targetDbR = -60;
      targetPeakL = -60;
      targetPeakR = -60;
    } else if (!rustMeterActive) {
      const ok = sampleWebAudioLevels();
      if (!ok) {
        // Gentle idle floor if remote renderer hasn't pushed telemetry yet
        targetDbL = -60;
        targetDbR = -60;
        targetPeakL = -60;
        targetPeakR = -60;
      }
    }

    // 3. Apply VU ballistics
    const rawPosL = dbToVuPos(targetDbL);
    const rawPosR = dbToVuPos(targetDbR);
    const atk = Math.min(1, dt * 18);
    const rel = Math.min(1, dt * 6.5);
    dispPosL += (rawPosL - dispPosL) * (rawPosL > dispPosL ? atk : rel);
    dispPosR += (rawPosR - dispPosR) * (rawPosR > dispPosR ? atk : rel);

    const monoDb = Math.max(targetDbL, targetDbR);
    dispDbL += (targetDbL - dispDbL) * (targetDbL > dispDbL ? atk : rel);
    dispDbR += (targetDbR - dispDbR) * (targetDbR > dispDbR ? atk : rel);
    dispDbMono += (monoDb - dispDbMono) * (monoDb > dispDbMono ? atk : rel);

    const monoPos = Math.max(dispPosL, dispPosR);
    if (monoPos >= peakHoldPos) {
      peakHoldPos = monoPos;
      peakHoldTimer = 0.85;
    } else {
      peakHoldTimer -= dt;
      if (peakHoldTimer <= 0) {
        peakHoldPos = Math.max(0, peakHoldPos - dt * 0.45);
      }
    }

    if (dispPosL >= peakHoldL) {
      peakHoldL = dispPosL;
      peakHoldTimerL = 0.85;
    } else {
      peakHoldTimerL -= dt;
      if (peakHoldTimerL <= 0) peakHoldL = Math.max(0, peakHoldL - dt * 0.5);
    }
    if (dispPosR >= peakHoldR) {
      peakHoldR = dispPosR;
      peakHoldTimerR = 0.85;
    } else {
      peakHoldTimerR -= dt;
      if (peakHoldTimerR <= 0) peakHoldR = Math.max(0, peakHoldR - dt * 0.5);
    }

    // Advance CRT Scope rolling history at ~30 Hz
    scopeAccum += dt;
    while (scopeAccum >= 0.032) {
      scopeAccum -= 0.032;
      scopeHistL[scopeHead] = dispPosL;
      scopeHistR[scopeHead] = dispPosR;
      scopeHead = (scopeHead + 1) % SCOPE_LEN;
    }

    // 4. Draw active VU canvas (DPR-aware)
    const canvas = document.getElementById('npVuCanvas');
    if (canvas) {
      const rect = canvas.getBoundingClientRect();
      if (rect.width > 20 && rect.height > 20) {
        const dpr = Math.min(2, window.devicePixelRatio || 1);
        const wantW = Math.round(rect.width * dpr);
        const wantH = Math.round(rect.height * dpr);
        if (canvas.width !== wantW || canvas.height !== wantH) {
          canvas.width = wantW;
          canvas.height = wantH;
        }
        const ctx = canvas.getContext('2d');
        if (ctx) {
          ctx.save();
          ctx.scale(dpr, dpr);
          switch (vuStyleIdx) {
            case 1:
              drawDualAnalogVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 2:
              drawMcIntoshBlueVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 3:
              drawVfdDualBarVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 4:
              drawLedStudioLadderVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 5:
              drawMirrorCenterVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 6:
              drawCrtScopeVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            default:
              drawOpticalLinearVu(ctx, rect.width, rect.height, dispPosL, dispPosR, dispDbMono);
              break;
          }
          ctx.restore();
        }
      }
    }

    rafId = requestAnimationFrame(renderFrame);
  }

  function startLoop() {
    if (isVisible) {
      syncNowPlayingInfo();
      return;
    }
    isVisible = true;
    lastFrameTs = 0;
    syncNowPlayingInfo();
    applyVuStyleUI();
    setRustMeterEnabled(true);
    if (!pollTimer) {
      pollTimer = setInterval(pollRustVuMeter, 33);
    }
    if (!rafId) {
      rafId = requestAnimationFrame(renderFrame);
    }
  }

  function stopLoop() {
    if (!isVisible) return;
    isVisible = false;
    setRustMeterEnabled(false);
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
  }

  function bindDeckEvents() {
    const modeBar = document.getElementById('npDeckModeBar');
    if (modeBar && !modeBar.dataset.bound) {
      modeBar.dataset.bound = '1';
      modeBar.addEventListener('click', (e) => {
        const btn = e.target.closest('.np-deck-mode-btn');
        if (!btn) return;
        const val = btn.dataset.deckSelect;
        if (!['auto', 'vinyl', 'tape', 'cassette'].includes(val)) return;
        deckPref = val;
        try { localStorage.setItem(DECK_PREF_KEY, deckPref); } catch (_) {}
        applyDeckModeUI();
      });
    }

    const switchVu = (delta) => {
      vuStyleIdx = (vuStyleIdx + delta + VU_STYLES.length) % VU_STYLES.length;
      try { localStorage.setItem(VU_STYLE_KEY, String(vuStyleIdx)); } catch (_) {}
      applyVuStyleUI();
    };

    const btnPrev = document.getElementById('btnNpVuPrev');
    const btnNext = document.getElementById('btnNpVuNext');
    if (btnPrev && !btnPrev.dataset.bound) {
      btnPrev.dataset.bound = '1';
      btnPrev.addEventListener('click', () => switchVu(-1));
    }
    if (btnNext && !btnNext.dataset.bound) {
      btnNext.dataset.bound = '1';
      btnNext.addEventListener('click', () => switchVu(1));
    }

    const dotsWrap = document.getElementById('npVuDots');
    if (dotsWrap && !dotsWrap.dataset.bound) {
      dotsWrap.dataset.bound = '1';
      dotsWrap.addEventListener('click', (e) => {
        const dot = e.target.closest('.np-vu-dot');
        if (!dot) return;
        const idx = parseInt(dot.dataset.vuIdx || '0', 10);
        if (idx >= 0 && idx < VU_STYLES.length) {
          vuStyleIdx = idx;
          try { localStorage.setItem(VU_STYLE_KEY, String(vuStyleIdx)); } catch (_) {}
          applyVuStyleUI();
        }
      });
    }

    applyDeckModeUI();
    applyVuStyleUI();
  }

  window.RooDeckVisualizer = {
    setVisible(visible) {
      bindDeckEvents();
      if (visible) startLoop();
      else stopLoop();
    },
    syncNowPlaying() {
      if (isVisible) syncNowPlayingInfo();
    },
    syncAnalogMode() {
      applyDeckModeUI();
    },
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bindDeckEvents);
  } else {
    bindDeckEvents();
  }
})();
