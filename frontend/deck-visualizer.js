// ============================================================================
// rooPlayer — Hi-Fi Deck & VU Visualiser (Vinyl / Reel-to-Reel / Cassette)
// ============================================================================
(function () {
  'use strict';

  const DECK_PREF_KEY = 'rooplayer_deck_appearance';
  const VU_STYLE_KEY = 'rooplayer_deck_vu_style';

  // Labels carry model numbers only, never brand names. The saved preference is the index,
  // so keep the order.
  const VU_STYLES = [
    { id: 'optical', label: 'Optical Linear VU' },
    { id: 'analog', label: 'Dual Analog VU' },
    { id: 'mcintosh', label: 'Blue Analog VU' },
    { id: 'vfd', label: 'VFD Dual Bar VU' },
    { id: 'led', label: 'LED Studio Ladder' },
    { id: 'mirror', label: 'Mirror Center VU' },
    { id: 'scope', label: 'CRT Scope VU' },
    { id: 'luxman590', label: 'L-590AXII' },
    { id: 'ma12000', label: 'MA12000' },
    { id: 'accuphase6000', label: 'E-6000' },
    { id: 'luxman509z', label: 'L-509Z' },
    { id: 'taSymphonia', label: 'Symphonia' },
  ];

  // Lazy-loaded Nano Banana photorealistic needle-free VU faceplates
  const VU_PHOTO_SOURCES = {
    luxman590: 'assets/vu/vu-luxman-590.jpg',
    ma12000: 'assets/vu/vu-mcintosh-ma12000.jpg',
    accuphase6000: 'assets/vu/vu-accuphase-e6000.jpg',
    luxman509z: 'assets/vu/vu-luxman-509z.jpg',
    taSymphonia: 'assets/vu/vu-ta-symphonia.jpg',
  };
  const vuPhotoCache = {};

  // Needle geometry of each photo faceplate, in pixels of the 720x405 image: the centre and radius
  // of the printed pivot cover, and where each dB mark meets the scale arc ([dB, x, y]).
  const VU_PHOTO_SIZE = { w: 720, h: 405 };
  const VU_PHOTO_NEEDLE = {
    luxman590: {
      hub: { x: 360, y: 405, r: 64 },
      marks: [[-40, 145, 211], [-20, 204, 190], [-10, 260, 178], [-7, 297, 174], [-5, 335, 171], [-3, 372, 171],
        [-1, 421, 174], [0, 458, 179], [1, 503, 178], [2, 545, 188], [3, 585, 204]],
    },
    ma12000: {
      hub: { x: 360, y: 383, r: 72 },
      pivotY: 345, // the cover is a shallow arc; its circle centre lies far below the glass
      marks: [[-50, 141, 211], [-40, 193, 196], [-30, 260, 185], [-20, 327, 179], [-10, 393, 179], [-5, 460, 185],
        [-3, 485, 189], [-1, 508, 193], [0, 533, 198], [3, 578, 211]],
    },
    accuphase6000: {
      hub: { x: 360, y: 363, r: 65 },
      marks: [[-40, 177, 186], [-30, 230, 175], [-20, 291, 165], [-10, 354, 162], [-5, 401, 162], [0, 447, 169],
        [1, 482, 173], [2, 514, 179], [3, 545, 187]],
    },
    luxman509z: {
      hub: { x: 360, y: 370, r: 53 },
      marks: [[-40, 150, 208], [-20, 212, 189], [-10, 271, 177], [-7, 307, 173], [-5, 340, 171], [-3, 381, 171],
        [-1, 427, 175], [0, 462, 178], [1, 501, 180], [2, 539, 190], [3, 577, 203]],
    },
  };

  function getVuPhoto(key) {
    if (!VU_PHOTO_SOURCES[key]) return null;
    if (!vuPhotoCache[key]) {
      const img = new Image();
      img.decoding = 'async';
      img.src = VU_PHOTO_SOURCES[key];
      vuPhotoCache[key] = img;
    }
    const img = vuPhotoCache[key];
    return (img && img.complete && img.naturalWidth > 0) ? img : null;
  }

  // Point on the printed scale arc for a 0..1 needle position
  function photoScalePoint(marks, pos) {
    let prev = marks[0];
    let prevPos = dbToWideVuPos(prev[0]);
    if (pos <= prevPos) return { x: prev[1], y: prev[2] };
    for (let i = 1; i < marks.length; i++) {
      const curr = marks[i];
      const currPos = dbToWideVuPos(curr[0]);
      if (pos <= currPos) {
        const t = (pos - prevPos) / (currPos - prevPos);
        return { x: prev[1] + t * (curr[1] - prev[1]), y: prev[2] + t * (curr[2] - prev[2]) };
      }
      prev = curr;
      prevPos = currPos;
    }
    return { x: prev[1], y: prev[2] };
  }

  // Needle tip for the drawn faces: the line from the fixed pivot (cx, pivotY) through the scale arc.
  // The arc has its own centre (cx, arcY), so the needle is aimed at the arc point, not at the angle.
  function needleTip(cx, arcY, radius, ang, pivotY, reach = 8) {
    const ax = cx + Math.cos(ang) * (radius - 3);
    const ay = arcY + Math.sin(ang) * (radius - 3);
    const len = Math.hypot(ax - cx, ay - pivotY) || 1;
    const ux = (ax - cx) / len;
    const uy = (ay - pivotY) / len;
    return { nx: ax + ux * reach, ny: ay + uy * reach, ux, uy };
  }

  function drawPhotoNeedleOverlay(ctx, x, y, w, h, pos, peakDb, chLabel, opts) {

    // Channel tag (bottom-left)
    ctx.save();
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.max(8, Math.round(h * 0.072))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = opts.labelColor || 'rgba(255, 255, 255, 0.75)';
    ctx.fillText(chLabel, x + 12, y + h - 12);

    // Optional Peak / Power Guard LED (top-right)
    const peakHot = peakDb >= (opts.peakThresh ?? -0.9);
    if (opts.pgText) {
      ctx.textAlign = 'right';
      ctx.font = `700 ${Math.max(7, Math.round(h * 0.058))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = peakHot ? opts.peakColor : 'rgba(148, 163, 184, 0.38)';
      ctx.fillText(opts.pgText, x + w - 22, y + 14);
    }
    ctx.beginPath();
    ctx.arc(x + w - 13, y + 14, 3.2, 0, Math.PI * 2);
    ctx.fillStyle = peakHot ? (opts.peakColor || '#ef4444') : (opts.peakOffColor || 'rgba(0, 0, 0, 0.22)');
    ctx.fill();
    if (peakHot) {
      ctx.shadowColor = opts.peakColor || '#ef4444';
      ctx.shadowBlur = 10;
      ctx.fill();
      ctx.shadowBlur = 0;
    }

    // Precision damped needle + subtle drop shadow. It turns around the centre of the pivot cover in
    // the photo and starts at the edge of that cover, so its lower end always points at the centre.
    const { hub, marks } = opts.needle;
    const pivot = { x: hub.x, y: opts.needle.pivotY || hub.y };
    const target = photoScalePoint(marks, Math.max(0, Math.min(1, pos)));
    const dist = Math.hypot(target.x - pivot.x, target.y - pivot.y);
    const ux = (target.x - pivot.x) / dist;
    const uy = (target.y - pivot.y) / dist;
    const drop = pivot.y - hub.y;
    const edge = -uy * drop + Math.sqrt(uy * uy * drop * drop - drop * drop + hub.r * hub.r);
    const at = (d) => [
      x + (pivot.x + ux * d) * w / VU_PHOTO_SIZE.w,
      y + (pivot.y + uy * d) * h / VU_PHOTO_SIZE.h,
    ];
    const [bx, by] = at(edge);
    const [nx, ny] = at(dist + 16);

    // Drop shadow
    ctx.beginPath();
    ctx.moveTo(bx + 2, by + 2);
    ctx.lineTo(nx + 2, ny + 2);
    ctx.strokeStyle = opts.shadowColor || 'rgba(0, 0, 0, 0.28)';
    ctx.lineWidth = (opts.needleWidth || 2.0) + 0.5;
    ctx.stroke();

    // Main needle shaft
    if (opts.needleGlow) {
      ctx.shadowColor = opts.needleGlow;
      ctx.shadowBlur = 7;
    }
    ctx.beginPath();
    ctx.moveTo(bx, by);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = opts.needleColor || '#18100a';
    ctx.lineWidth = opts.needleWidth || 2.0;
    ctx.lineCap = 'round';
    ctx.stroke();
    ctx.shadowBlur = 0;

    if (opts.tipColor) {
      const [tx, ty] = at(dist - 38);
      ctx.beginPath();
      ctx.moveTo(tx, ty);
      ctx.lineTo(nx, ny);
      ctx.strokeStyle = opts.tipColor;
      ctx.lineWidth = (opts.needleWidth || 2.0) + 0.1;
      ctx.stroke();
    }
    ctx.restore();
  }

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

  // Same as dbToVuPos from -10 dB up. Below that it keeps going down to -50 dB, for the photo
  // faceplates whose printed scale starts at -40 or -50 dB.
  const WIDE_VU_LOW = [[-50, 0], [-40, 0.03], [-30, 0.07], [-20, 0.13], [-10, 0.26]];
  function dbToWideVuPos(db) {
    return db >= -10 ? dbToVuPos(db) : dbToTablePos(WIDE_VU_LOW, db);
  }

  // Printed scale of the Symphonia dials (100 W = 0 dB)
  const SYMPHONIA_TICKS = [
    { pos: 0.00, w: '0.01', db: -40 },
    { pos: 0.19, w: '0.1',  db: -30 },
    { pos: 0.39, w: '1',    db: -20 },
    { pos: 0.58, w: '10',   db: -10 },
    { pos: 0.78, w: '100',  db: 0 },
    { pos: 1.00, w: '200',  db: 3, red: true },
  ];
  const SYMPHONIA_SCALE = SYMPHONIA_TICKS.map((tk) => [tk.db, tk.pos]);

  // Linear interpolation in a rising [[dB, position], ...] table, clamped at both ends
  function dbToTablePos(table, db) {
    if (!Number.isFinite(db) || db <= table[0][0]) return table[0][1];
    for (let i = 1; i < table.length; i++) {
      const [hiDb, hiPos] = table[i];
      if (db <= hiDb) {
        const [loDb, loPos] = table[i - 1];
        return loPos + (db - loDb) / (hiDb - loDb) * (hiPos - loPos);
      }
    }
    return table[table.length - 1][1];
  }

  // Needle position for the scale printed on the given VU style
  function dbToStylePos(styleId, db) {
    if (styleId === 'taSymphonia') return dbToTablePos(SYMPHONIA_SCALE, db);
    return VU_PHOTO_NEEDLE[styleId] ? dbToWideVuPos(db) : dbToVuPos(db);
  }

  let deckPref = (() => {
    try {
      const saved = localStorage.getItem(DECK_PREF_KEY);
      return ['auto', 'vinyl', 'tape', 'cassette', 'd50', 'pce'].includes(saved) ? saved : 'auto';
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
  let d50Angle = 0;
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
      chassis.classList.remove('mode-vinyl', 'mode-tape', 'mode-cassette', 'mode-d50', 'mode-pce');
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

    const artUrl = (coverSrc && coverSrc.getAttribute('src')) || 'icon.png';
    ['npDeckVinylArt', 'npDeckReelArt', 'npDeckCassetteArt', 'npDeckD50Art', 'npDeckPceArt'].forEach((id) => {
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

  // The queue keeps its track while Spotify, radio or a podcast plays
  function playingFilePath() {
    try {
      if (typeof isSpotifyConnectActive === 'function' && isSpotifyConnectActive()) return null;
      if (typeof onlineBarMode === 'function' && onlineBarMode()) return null;
      const track = state.queue[state.currentTrackIndex];
      return (track && track.filePath) || null;
    } catch (_) {
      return null;
    }
  }

  async function pollRustVuMeter() {
    if (!isVisible || pollInFlight) return;
    const invoke = getTauriInvoke();
    if (!invoke) return;
    pollInFlight = true;
    try {
      const posMs = isCurrentlyPlaying() ? getSmoothPlaybackPosMs() : null;
      const snap = await invoke('audio_get_vu_meter', { posMs, filePath: playingFilePath() });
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
    const pivotY = y + h + 4;
    const { nx, ny } = needleTip(cx, cy, radius, needleAng, pivotY);

    ctx.beginPath();
    ctx.moveTo(cx + 2, pivotY + 2);
    ctx.lineTo(nx + 2, ny + 2);
    ctx.strokeStyle = 'rgba(0, 0, 0, 0.22)';
    ctx.lineWidth = 2.4;
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#14110f';
    ctx.lineWidth = 1.9;
    ctx.lineCap = 'round';
    ctx.stroke();

    // Lower pivot bezel mask
    ctx.beginPath();
    ctx.arc(cx, pivotY, 20, Math.PI, 0);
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
    const pivotY = y + h + 4;
    const { nx, ny } = needleTip(cx, cy, radius, needleAng, pivotY);

    ctx.save();
    ctx.shadowColor = 'rgba(186, 230, 253, 0.75)';
    ctx.shadowBlur = 6;
    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#f8fafc';
    ctx.lineWidth = 2.0;
    ctx.lineCap = 'round';
    ctx.stroke();
    ctx.restore();

    ctx.beginPath();
    ctx.arc(cx, pivotY, 20, Math.PI, 0);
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

  // ---- Canvas Renderer 8: Luxman L-590AXII Class-A Warm Amber Dual VU ----
  function drawSingleLuxman590Meter(ctx, x, y, w, h, pos, peakDb, chLabel) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();

    const photo = getVuPhoto('luxman590');
    if (photo) {
      ctx.drawImage(photo, x, y, w, h);
      drawPhotoNeedleOverlay(ctx, x, y, w, h, pos, peakDb, chLabel, {
        needle: VU_PHOTO_NEEDLE.luxman590,
        needleColor: '#18100a',
        needleWidth: 2.0,
        labelColor: 'rgba(36, 20, 8, 0.8)',
        peakColor: '#dc2626',
      });
      ctx.restore();
      return;
    }

    // Signature Luxman Class-A rich warm amber-orange illumination
    const cx = x + w * 0.5;
    const cy = y + h * 1.18;
    const glow = ctx.createRadialGradient(cx, y + h * 0.28, w * 0.05, cx, y + h * 0.52, w * 0.76);
    glow.addColorStop(0, '#ffd478');
    glow.addColorStop(0.42, '#f4a836');
    glow.addColorStop(0.78, '#c86f18');
    glow.addColorStop(1, '#6e3408');
    ctx.fillStyle = glow;
    ctx.fillRect(x, y, w, h);

    // Subtle recessed chamfer frame
    ctx.strokeStyle = 'rgba(35, 16, 4, 0.72)';
    ctx.lineWidth = 4;
    ctx.strokeRect(x + 1, y + 1, w - 2, h - 2);
    ctx.strokeStyle = 'rgba(255, 226, 150, 0.35)';
    ctx.lineWidth = 1;
    ctx.strokeRect(x + 4, y + 4, w - 8, h - 8);

    const radius = Math.min(w * 0.67, h * 0.96);
    const startAng = -Math.PI * 0.73;
    const endAng = -Math.PI * 0.27;
    const zeroAng = startAng + 0.78 * (endAng - startAng);

    // Primary dB arc (dark espresso to 0 dB, crimson +1..+3 dB)
    ctx.beginPath();
    ctx.arc(cx, cy, radius, startAng, zeroAng);
    ctx.strokeStyle = '#1c1208';
    ctx.lineWidth = 1.6;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, cy, radius, zeroAng, endAng);
    ctx.strokeStyle = '#b91c1c';
    ctx.lineWidth = 3.4;
    ctx.stroke();

    // Secondary lower % arc (classic Luxman dual-scale detail)
    ctx.beginPath();
    ctx.arc(cx, cy, radius - 11, startAng, zeroAng);
    ctx.strokeStyle = 'rgba(28, 18, 8, 0.5)';
    ctx.lineWidth = 1;
    ctx.stroke();

    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    const luxTicks = [
      { pos: 0.00, label: '-40', major: true },
      { pos: 0.12, label: '-20', major: true },
      { pos: 0.26, label: '-10', major: true },
      { pos: 0.38, label: '-7',  major: true },
      { pos: 0.48, label: '-5',  major: true },
      { pos: 0.60, label: '-3',  major: true },
      { pos: 0.70, label: '-1',  major: false },
      { pos: 0.78, label: '0',   major: true },
      { pos: 0.85, label: '+1',  major: false, red: true },
      { pos: 0.925, label: '+2', major: false, red: true },
      { pos: 1.00, label: '+3',  major: true, red: true },
    ];
    ctx.font = `700 ${Math.max(8.5, Math.round(h * 0.076))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    for (const tick of luxTicks) {
      const ang = startAng + tick.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      const rIn = radius - (tick.major ? 9 : 5);
      const rOut = radius + (tick.major ? 3.5 : 1.5);
      ctx.beginPath();
      ctx.moveTo(cx + cos * rIn, cy + sin * rIn);
      ctx.lineTo(cx + cos * rOut, cy + sin * rOut);
      ctx.strokeStyle = tick.red ? '#b91c1c' : '#1c1208';
      ctx.lineWidth = tick.major ? 1.5 : 1;
      ctx.stroke();

      if (tick.major) {
        const rLbl = radius + 12.5;
        ctx.fillStyle = tick.red ? '#991b1b' : '#241508';
        ctx.fillText(tick.label, cx + cos * rLbl, cy + sin * rLbl);
      }
    }

    // Model badge
    ctx.font = `500 ${Math.max(10, Math.round(h * 0.092))}px Arial, system-ui, sans-serif`;
    ctx.fillStyle = 'rgba(28, 16, 6, 0.82)';
    ctx.fillText('L-590AXII', cx, y + h * 0.56);

    ctx.font = `600 ${Math.max(7.5, Math.round(h * 0.064))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(36, 20, 8, 0.68)';
    ctx.fillText('CLASS A', cx, y + h * 0.70);

    ctx.textAlign = 'left';
    ctx.fillText(chLabel, x + 12, y + h - 12);
    ctx.textAlign = 'right';
    ctx.fillText('dB', x + w - 12, y + h - 12);

    // Subtle peak indicator dot
    const peakHot = peakDb >= -1.0;
    ctx.beginPath();
    ctx.arc(x + w - 14, y + 14, 3.2, 0, Math.PI * 2);
    ctx.fillStyle = peakHot ? '#dc2626' : 'rgba(60, 22, 8, 0.28)';
    ctx.fill();

    // Precision dark-stem needle with warm highlight
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const pivotY = y + h + 4;
    const { nx, ny } = needleTip(cx, cy, radius, needleAng, pivotY);

    ctx.beginPath();
    ctx.moveTo(cx + 2, pivotY + 2);
    ctx.lineTo(nx + 2, ny + 2);
    ctx.strokeStyle = 'rgba(30, 12, 2, 0.26)';
    ctx.lineWidth = 2.4;
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#18100a';
    ctx.lineWidth = 1.9;
    ctx.lineCap = 'round';
    ctx.stroke();

    // Lower pivot bezel mask
    ctx.beginPath();
    ctx.arc(cx, pivotY, 21, Math.PI, 0);
    ctx.fillStyle = '#1a1714';
    ctx.fill();

    ctx.restore();
  }

  function drawLuxmanL590AxiiVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    // Hairline brushed champagne-dark faceplate around twin amber meters
    const bg = ctx.createLinearGradient(0, 0, 0, h);
    bg.addColorStop(0, '#1e1b18');
    bg.addColorStop(0.5, '#141210');
    bg.addColorStop(1, '#1b1815');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    const pad = 8;
    const gap = 12;
    const meterW = Math.floor((w - pad * 2 - gap) / 2);
    const meterH = h - pad * 2;
    drawSingleLuxman590Meter(ctx, pad, pad, meterW, meterH, posL, targetPeakL, 'L');
    drawSingleLuxman590Meter(ctx, pad + meterW + gap, pad, meterW, meterH, posR, targetPeakR, 'R');
  }

  // ---- Canvas Renderer 9: McIntosh MA12000 350W Power Guard Blue Watt Meters ----
  function drawSingleMa12000Meter(ctx, x, y, w, h, pos, peakDb, chLabel) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();

    const photo = getVuPhoto('ma12000');
    if (photo) {
      ctx.drawImage(photo, x, y, w, h);
      drawPhotoNeedleOverlay(ctx, x, y, w, h, pos, peakDb, chLabel, {
        needle: VU_PHOTO_NEEDLE.ma12000,
        needleColor: '#ffffff',
        needleGlow: 'rgba(125, 211, 252, 0.92)',
        needleWidth: 2.1,
        labelColor: 'rgba(186, 230, 253, 0.85)',
        pgText: 'PG',
        peakColor: '#f59e0b',
        peakOffColor: 'rgba(15, 23, 42, 0.55)',
      });
      ctx.restore();
      return;
    }

    // Signature McIntosh MA12000 deep electric cobalt-blue backlit watt meter
    const cx = x + w * 0.5;
    const cy = y + h * 1.18;
    const face = ctx.createRadialGradient(cx, y + h * 0.30, w * 0.04, cx, y + h * 0.54, w * 0.74);
    face.addColorStop(0, '#0084ff');
    face.addColorStop(0.48, '#0048c8');
    face.addColorStop(0.84, '#00206b');
    face.addColorStop(1, '#000c2c');
    ctx.fillStyle = face;
    ctx.fillRect(x, y, w, h);

    // Chrome-silver hairline inner trim + obsidian glass border
    ctx.strokeStyle = 'rgba(2, 6, 18, 0.88)';
    ctx.lineWidth = 4;
    ctx.strokeRect(x + 1, y + 1, w - 2, h - 2);
    ctx.strokeStyle = 'rgba(186, 230, 253, 0.32)';
    ctx.lineWidth = 1;
    ctx.strokeRect(x + 3.5, y + 3.5, w - 7, h - 7);

    const radius = Math.min(w * 0.66, h * 0.94);
    const startAng = -Math.PI * 0.73;
    const endAng = -Math.PI * 0.27;
    const ratedAng = startAng + 0.84 * (endAng - startAng); // 350W rated output

    // Upper Watt scale arc (white up to 350W, crimson 350..700W)
    ctx.beginPath();
    ctx.arc(cx, cy, radius, startAng, ratedAng);
    ctx.strokeStyle = 'rgba(240, 249, 255, 0.92)';
    ctx.lineWidth = 1.6;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, cy, radius, ratedAng, endAng);
    ctx.strokeStyle = '#ff3b5c';
    ctx.lineWidth = 3.0;
    ctx.stroke();

    // Lower Decibel arc
    const dbRadius = radius - 11;
    ctx.beginPath();
    ctx.arc(cx, cy, dbRadius, startAng, endAng);
    ctx.strokeStyle = 'rgba(125, 211, 252, 0.58)';
    ctx.lineWidth = 1.0;
    ctx.stroke();

    // Authentic MA12000 350W/ch calibrated Watt scale
    const wattTicks = [
      { pos: 0.00, watt: '.0035', db: '-50' },
      { pos: 0.16, watt: '.035',  db: '-40' },
      { pos: 0.34, watt: '.35',   db: '-30' },
      { pos: 0.52, watt: '3.5',   db: '-20' },
      { pos: 0.68, watt: '35',    db: '-10' },
      { pos: 0.84, watt: '350',   db: '0' },
      { pos: 1.00, watt: '700',   db: '+3', red: true },
    ];
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';

    for (const tk of wattTicks) {
      const ang = startAng + tk.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      ctx.beginPath();
      ctx.moveTo(cx + cos * (dbRadius - 2), cy + sin * (dbRadius - 2));
      ctx.lineTo(cx + cos * (radius + 3.5), cy + sin * (radius + 3.5));
      ctx.strokeStyle = tk.red ? '#ff4d6d' : 'rgba(240, 249, 255, 0.9)';
      ctx.lineWidth = 1.4;
      ctx.stroke();

      // Upper Watt numbers
      ctx.font = `700 ${Math.max(8, Math.round(h * 0.072))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = tk.red ? '#ff708d' : '#f0f9ff';
      ctx.fillText(tk.watt, cx + cos * (radius + 12), cy + sin * (radius + 12));

      // Lower dB numbers (skip dense ends on small widths)
      if (['-40', '-20', '-10', '0'].includes(tk.db)) {
        ctx.font = `600 ${Math.max(7.2, Math.round(h * 0.06))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
        ctx.fillStyle = 'rgba(186, 230, 253, 0.72)';
        ctx.fillText(tk.db, cx + cos * (dbRadius - 9), cy + sin * (dbRadius - 9));
      }
    }

    // McIntosh MA12000 Legends
    ctx.font = `700 ${Math.max(9.5, Math.round(h * 0.084))}px system-ui, sans-serif`;
    ctx.fillStyle = 'rgba(224, 242, 254, 0.92)';
    ctx.fillText('WATTS', cx, y + h * 0.56);

    ctx.font = `600 ${Math.max(7.2, Math.round(h * 0.06))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(125, 211, 252, 0.72)';
    ctx.fillText('MA12000 · DECIBELS', cx, y + h * 0.69);

    ctx.textAlign = 'left';
    ctx.fillStyle = 'rgba(186, 230, 253, 0.78)';
    ctx.fillText(chLabel, x + 11, y + h - 11);

    // Signature McIntosh amber POWER GUARD indicator (top-right)
    const pgActive = peakDb >= -0.8;
    ctx.textAlign = 'right';
    ctx.font = `700 ${Math.max(6.8, Math.round(h * 0.056))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = pgActive ? '#fbbf24' : 'rgba(148, 163, 184, 0.36)';
    ctx.fillText('PG', x + w - 22, y + 14);

    ctx.beginPath();
    ctx.arc(x + w - 13, y + 14, 3.3, 0, Math.PI * 2);
    ctx.fillStyle = pgActive ? '#f59e0b' : 'rgba(15, 23, 42, 0.6)';
    ctx.fill();
    if (pgActive) {
      ctx.save();
      ctx.shadowColor = '#f59e0b';
      ctx.shadowBlur = 10;
      ctx.fill();
      ctx.restore();
    }

    // Luminous pure-white McIntosh needle
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const pivotY = y + h + 4;
    const { nx, ny } = needleTip(cx, cy, radius, needleAng, pivotY);

    ctx.save();
    ctx.shadowColor = 'rgba(125, 211, 252, 0.9)';
    ctx.shadowBlur = 8;
    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#ffffff';
    ctx.lineWidth = 2.1;
    ctx.lineCap = 'round';
    ctx.stroke();
    ctx.restore();

    // Glossy black lower pivot cover
    ctx.beginPath();
    ctx.arc(cx, pivotY, 21, Math.PI, 0);
    ctx.fillStyle = '#04060a';
    ctx.fill();

    ctx.restore();
  }

  function drawMcIntoshMa12000Vu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = '#030508';
    ctx.fillRect(0, 0, w, h);

    const pad = 8;
    const gap = 12;
    const meterW = Math.floor((w - pad * 2 - gap) / 2);
    const meterH = h - pad * 2;
    drawSingleMa12000Meter(ctx, pad, pad, meterW, meterH, posL, targetPeakL, 'LEFT');
    drawSingleMa12000Meter(ctx, pad + meterW + gap, pad, meterW, meterH, posR, targetPeakR, 'RIGHT');
  }

  // ---- Canvas Renderer 10: Accuphase E-6000 Champagne-Gold Peak Power Meters ----
  function drawSingleAccuphaseMeter(ctx, x, y, w, h, pos, peakDb, chLabel) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();

    const photo = getVuPhoto('accuphase6000');
    if (photo) {
      ctx.drawImage(photo, x, y, w, h);
      drawPhotoNeedleOverlay(ctx, x, y, w, h, pos, peakDb, chLabel, {
        needle: VU_PHOTO_NEEDLE.accuphase6000,
        needleColor: '#1c150c',
        tipColor: '#dc2626',
        needleWidth: 2.0,
        labelColor: 'rgba(35, 25, 11, 0.82)',
        peakColor: '#dc2626',
      });
      ctx.restore();
      return;
    }

    // Signature Accuphase warm champagne-amber backlit glass
    const cx = x + w * 0.5;
    const cy = y + h * 1.18;
    const glow = ctx.createRadialGradient(cx, y + h * 0.30, w * 0.05, cx, y + h * 0.54, w * 0.76);
    glow.addColorStop(0, '#fff0be');
    glow.addColorStop(0.45, '#f2c55c');
    glow.addColorStop(0.82, '#c88c24');
    glow.addColorStop(1, '#784e0d');
    ctx.fillStyle = glow;
    ctx.fillRect(x, y, w, h);

    // Recessed gold-trimmed inner frame
    ctx.strokeStyle = 'rgba(24, 16, 4, 0.78)';
    ctx.lineWidth = 4;
    ctx.strokeRect(x + 1, y + 1, w - 2, h - 2);
    ctx.strokeStyle = 'rgba(255, 240, 190, 0.42)';
    ctx.lineWidth = 1;
    ctx.strokeRect(x + 4, y + 4, w - 8, h - 8);

    const radius = Math.min(w * 0.67, h * 0.96);
    const startAng = -Math.PI * 0.73;
    const endAng = -Math.PI * 0.27;
    const zeroAng = startAng + 0.78 * (endAng - startAng);

    // Primary logarithmic dB arc
    ctx.beginPath();
    ctx.arc(cx, cy, radius, startAng, zeroAng);
    ctx.strokeStyle = '#1b1409';
    ctx.lineWidth = 1.6;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, cy, radius, zeroAng, endAng);
    ctx.strokeStyle = '#c81e1e';
    ctx.lineWidth = 3.4;
    ctx.stroke();

    // Lower % power arc
    ctx.beginPath();
    ctx.arc(cx, cy, radius - 11, startAng, zeroAng);
    ctx.strokeStyle = 'rgba(27, 20, 9, 0.52)';
    ctx.lineWidth = 1;
    ctx.stroke();

    const accuTicks = [
      { pos: 0.00, db: '-40', pct: '0.01' },
      { pos: 0.16, db: '-30', pct: '0.1' },
      { pos: 0.32, db: '-20', pct: '1' },
      { pos: 0.50, db: '-10', pct: '10' },
      { pos: 0.64, db: '-5',  pct: '' },
      { pos: 0.78, db: '0',   pct: '100' },
      { pos: 0.89, db: '+1',  pct: '', red: true },
      { pos: 1.00, db: '+3',  pct: '', red: true },
    ];
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    for (const tk of accuTicks) {
      const ang = startAng + tk.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      ctx.beginPath();
      ctx.moveTo(cx + cos * (radius - 10), cy + sin * (radius - 10));
      ctx.lineTo(cx + cos * (radius + 3.5), cy + sin * (radius + 3.5));
      ctx.strokeStyle = tk.red ? '#c81e1e' : '#1b1409';
      ctx.lineWidth = 1.5;
      ctx.stroke();

      ctx.font = `700 ${Math.max(8.2, Math.round(h * 0.074))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = tk.red ? '#b91c1c' : '#23190b';
      ctx.fillText(tk.db, cx + cos * (radius + 12.5), cy + sin * (radius + 12.5));

      if (tk.pct && ['1', '10', '100'].includes(tk.pct)) {
        ctx.font = `600 ${Math.max(7, Math.round(h * 0.058))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
        ctx.fillStyle = 'rgba(35, 25, 11, 0.68)';
        ctx.fillText(tk.pct, cx + cos * (radius - 18), cy + sin * (radius - 18));
      }
    }

    // Model badge
    ctx.font = `500 ${Math.max(10.5, Math.round(h * 0.095))}px Arial, system-ui, sans-serif`;
    ctx.fillStyle = 'rgba(38, 26, 16, 0.92)';
    ctx.fillText('E-6000', cx, y + h * 0.56);

    ctx.font = `600 ${Math.max(7.2, Math.round(h * 0.06))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = 'rgba(35, 25, 11, 0.72)';
    ctx.fillText('PEAK POWER', cx, y + h * 0.69);

    ctx.textAlign = 'left';
    ctx.fillText(chLabel, x + 12, y + h - 11);
    ctx.textAlign = 'right';
    ctx.fillText('dB / %', x + w - 12, y + h - 11);

    // Peak LED
    const peakHot = peakDb >= -0.8;
    ctx.beginPath();
    ctx.arc(x + w - 14, y + 14, 3.2, 0, Math.PI * 2);
    ctx.fillStyle = peakHot ? '#dc2626' : 'rgba(55, 32, 8, 0.28)';
    ctx.fill();

    // Precision Accuphase needle (dark bronze stem + crimson tip)
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const pivotY = y + h + 4;
    const { nx, ny, ux, uy } = needleTip(cx, cy, radius, needleAng, pivotY);
    const tx = nx - ux * 16;
    const ty = ny - uy * 16;

    ctx.beginPath();
    ctx.moveTo(cx + 2, pivotY + 2);
    ctx.lineTo(nx + 2, ny + 2);
    ctx.strokeStyle = 'rgba(20, 12, 2, 0.24)';
    ctx.lineWidth = 2.4;
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(tx, ty);
    ctx.strokeStyle = '#1c150c';
    ctx.lineWidth = 1.9;
    ctx.lineCap = 'round';
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(tx, ty);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#dc2626';
    ctx.lineWidth = 2.0;
    ctx.lineCap = 'round';
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, pivotY, 21, Math.PI, 0);
    ctx.fillStyle = '#1b1812';
    ctx.fill();

    ctx.restore();
  }

  function drawAccuphaseE6000Vu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    // Champagne-gold hairline metallic surround
    const bg = ctx.createLinearGradient(0, 0, 0, h);
    bg.addColorStop(0, '#30291c');
    bg.addColorStop(0.5, '#1e1a12');
    bg.addColorStop(1, '#2a2418');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    const pad = 8;
    const gap = 12;
    const meterW = Math.floor((w - pad * 2 - gap) / 2);
    const meterH = h - pad * 2;
    drawSingleAccuphaseMeter(ctx, pad, pad, meterW, meterH, posL, targetPeakL, 'L');
    drawSingleAccuphaseMeter(ctx, pad + meterW + gap, pad, meterW, meterH, posR, targetPeakR, 'R');
  }

  // ---- Canvas Renderer 11: LUXMAN L-509Z Pure-White LED Flagship Dual VU ----
  function drawSingleLuxman509zMeter(ctx, x, y, w, h, pos, peakDb, chLabel) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(x, y, w, h);
    ctx.clip();

    const photo = getVuPhoto('luxman509z');
    if (photo) {
      ctx.drawImage(photo, x, y, w, h);
      drawPhotoNeedleOverlay(ctx, x, y, w, h, pos, peakDb, chLabel, {
        needle: VU_PHOTO_NEEDLE.luxman509z,
        needleColor: '#ea580c',
        needleWidth: 2.0,
        labelColor: '#334155',
        peakColor: '#ef4444',
      });
      ctx.restore();
      return;
    }

    // Signature LUXMAN L-509Z pure-white LED backlit studio meter faceplate
    const cx = x + w * 0.5;
    const cy = y + h * 1.18;
    const glow = ctx.createRadialGradient(cx, y + h * 0.28, w * 0.05, cx, y + h * 0.55, w * 0.78);
    glow.addColorStop(0, '#ffffff');
    glow.addColorStop(0.52, '#edf2f7');
    glow.addColorStop(0.84, '#cbd5e1');
    glow.addColorStop(1, '#94a3b8');
    ctx.fillStyle = glow;
    ctx.fillRect(x, y, w, h);

    // Precision silver-anodized inner bezel
    ctx.strokeStyle = 'rgba(15, 23, 42, 0.58)';
    ctx.lineWidth = 4;
    ctx.strokeRect(x + 1, y + 1, w - 2, h - 2);
    ctx.strokeStyle = 'rgba(255, 255, 255, 0.85)';
    ctx.lineWidth = 1;
    ctx.strokeRect(x + 4, y + 4, w - 8, h - 8);

    const radius = Math.min(w * 0.67, h * 0.96);
    const startAng = -Math.PI * 0.73;
    const endAng = -Math.PI * 0.27;
    const zeroAng = startAng + 0.78 * (endAng - startAng);

    // Crisp jet-black dB scale arc + vivid scarlet overload arc
    ctx.beginPath();
    ctx.arc(cx, cy, radius, startAng, zeroAng);
    ctx.strokeStyle = '#0f172a';
    ctx.lineWidth = 1.6;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, cy, radius, zeroAng, endAng);
    ctx.strokeStyle = '#dc2626';
    ctx.lineWidth = 3.4;
    ctx.stroke();

    // Fine lower arc
    ctx.beginPath();
    ctx.arc(cx, cy, radius - 10, startAng, zeroAng);
    ctx.strokeStyle = 'rgba(15, 23, 42, 0.35)';
    ctx.lineWidth = 1;
    ctx.stroke();

    const zTicks = [
      { pos: 0.00, label: '-40', major: true },
      { pos: 0.12, label: '-20', major: true },
      { pos: 0.26, label: '-10', major: true },
      { pos: 0.38, label: '-7',  major: true },
      { pos: 0.48, label: '-5',  major: true },
      { pos: 0.60, label: '-3',  major: true },
      { pos: 0.70, label: '-1',  major: false },
      { pos: 0.78, label: '0',   major: true },
      { pos: 0.85, label: '+1',  major: false, red: true },
      { pos: 0.925, label: '+2', major: false, red: true },
      { pos: 1.00, label: '+3',  major: true, red: true },
    ];
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.max(8.5, Math.round(h * 0.076))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    for (const tick of zTicks) {
      const ang = startAng + tick.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      const rIn = radius - (tick.major ? 9 : 5);
      const rOut = radius + (tick.major ? 3.5 : 1.5);
      ctx.beginPath();
      ctx.moveTo(cx + cos * rIn, cy + sin * rIn);
      ctx.lineTo(cx + cos * rOut, cy + sin * rOut);
      ctx.strokeStyle = tick.red ? '#dc2626' : '#0f172a';
      ctx.lineWidth = tick.major ? 1.5 : 1;
      ctx.stroke();

      if (tick.major) {
        const rLbl = radius + 12.5;
        ctx.fillStyle = tick.red ? '#dc2626' : '#0f172a';
        ctx.fillText(tick.label, cx + cos * rLbl, cy + sin * rLbl);
      }
    }

    // Model badge
    ctx.font = `500 ${Math.max(10, Math.round(h * 0.092))}px Arial, system-ui, sans-serif`;
    ctx.fillStyle = '#0f172a';
    ctx.fillText('L-509Z', cx, y + h * 0.56);

    ctx.font = `600 ${Math.max(7.4, Math.round(h * 0.062))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
    ctx.fillStyle = '#475569';
    ctx.fillText('VU', cx, y + h * 0.69);

    ctx.textAlign = 'left';
    ctx.fillStyle = '#334155';
    ctx.fillText(chLabel, x + 12, y + h - 11);
    ctx.textAlign = 'right';
    ctx.fillText('dB', x + w - 12, y + h - 11);

    // Subtle red peak dot
    const peakHot = peakDb >= -0.8;
    ctx.beginPath();
    ctx.arc(x + w - 14, y + 14, 3.2, 0, Math.PI * 2);
    ctx.fillStyle = peakHot ? '#ef4444' : 'rgba(15, 23, 42, 0.2)';
    ctx.fill();

    // Signature L-509Z vivid orange-red pointer needle
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const pivotY = y + h + 4;
    const { nx, ny } = needleTip(cx, cy, radius, needleAng, pivotY);

    ctx.beginPath();
    ctx.moveTo(cx + 2, pivotY + 2);
    ctx.lineTo(nx + 2, ny + 2);
    ctx.strokeStyle = 'rgba(15, 23, 42, 0.18)';
    ctx.lineWidth = 2.4;
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#ea580c';
    ctx.lineWidth = 2.0;
    ctx.lineCap = 'round';
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, pivotY, 21, Math.PI, 0);
    ctx.fillStyle = '#1e293b';
    ctx.fill();

    ctx.restore();
  }

  function drawLuxmanL509zVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);
    // Blasted-silver metallic surround frame
    const bg = ctx.createLinearGradient(0, 0, 0, h);
    bg.addColorStop(0, '#272c35');
    bg.addColorStop(0.5, '#191d24');
    bg.addColorStop(1, '#232830');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    const pad = 8;
    const gap = 12;
    const meterW = Math.floor((w - pad * 2 - gap) / 2);
    const meterH = h - pad * 2;
    drawSingleLuxman509zMeter(ctx, pad, pad, meterW, meterH, posL, targetPeakL, 'L');
    drawSingleLuxman509zMeter(ctx, pad + meterW + gap, pad, meterW, meterH, posR, targetPeakR, 'R');
  }

  // ---- Canvas Renderer 12: T+A Symphonia Authentic Circular Dual VU + Brushed Silver Faceplate ----
  function drawSingleTaSymphoniaCircularMeter(ctx, cx, cy, r, pos, peakDb) {
    ctx.save();

    // Machined recessed chamfered circular bezel on silver aluminum faceplate
    const bezelGrad = ctx.createLinearGradient(cx - r, cy - r, cx + r, cy + r);
    bezelGrad.addColorStop(0, '#7c828c');
    bezelGrad.addColorStop(0.5, '#2b2f36');
    bezelGrad.addColorStop(1, '#e2e6ec');
    ctx.beginPath();
    ctx.arc(cx, cy, r + 3.5, 0, Math.PI * 2);
    ctx.fillStyle = bezelGrad;
    ctx.fill();

    // Clip to circular dial interior
    ctx.beginPath();
    ctx.arc(cx, cy, r, 0, Math.PI * 2);
    ctx.clip();

    // Pure-white backlit upper dial face
    const dialGrad = ctx.createRadialGradient(cx, cy - r * 0.25, r * 0.08, cx, cy, r * 1.05);
    dialGrad.addColorStop(0, '#ffffff');
    dialGrad.addColorStop(0.7, '#eef2f6');
    dialGrad.addColorStop(1, '#cfd6df');
    ctx.fillStyle = dialGrad;
    ctx.fillRect(cx - r, cy - r, r * 2, r * 2);

    // Subtle top inner shadow inside recessed glass
    ctx.beginPath();
    ctx.arc(cx, cy, r - 0.5, 0, Math.PI * 2);
    ctx.strokeStyle = 'rgba(15, 23, 42, 0.28)';
    ctx.lineWidth = 3;
    ctx.stroke();

    // Scale geometry: the arc has its own centre, the needle turns around the centre of the lower dome
    const scaleY = cy + r * 0.62;
    const pivotY = cy + r * 0.22;
    const arcR = r * 1.12;
    const startAng = -Math.PI * 0.72;
    const endAng = -Math.PI * 0.28;
    const zeroAng = startAng + 0.78 * (endAng - startAng);

    // Top micro-label "POWER OUTPUT"
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.max(5.5, Math.round(r * 0.115))}px "Segoe UI", system-ui, sans-serif`;
    ctx.fillStyle = '#475569';
    ctx.fillText('POWER OUTPUT', cx, cy - r * 0.82);

    // Upper Watt arc (charcoal) + red overload segment
    ctx.beginPath();
    ctx.arc(cx, scaleY, arcR, startAng, zeroAng);
    ctx.strokeStyle = '#18181b';
    ctx.lineWidth = 1.1;
    ctx.stroke();

    ctx.beginPath();
    ctx.arc(cx, scaleY, arcR, zeroAng, endAng);
    ctx.strokeStyle = '#dc2626';
    ctx.lineWidth = 1.9;
    ctx.stroke();

    // Watt and dB ticks
    for (const tk of SYMPHONIA_TICKS) {
      const ang = startAng + tk.pos * (endAng - startAng);
      const cos = Math.cos(ang);
      const sin = Math.sin(ang);
      ctx.beginPath();
      ctx.moveTo(cx + cos * (arcR - 5.5), scaleY + sin * (arcR - 5.5));
      ctx.lineTo(cx + cos * (arcR + 2.5), scaleY + sin * (arcR + 2.5));
      ctx.strokeStyle = tk.red ? '#dc2626' : '#18181b';
      ctx.lineWidth = 1.1;
      ctx.stroke();

      ctx.font = `700 ${Math.max(5.5, Math.round(r * 0.125))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = tk.red ? '#dc2626' : '#0f172a';
      if (tk.pos === 0 || tk.pos === 1) {
        // The end labels would run over the bezel at the radius of the others
        ctx.fillText(tk.w, cx + Math.sign(cos) * r * 0.74, cy - r * 0.42);
      } else {
        ctx.fillText(tk.w, cx + cos * (arcR + 9), scaleY + sin * (arcR + 9));
      }

      ctx.font = `600 ${Math.max(5, Math.round(r * 0.105))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = tk.red ? '#dc2626' : '#64748b';
      ctx.fillText(tk.db > 0 ? `+${tk.db}` : String(tk.db), cx + cos * (arcR - 11.5), scaleY + sin * (arcR - 11.5));
    }

    // Signature vivid red razor-thin pointer needle
    const clampedPos = Math.max(0, Math.min(1, pos));
    const needleAng = startAng + clampedPos * (endAng - startAng);
    const { nx, ny } = needleTip(cx, scaleY, arcR, needleAng, pivotY);

    ctx.beginPath();
    ctx.moveTo(cx + 1.2, pivotY + 1.2);
    ctx.lineTo(nx + 1.2, ny + 1.2);
    ctx.strokeStyle = 'rgba(15, 23, 42, 0.18)';
    ctx.lineWidth = 1.8;
    ctx.stroke();

    ctx.beginPath();
    ctx.moveTo(cx, pivotY);
    ctx.lineTo(nx, ny);
    ctx.strokeStyle = '#dc2626';
    ctx.lineWidth = 1.5;
    ctx.lineCap = 'round';
    ctx.stroke();

    // Signature glossy jet-black lower semicircular mask with center dome
    const maskY = cy + r * 0.18;
    const blackGrad = ctx.createLinearGradient(cx, maskY, cx, cy + r);
    blackGrad.addColorStop(0, '#181a1f');
    blackGrad.addColorStop(0.45, '#090a0d');
    blackGrad.addColorStop(1, '#14161b');
    ctx.fillStyle = blackGrad;
    ctx.beginPath();
    ctx.moveTo(cx - r - 2, maskY);
    ctx.lineTo(cx - r * 0.34, maskY);
    ctx.arc(cx, pivotY, r * 0.34, Math.PI, 0, false);
    ctx.lineTo(cx + r * 0.34, maskY);
    ctx.lineTo(cx + r + 2, maskY);
    ctx.lineTo(cx + r + 2, cy + r + 2);
    ctx.lineTo(cx - r - 2, cy + r + 2);
    ctx.closePath();
    ctx.fill();

    // Subtle peak dot inside lower black mask when hot
    if (peakDb >= -0.8) {
      ctx.beginPath();
      ctx.arc(cx, cy + r * 0.56, 2.5, 0, Math.PI * 2);
      ctx.fillStyle = '#ef4444';
      ctx.shadowColor = '#ef4444';
      ctx.shadowBlur = 8;
      ctx.fill();
      ctx.shadowBlur = 0;
    }

    ctx.restore();
  }

  function drawTaSymphoniaVu(ctx, w, h, posL, posR) {
    ctx.clearRect(0, 0, w, h);

    // Signature T+A Symphonia brushed silver-anodized aluminum faceplate
    const plateGrad = ctx.createLinearGradient(0, 0, 0, h);
    plateGrad.addColorStop(0, '#dfe3e8');
    plateGrad.addColorStop(0.5, '#cbd0d7');
    plateGrad.addColorStop(1, '#b8bec7');
    ctx.fillStyle = plateGrad;
    ctx.fillRect(0, 0, w, h);

    // Subtle horizontal brushed-aluminum hairline grain
    ctx.fillStyle = 'rgba(255, 255, 255, 0.14)';
    ctx.fillRect(0, 0, w, 1.5);
    ctx.fillStyle = 'rgba(15, 23, 42, 0.16)';
    ctx.fillRect(0, h - 1.5, w, 1.5);

    // Left model name
    const leftPad = Math.max(18, Math.round(w * 0.045));
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.max(9, Math.round(h * 0.088))}px "Segoe UI", Arial, sans-serif`;
    ctx.fillStyle = '#1f2937';
    ctx.fillText('Symphonia', leftPad, h * 0.50);

    // Twin iconic circular VU meters side-by-side
    const meterR = Math.min(h * 0.39, w * 0.125);
    const cy = h * 0.50;
    const cx1 = Math.max(leftPad + 86 + meterR, w * 0.31);
    const cx2 = cx1 + meterR * 2.42;
    drawSingleTaSymphoniaCircularMeter(ctx, cx1, cy, meterR, posL, targetPeakL);
    drawSingleTaSymphoniaCircularMeter(ctx, cx2, cy, meterR, posR, targetPeakR);

    // Right-side recessed glossy-black OLED display window (matching real Symphonia faceplate!)
    const oledX = Math.round(cx2 + meterR + Math.max(16, w * 0.035));
    const oledW = Math.max(90, w - oledX - 18);
    const oledH = Math.round(h * 0.62);
    const oledY = Math.round((h - oledH) * 0.5);
    if (oledW >= 95) {
      ctx.save();
      ctx.fillStyle = '#090b0f';
      ctx.beginPath();
      ctx.roundRect(oledX, oledY, oledW, oledH, 4);
      ctx.fill();
      ctx.strokeStyle = 'rgba(15, 23, 42, 0.45)';
      ctx.lineWidth = 1.5;
      ctx.stroke();

      const fmtEl = document.getElementById('npDeckFormatBadge');
      const fmtText = (fmtEl && fmtEl.textContent) ? fmtEl.textContent.trim() : 'PCM';
      const dbLStr = dispDbL <= -55 ? '-∞' : `${dispDbL >= 0 ? '+' : ''}${dispDbL.toFixed(1)}`;
      const dbRStr = dispDbR <= -55 ? '-∞' : `${dispDbR >= 0 ? '+' : ''}${dispDbR.toFixed(1)}`;

      ctx.textAlign = 'left';
      ctx.textBaseline = 'top';
      ctx.font = `600 ${Math.max(8, Math.round(oledH * 0.14))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = 'rgba(203, 213, 225, 0.72)';
      ctx.fillText(fmtText.slice(0, 22), oledX + 10, oledY + 8);

      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.font = `600 ${Math.max(11, Math.round(oledH * 0.22))}px ui-monospace, SFMono-Regular, Consolas, monospace`;
      ctx.fillStyle = '#f8fafc';
      ctx.fillText(`L ${dbLStr}   R ${dbRStr} dB`, oledX + oledW * 0.5, oledY + oledH * 0.58);

      // Subtle OLED level progress bar at bottom
      const monoLevel = Math.max(dispPosL, dispPosR);
      const barX = oledX + 12;
      const barY = oledY + oledH - 12;
      const barW = oledW - 24;
      ctx.fillStyle = 'rgba(255, 255, 255, 0.16)';
      ctx.fillRect(barX, barY, barW, 2);
      ctx.fillStyle = monoLevel >= 0.78 ? '#ef4444' : '#f8fafc';
      ctx.fillRect(barX, barY, barW * monoLevel, 2);
      ctx.restore();
    }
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
      d50Angle = (d50Angle + dt * 310 * spinSpeed) % 360;        // Brisk optical CD spin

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

      const d50Disc = document.getElementById('npD50Disc');
      if (d50Disc) d50Disc.style.transform = `rotate(${d50Angle.toFixed(2)}deg)`;

      const pceDisc = document.getElementById('npPceDisc');
      if (pceDisc) pceDisc.style.transform = `rotate(${d50Angle.toFixed(2)}deg)`;
    }

    // Sync D-50 mini LCD clock text
    const d50Lcd = document.getElementById('npD50LcdTime');
    const curTimeEl = document.getElementById('nowPlayingCurTime');
    if (d50Lcd && curTimeEl && d50Lcd.textContent !== curTimeEl.textContent) {
      d50Lcd.textContent = curTimeEl.textContent || '0:00';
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
    const styleId = (VU_STYLES[vuStyleIdx] || VU_STYLES[0]).id;
    const rawPosL = dbToStylePos(styleId, targetDbL);
    const rawPosR = dbToStylePos(styleId, targetDbR);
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
            case 7:
              drawLuxmanL590AxiiVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 8:
              drawMcIntoshMa12000Vu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 9:
              drawAccuphaseE6000Vu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 10:
              drawLuxmanL509zVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
              break;
            case 11:
              drawTaSymphoniaVu(ctx, rect.width, rect.height, dispPosL, dispPosR);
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
        if (!['auto', 'vinyl', 'tape', 'cassette', 'd50', 'pce'].includes(val)) return;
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
