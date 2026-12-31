// ============================================================================
// rooPlayer — Fullscreen Synced Piano Jianpu (鋼琴簡譜) Renderer
// Phrase-by-phrase static display (synced to LRC lyrics lines, or auto-phrased
// for instrumentals) with note-by-note color sweep & mini piano keyboard.
// Powered by built-in Spotify Basic Pitch ONNX (tract-onnx).
// ============================================================================
(function () {
  'use strict';

  const STORAGE_KEY_ENABLED = 'rooplayer_np_piano_jianpu';
  const STORAGE_KEY_MOVABLE = 'rooplayer_np_jianpu_movable';
  const STORAGE_KEY_VIEW = 'rooplayer_np_jianpu_view';
  const NOTE_NAMES = ['C', 'C♯', 'D', 'E♭', 'E', 'F', 'F♯', 'G', 'A♭', 'A', 'B♭', 'B'];
  // Diatonic step within octave (0=C .. 6=B) + accidental for Treble Clef staff notation
  const SEMI_TO_STAFF = [
    [0, ''], [0, '♯'], [1, ''], [2, '♭'], [2, ''], [3, ''],
    [3, '♯'], [4, ''], [5, '♭'], [5, ''], [6, '♭'], [6, ''],
  ];
  const SEMITONE_TO_JIANPU = [
    ['1', ''],
    ['1', '♯'],
    ['2', ''],
    ['3', '♭'],
    ['3', ''],
    ['4', ''],
    ['4', '♯'],
    ['5', ''],
    ['5', '♯'],
    ['6', ''],
    ['7', '♭'],
    ['7', ''],
  ];

  // Mini keyboard range: C3 (MIDI 48) to C6 (MIDI 84)
  const KB_START_MIDI = 48;
  const KB_END_MIDI = 84;
  const IS_BLACK = [false, true, false, true, false, false, true, false, true, false, true, false];
  const MAX_NOTES_PER_PHRASE = 14;

  let enabled = false;
  let movableDo = true;
  let viewMode = 'jianpu'; // 'jianpu' | 'staff'
  let soundMode = 'off'; // 'off' | 'mix' | 'solo'
  let visible = false;
  let lyricsMode = true;

  let audioCtx = null;
  let lastTriggeredKey = '';

  function ensureAudioCtx() {
    if (!audioCtx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      if (Ctx) audioCtx = new Ctx();
    }
    if (audioCtx && audioCtx.state === 'suspended') {
      audioCtx.resume().catch(() => {});
    }
    return audioCtx;
  }

  function playPianoNote(midi, durSec, vel) {
    const ctx = ensureAudioCtx();
    if (!ctx) return;
    const now = ctx.currentTime;
    const freq = 440 * Math.pow(2, (midi - 69) / 12);
    const dur = Math.max(0.14, Math.min(2.2, durSec || 0.45));
    const gainPeak = (soundMode === 'solo' ? 0.24 : 0.14) * Math.max(0.45, Math.min(1.0, vel || 0.8));

    const filter = ctx.createBiquadFilter();
    filter.type = 'lowpass';
    filter.frequency.setValueAtTime(Math.min(12000, freq * 6.5), now);
    filter.frequency.exponentialRampToValueAtTime(Math.max(400, freq * 2.2), now + 0.22);

    const env = ctx.createGain();
    env.gain.setValueAtTime(0.0001, now);
    env.gain.linearRampToValueAtTime(gainPeak, now + 0.008);
    env.gain.exponentialRampToValueAtTime(gainPeak * 0.42, now + Math.min(0.28, dur * 0.6));
    env.gain.exponentialRampToValueAtTime(0.0001, now + dur + 0.14);

    filter.connect(env);
    env.connect(ctx.destination);

    // Warm piano harmonics: fundamental (triangle) + 2nd & 3rd partials (sine)
    const partials = [
      { mult: 1, type: 'triangle', amp: 1.0 },
      { mult: 2, type: 'sine', amp: 0.34 },
      { mult: 3, type: 'sine', amp: 0.13 },
    ];
    for (const p of partials) {
      if (freq * p.mult > 14000) continue;
      const osc = ctx.createOscillator();
      const pg = ctx.createGain();
      osc.type = p.type;
      osc.frequency.setValueAtTime(freq * p.mult, now);
      pg.gain.setValueAtTime(p.amp, now);
      osc.connect(pg);
      pg.connect(filter);
      osc.start(now);
      osc.stop(now + dur + 0.18);
    }
  }

  function syncSoloMute() {
    const shouldMute = enabled && visible && lyricsMode && soundMode === 'solo';
    if (window.RooPianoJianpuHost && typeof window.RooPianoJianpuHost.setSoloMuted === 'function') {
      window.RooPianoJianpuHost.setSoloMuted(shouldMute);
    }
  }

  let currentPath = '';
  let nextPath = '';
  let score = null;
  let lyricLines = null; // [{ time, text }, ...]
  let phrases = [];      // [{ start_s, end_s, notes: [...] }]
  let loadingPath = '';
  let statusText = '';
  let errorText = '';

  let baseTimeSec = 0;
  let basePerfMs = 0;
  let isPlaying = false;
  let raf = 0;
  let prefetchTimer = 0;

  const memCache = new Map();
  const prefetched = new Set();

  try {
    enabled = localStorage.getItem(STORAGE_KEY_ENABLED) === 'true';
    const m = localStorage.getItem(STORAGE_KEY_MOVABLE);
    if (m !== null) movableDo = m !== 'false';
    const v = localStorage.getItem(STORAGE_KEY_VIEW);
    if (v === 'staff' || v === 'jianpu') viewMode = v;
  } catch (_) {}

  function invokeScore(filePath) {
    if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
      return window.__TAURI__.core.invoke('score_transcribe_track', { filePath });
    }
    if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {
      return window.__TAURI_INTERNALS__.invoke('score_transcribe_track', { filePath });
    }
    return Promise.reject(new Error('tauri_unavailable'));
  }

  function midiToJianpu(midi, tonic) {
    const baseC4 = 60 + (movableDo ? tonic : 0);
    const refC = (movableDo && tonic >= 7) ? baseC4 - 12 : baseC4;
    const diff = midi - refC;
    const oct = Math.floor(diff / 12);
    const semi = ((diff % 12) + 12) % 12;
    const [digit, acc] = SEMITONE_TO_JIANPU[semi];
    return { digit, acc, oct, name: NOTE_NAMES[midi % 12] + (Math.floor(midi / 12) - 1) };
  }

  function getNowSec() {
    if (!isPlaying || !basePerfMs) return baseTimeSec;
    const dt = Math.min(0.6, Math.max(0, (performance.now() - basePerfMs) / 1000));
    return baseTimeSec + dt;
  }

  // Split a long note list into comfortable static rows of <= MAX_NOTES_PER_PHRASE notes
  function splitChunk(notes) {
    if (notes.length <= MAX_NOTES_PER_PHRASE) {
      return [{ start_s: notes[0].start_s, end_s: notes[notes.length - 1].end_s, notes }];
    }
    const out = [];
    let cur = [];
    for (let i = 0; i < notes.length; i++) {
      const n = notes[i];
      if (cur.length > 0) {
        const prev = cur[cur.length - 1];
        const gap = n.start_s - prev.end_s;
        const span = n.end_s - cur[0].start_s;
        if (cur.length >= MAX_NOTES_PER_PHRASE || (cur.length >= 6 && gap > 0.45) || (cur.length >= 8 && span > 5.5)) {
          out.push({ start_s: cur[0].start_s, end_s: prev.end_s, notes: cur });
          cur = [];
        }
      }
      cur.push(n);
    }
    if (cur.length) {
      out.push({ start_s: cur[0].start_s, end_s: cur[cur.length - 1].end_s, notes: cur });
    }
    return out;
  }

  function rebuildPhrases() {
    phrases = [];
    if (!score || !Array.isArray(score.notes) || !score.notes.length) return;
    const notes = score.notes;

    // If synced lyrics exist, segment notes to match each lyric line's [t0, t1) window
    const validLines = Array.isArray(lyricLines)
      ? lyricLines.filter((l) => l && Number.isFinite(l.time) && (l.text || '').trim().length > 0)
      : [];

    if (validLines.length >= 2) {
      const windows = [];
      if (validLines[0].time > 0.8) {
        windows.push({ start: 0, end: validLines[0].time });
      }
      for (let i = 0; i < validLines.length; i++) {
        const t0 = validLines[i].time;
        const t1 = (i + 1 < validLines.length) ? validLines[i + 1].time : (score.duration_s || (notes[notes.length - 1].end_s + 2));
        if (t1 > t0) windows.push({ start: t0, end: t1 });
      }
      let idx = 0;
      for (const w of windows) {
        const bucket = [];
        while (idx < notes.length && notes[idx].start_s < w.end - 0.06) {
          if (notes[idx].start_s >= w.start - 0.15) {
            bucket.push(notes[idx]);
          }
          idx++;
        }
        if (bucket.length) {
          for (const sub of splitChunk(bucket)) {
            phrases.push({
              start_s: Math.min(sub.start_s, w.start),
              end_s: Math.max(sub.end_s, Math.min(w.end, sub.end_s + 0.6)),
              notes: sub.notes,
            });
          }
        }
      }
      // Any trailing notes after the last lyric line
      if (idx < notes.length) {
        for (const sub of splitChunk(notes.slice(idx))) phrases.push(sub);
      }
    } else {
      // Pure instrumental / no synced lyrics: auto-phrase by rests & length
      let cur = [];
      for (let i = 0; i < notes.length; i++) {
        const n = notes[i];
        if (cur.length > 0) {
          const prev = cur[cur.length - 1];
          const gap = n.start_s - prev.end_s;
          const span = n.end_s - cur[0].start_s;
          if (cur.length >= 12 || (cur.length >= 4 && gap > 0.45) || (cur.length >= 6 && span > 5.0)) {
            phrases.push({ start_s: cur[0].start_s, end_s: prev.end_s, notes: cur });
            cur = [];
          }
        }
        cur.push(n);
      }
      if (cur.length) {
        phrases.push({ start_s: cur[0].start_s, end_s: cur[cur.length - 1].end_s, notes: cur });
      }
    }
  }

  function findActivePhraseIndex(now) {
    if (!phrases.length) return -1;
    // Exact match inside a phrase
    for (let i = 0; i < phrases.length; i++) {
      const p = phrases[i];
      const nextStart = (i + 1 < phrases.length) ? phrases[i + 1].notes[0].start_s : Infinity;
      const pStart = p.notes[0].start_s - 0.25;
      const pEnd = Math.min(nextStart - 0.12, p.notes[p.notes.length - 1].end_s + 0.55);
      if (now >= pStart && now <= pEnd) return i;
    }
    // In a gap between phrases: show the upcoming phrase ready to start
    for (let i = 0; i < phrases.length; i++) {
      if (phrases[i].notes[0].start_s > now) return i;
    }
    return phrases.length - 1;
  }

  function updateUiVisibility() {
    const btn = document.getElementById('btnNpPianoJianpu');
    if (btn) {
      btn.setAttribute('aria-pressed', enabled ? 'true' : 'false');
      btn.classList.toggle('active', enabled);
      btn.title = enabled ? '關閉鋼琴簡譜' : '開啟鋼琴簡譜（Basic Pitch AI）';
    }
    const bar = document.getElementById('npPianoJianpuBar');
    if (bar) {
      const show = enabled && visible && lyricsMode;
      bar.hidden = !show;
      if (window.RooLyricsBackdrop && typeof window.RooLyricsBackdrop.setSuppressed === 'function') {
        window.RooLyricsBackdrop.setSuppressed(show);
      }
      if (show) {
        updateHeader();
        ensureLoaded();
        startLoop();
      } else {
        stopLoop();
      }
      syncSoloMute();
    }
  }

  function updateHeader() {
    const bar = document.getElementById('npPianoJianpuBar');
    if (bar) bar.classList.toggle('is-staff', viewMode === 'staff');
    const titleEl = document.getElementById('npJianpuTitle');
    if (titleEl) titleEl.textContent = viewMode === 'staff' ? '五線譜' : '鋼琴簡譜';
    const viewBtn = document.getElementById('btnNpJianpuView');
    if (viewBtn) {
      viewBtn.textContent = viewMode === 'staff' ? '切至簡譜' : '五線譜';
      viewBtn.title = viewMode === 'staff' ? '切換為數字簡譜顯示' : '切換為高音五線譜顯示';
    }
    const keyEl = document.getElementById('npJianpuKey');
    const modeBtn = document.getElementById('btnNpJianpuMode');
    const statusEl = document.getElementById('npJianpuStatus');
    if (keyEl) {
      if (score) {
        keyEl.textContent = (viewMode === 'staff' || movableDo) ? score.key_label : '1 = C';
        keyEl.hidden = false;
      } else {
        keyEl.hidden = true;
      }
    }
    if (modeBtn) {
      modeBtn.hidden = viewMode === 'staff';
      modeBtn.textContent = movableDo ? '首調' : '固定調';
      modeBtn.title = movableDo ? '目前為首調簡譜，點擊切換為固定調 (1=C)' : '目前為固定調簡譜，點擊切換為首調';
    }
    const sndBtn = document.getElementById('btnNpJianpuSound');
    if (sndBtn) {
      const labels = { off: '🔇 琴聲關', mix: '🎹 鋼琴+原曲', solo: '🎹 純鋼琴' };
      const titles = {
        off: '點擊開啟：原曲搭配鋼琴試聽',
        mix: '點擊切換：純鋼琴獨奏（原曲靜音）',
        solo: '點擊關閉鋼琴聲並恢復原曲音量',
      };
      sndBtn.textContent = labels[soundMode] || labels.off;
      sndBtn.title = titles[soundMode] || '';
      sndBtn.style.background = soundMode === 'off' ? '' : (soundMode === 'solo' ? 'rgba(245,158,11,0.32)' : 'rgba(167,139,250,0.32)');
      sndBtn.style.borderColor = soundMode === 'off' ? '' : (soundMode === 'solo' ? 'rgba(251,191,36,0.65)' : 'rgba(167,139,250,0.65)');
    }
    if (statusEl) {
      if (errorText) {
        statusEl.textContent = errorText;
        statusEl.className = 'np-jianpu-status is-dim';
      } else if (statusText) {
        statusEl.textContent = statusText;
        statusEl.className = 'np-jianpu-status is-loading';
      } else {
        statusEl.className = 'np-jianpu-status';
      }
    }
  }

  function schedulePrefetchNext() {
    if (!enabled || !nextPath || prefetched.has(nextPath) || memCache.has(nextPath)) return;
    if (/^(https?|tidal):/i.test(nextPath)) return;
    const target = nextPath;
    if (prefetchTimer) clearTimeout(prefetchTimer);
    prefetchTimer = setTimeout(() => {
      prefetchTimer = 0;
      if (!enabled || memCache.has(target) || prefetched.has(target)) return;
      prefetched.add(target);
      invokeScore(target).then((res) => {
        if (res && Array.isArray(res.notes)) memCache.set(target, res);
      }).catch(() => {
        prefetched.delete(target);
      });
    }, 600);
  }

  function warmCurrentAndNext() {
    if (!enabled) return;
    const cur = currentPath;
    if (!cur || /^(https?|tidal):/i.test(cur)) {
      schedulePrefetchNext();
      return;
    }
    if (memCache.has(cur)) {
      schedulePrefetchNext();
      return;
    }
    if (loadingPath === cur) return;
    setTimeout(() => {
      if (!enabled || currentPath !== cur || memCache.has(cur) || loadingPath === cur) return;
      loadingPath = cur;
      invokeScore(cur).then((res) => {
        if (loadingPath === cur) loadingPath = '';
        if (res && Array.isArray(res.notes)) {
          memCache.set(cur, res);
          if (currentPath === cur) {
            score = res;
            statusText = '';
            errorText = res.notes.length ? '' : '此曲未偵測到明顯旋律音符';
            rebuildPhrases();
            updateHeader();
          }
          schedulePrefetchNext();
        }
      }).catch(() => {
        if (loadingPath === cur) loadingPath = '';
        schedulePrefetchNext();
      });
    }, 450);
  }

  function ensureLoaded() {
    if (!enabled || !visible || !lyricsMode) return;
    if (!currentPath) {
      score = null;
      phrases = [];
      statusText = '';
      errorText = '等待播放本機音訊檔案…';
      updateHeader();
      return;
    }
    if (/^(https?|tidal):/i.test(currentPath)) {
      score = null;
      phrases = [];
      statusText = '';
      errorText = '線上串流曲目暫不支援簡譜辨識（僅支援本機／NAS 音樂檔）';
      updateHeader();
      return;
    }
    if (memCache.has(currentPath)) {
      score = memCache.get(currentPath);
      statusText = '';
      errorText = score.notes.length ? '' : '此曲未偵測到明顯旋律音符';
      rebuildPhrases();
      updateHeader();
      schedulePrefetchNext();
      return;
    }
    if (loadingPath === currentPath) return;
    const targetPath = currentPath;
    loadingPath = targetPath;
    score = null;
    phrases = [];
    errorText = '';
    statusText = '正在以 Basic Pitch AI 辨識音符…';
    updateHeader();

    invokeScore(targetPath)
      .then((res) => {
        if (loadingPath === targetPath) loadingPath = '';
        if (res && Array.isArray(res.notes)) {
          memCache.set(targetPath, res);
          if (currentPath === targetPath) {
            score = res;
            statusText = '';
            errorText = res.notes.length ? '' : '此曲未偵測到明顯旋律音符';
            rebuildPhrases();
            updateHeader();
            schedulePrefetchNext();
          }
        }
      })
      .catch((err) => {
        if (loadingPath === targetPath) loadingPath = '';
        if (currentPath === targetPath) {
          score = null;
          phrases = [];
          statusText = '';
          const msg = String(err || '');
          errorText = msg.includes('remote_unsupported')
            ? '線上串流曲目暫不支援簡譜辨識'
            : msg.includes('file_not_found')
              ? '找不到音訊檔案，無法辨識簡譜'
              : '簡譜辨識失敗';
          updateHeader();
        }
      });
  }

  function draw() {
    const canvas = document.getElementById('npPianoJianpuCanvas');
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(300, Math.round(rect.width));
    const h = Math.max(84, Math.round(rect.height));
    if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    const kbH = 22;
    const laneH = h - kbH - 6;
    const now = getNowSec();

    let activeMidi = -1;
    let activeInfo = null;

    if (score && phrases.length) {
      const tonic = score.tonic || 0;
      const pIdx = findActivePhraseIndex(now);
      if (pIdx >= 0) {
        const phrase = phrases[pIdx];
        const pNotes = phrase.notes;
        const count = pNotes.length;

        // Pick at most ONE active note so adjacent notes never glow simultaneously
        let activeIdx = -1;
        for (let i = 0; i < count; i++) {
          const n = pNotes[i];
          if (now >= n.start_s && now < n.end_s) {
            activeIdx = i;
          }
        }

        if (activeIdx >= 0) {
          const an = pNotes[activeIdx];
          activeMidi = an.midi;
          activeInfo = midiToJianpu(an.midi, tonic);
          if (isPlaying && soundMode !== 'off') {
            const key = `${pIdx}:${activeIdx}:${an.start_s.toFixed(3)}`;
            if (lastTriggeredKey !== key) {
              lastTriggeredKey = key;
              playPianoNote(an.midi, an.end_s - an.start_s, an.velocity);
            }
          }
        }

        if (viewMode === 'staff') {
          drawStaffPhrase(ctx, w, laneH, pNotes, activeIdx, now);
        } else {
          // Even, stationary spacing across the centered phrase area (no scrolling!)
          const padX = 36;
          const maxSlotW = 76;
          const availW = Math.max(120, w - padX * 2);
          const slotW = Math.min(maxSlotW, availW / Math.max(count, 1));
          const totalW = slotW * count;
          const startX = (w - totalW) * 0.5;
          const cy = laneH * 0.45;

          ctx.textAlign = 'center';
          ctx.textBaseline = 'middle';

          for (let i = 0; i < count; i++) {
            const n = pNotes[i];
            const cx = startX + (i + 0.5) * slotW;
            const active = i === activeIdx;
            const past = activeIdx >= 0 ? i < activeIdx : now >= n.end_s;
            const info = midiToJianpu(n.midi, tonic);

            if (i > 0 && i % 4 === 0) {
              const bx = startX + i * slotW;
              ctx.strokeStyle = 'rgba(255,255,255,0.14)';
              ctx.lineWidth = 1;
              ctx.beginPath();
              ctx.moveTo(bx, cy - 16);
              ctx.lineTo(bx, cy + 16);
              ctx.stroke();
            }

            if (active) {
              ctx.save();
              const halo = ctx.createRadialGradient(cx, cy, 2, cx, cy, 24);
              halo.addColorStop(0, 'rgba(167, 139, 250, 0.52)');
              halo.addColorStop(1, 'rgba(167, 139, 250, 0)');
              ctx.fillStyle = halo;
              ctx.beginPath();
              ctx.arc(cx, cy, 24, 0, Math.PI * 2);
              ctx.fill();
              ctx.restore();
            }

            ctx.font = active
              ? '700 28px "Segoe UI", system-ui, sans-serif'
              : '600 21px "Segoe UI", system-ui, sans-serif';
            ctx.fillStyle = active
              ? '#ffffff'
              : past
                ? '#c4b5fd'
                : 'rgba(255, 255, 255, 0.68)';
            ctx.fillText(info.digit, cx, cy);

            if (info.acc) {
              ctx.font = active ? '700 13px "Segoe UI", system-ui, sans-serif' : '600 11.5px "Segoe UI", system-ui, sans-serif';
              ctx.fillStyle = active ? '#fde68a' : (past ? '#ddd6fe' : 'rgba(253, 230, 138, 0.72)');
              ctx.fillText(info.acc, cx - 13, cy - 9);
            }

            if (info.oct !== 0) {
              const dots = Math.min(2, Math.abs(info.oct));
              ctx.fillStyle = active ? '#fde68a' : (past ? '#c4b5fd' : 'rgba(255, 255, 255, 0.65)');
              for (let d = 0; d < dots; d++) {
                const dy = info.oct > 0 ? cy - 17 - d * 5 : cy + 16 + d * 5;
                ctx.beginPath();
                ctx.arc(cx, dy, active ? 2.2 : 1.8, 0, Math.PI * 2);
                ctx.fill();
              }
            }

            const barW = Math.max(12, slotW - 14);
            const barX = cx - barW * 0.5;
            const barY = laneH - 10;
            ctx.fillStyle = past
              ? 'rgba(196, 181, 253, 0.65)'
              : 'rgba(255, 255, 255, 0.14)';
            ctx.beginPath();
            ctx.roundRect(barX, barY, barW, 3.5, 2);
            ctx.fill();

            if (active) {
              const frac = Math.max(0.1, Math.min(1, (now - n.start_s) / Math.max(0.05, n.end_s - n.start_s)));
              ctx.fillStyle = '#fde68a';
              ctx.beginPath();
              ctx.roundRect(barX, barY, barW * frac, 3.5, 2);
              ctx.fill();
            }
          }
        }
      }
    }

    const statusEl = document.getElementById('npJianpuStatus');
    if (statusEl && !statusText && !errorText) {
      statusEl.textContent = activeInfo
        ? (viewMode === 'staff' ? activeInfo.name : `${activeInfo.acc}${activeInfo.digit} · ${activeInfo.name}`)
        : '';
    }

    drawMiniKeyboard(ctx, w, h - kbH, kbH, activeMidi);
  }

  function midiToStaffPos(midi) {
    let m = midi;
    while (m < 55) m += 12;
    while (m > 84) m -= 12;
    const oct = Math.floor(m / 12) - 1;
    const [dia, acc] = SEMI_TO_STAFF[m % 12];
    const pos = (oct - 4) * 7 + (dia - 2);
    return { pos, acc };
  }

  function drawStaffPhrase(ctx, w, laneH, pNotes, activeIdx, now) {
    const step = 4.6;
    const bottomY = laneH * 0.68;
    const topY = bottomY - 8 * step;
    const leftPad = 52;
    const rightPad = 24;

    ctx.strokeStyle = 'rgba(255, 255, 255, 0.22)';
    ctx.lineWidth = 1;
    for (let l = 0; l < 5; l++) {
      const y = bottomY - l * 2 * step;
      ctx.beginPath();
      ctx.moveTo(14, y);
      ctx.lineTo(w - 14, y);
      ctx.stroke();
    }

    ctx.save();
    ctx.font = '44px "Segoe UI Symbol", "Apple Symbols", serif';
    ctx.fillStyle = 'rgba(255, 255, 255, 0.72)';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText('𝄞', 30, bottomY - 3.6 * step);
    ctx.restore();

    const count = pNotes.length;
    const availW = Math.max(120, w - leftPad - rightPad);
    const slotW = Math.min(72, availW / Math.max(count, 1));
    const totalW = slotW * count;
    const startX = leftPad + (availW - totalW) * 0.5;

    for (let i = 0; i < count; i++) {
      const n = pNotes[i];
      const cx = startX + (i + 0.5) * slotW;
      const active = i === activeIdx;
      const past = activeIdx >= 0 ? i < activeIdx : now >= n.end_s;
      const dur = Math.max(0.05, n.end_s - n.start_s);
      const { pos, acc } = midiToStaffPos(n.midi);
      const ny = bottomY - pos * step;

      if (i > 0 && i % 4 === 0) {
        const bx = startX + i * slotW;
        ctx.strokeStyle = 'rgba(255, 255, 255, 0.22)';
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.moveTo(bx, topY);
        ctx.lineTo(bx, bottomY);
        ctx.stroke();
      }

      if (active) {
        ctx.save();
        const halo = ctx.createRadialGradient(cx, ny, 2, cx, ny, 18);
        halo.addColorStop(0, 'rgba(253, 230, 138, 0.55)');
        halo.addColorStop(1, 'rgba(167, 139, 250, 0)');
        ctx.fillStyle = halo;
        ctx.beginPath();
        ctx.arc(cx, ny, 18, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }

      const color = active ? '#fde68a' : (past ? '#c4b5fd' : 'rgba(255, 255, 255, 0.84)');

      ctx.strokeStyle = 'rgba(255, 255, 255, 0.42)';
      ctx.lineWidth = 1.1;
      if (pos <= -2) {
        for (let p = -2; p >= pos; p -= 2) {
          const ly = bottomY - p * step;
          ctx.beginPath();
          ctx.moveTo(cx - 9, ly);
          ctx.lineTo(cx + 9, ly);
          ctx.stroke();
        }
      } else if (pos >= 10) {
        for (let p = 10; p <= pos; p += 2) {
          const ly = bottomY - p * step;
          ctx.beginPath();
          ctx.moveTo(cx - 9, ly);
          ctx.lineTo(cx + 9, ly);
          ctx.stroke();
        }
      }

      if (acc) {
        ctx.font = '700 12px "Segoe UI", system-ui, sans-serif';
        ctx.fillStyle = active ? '#fde68a' : (past ? '#ddd6fe' : 'rgba(253, 230, 138, 0.85)');
        ctx.textAlign = 'right';
        ctx.textBaseline = 'middle';
        ctx.fillText(acc, cx - 7, ny);
      }

      const isWhole = dur >= 1.25;
      const isHalf = dur >= 0.70 && !isWhole;
      const isEighth = dur < 0.28;

      ctx.save();
      ctx.translate(cx, ny);
      ctx.rotate(-0.32);
      ctx.beginPath();
      ctx.ellipse(0, 0, isWhole ? 6.2 : 5.4, 3.9, 0, 0, Math.PI * 2);
      if (isWhole || isHalf) {
        ctx.strokeStyle = color;
        ctx.lineWidth = 1.9;
        ctx.stroke();
      } else {
        ctx.fillStyle = color;
        ctx.fill();
      }
      ctx.restore();

      if (!isWhole) {
        const stemUp = pos < 4;
        const sx = stemUp ? cx + 4.8 : cx - 4.8;
        const syEnd = stemUp ? ny - 24 : ny + 24;
        ctx.strokeStyle = color;
        ctx.lineWidth = 1.5;
        ctx.beginPath();
        ctx.moveTo(sx, ny);
        ctx.lineTo(sx, syEnd);
        ctx.stroke();

        if (isEighth) {
          ctx.beginPath();
          ctx.moveTo(sx, syEnd);
          if (stemUp) {
            ctx.quadraticCurveTo(sx + 8, syEnd + 5, sx + 5, syEnd + 13);
          } else {
            ctx.quadraticCurveTo(sx + 8, syEnd - 5, sx + 5, syEnd - 13);
          }
          ctx.stroke();
        }
      }
    }
  }

  function drawMiniKeyboard(ctx, w, topY, kbH, activeMidi) {
    let whiteCount = 0;
    for (let m = KB_START_MIDI; m <= KB_END_MIDI; m++) {
      if (!IS_BLACK[m % 12]) whiteCount++;
    }
    const keyW = w / whiteCount;

    let litMidi = activeMidi;
    if (litMidi >= 0) {
      while (litMidi < KB_START_MIDI) litMidi += 12;
      while (litMidi > KB_END_MIDI) litMidi -= 12;
    }

    let wi = 0;
    for (let m = KB_START_MIDI; m <= KB_END_MIDI; m++) {
      if (IS_BLACK[m % 12]) continue;
      const x = wi * keyW;
      const isLit = m === litMidi;
      ctx.fillStyle = isLit ? 'rgba(167, 139, 250, 0.95)' : 'rgba(255, 255, 255, 0.16)';
      ctx.fillRect(x + 0.5, topY, Math.max(1, keyW - 1), kbH);
      wi++;
    }
    wi = 0;
    const bw = keyW * 0.62;
    const bh = kbH * 0.62;
    for (let m = KB_START_MIDI; m <= KB_END_MIDI; m++) {
      if (!IS_BLACK[m % 12]) {
        wi++;
        continue;
      }
      const x = wi * keyW - bw * 0.5;
      const isLit = m === litMidi;
      ctx.fillStyle = isLit ? '#f59e0b' : 'rgba(10, 11, 18, 0.88)';
      ctx.fillRect(x, topY, bw, bh);
    }
  }

  function tick() {
    if (!enabled || !visible || !lyricsMode) {
      raf = 0;
      return;
    }
    draw();
    raf = requestAnimationFrame(tick);
  }

  function startLoop() {
    if (!raf) raf = requestAnimationFrame(tick);
  }

  function stopLoop() {
    if (raf) {
      cancelAnimationFrame(raf);
      raf = 0;
    }
  }

  function initControls() {
    const btn = document.getElementById('btnNpPianoJianpu');
    if (btn && btn.hidden) {
      enabled = false;
    }
    if (btn && !btn._jianpuBound) {
      btn._jianpuBound = true;
      btn.addEventListener('click', () => {
        enabled = !enabled;
        try { localStorage.setItem(STORAGE_KEY_ENABLED, String(enabled)); } catch (_) {}
        updateUiVisibility();
      });
    }
    const viewBtn = document.getElementById('btnNpJianpuView');
    if (viewBtn && !viewBtn._jianpuBound) {
      viewBtn._jianpuBound = true;
      viewBtn.addEventListener('click', () => {
        viewMode = viewMode === 'staff' ? 'jianpu' : 'staff';
        try { localStorage.setItem(STORAGE_KEY_VIEW, viewMode); } catch (_) {}
        updateHeader();
      });
    }
    const modeBtn = document.getElementById('btnNpJianpuMode');
    if (modeBtn && !modeBtn._jianpuBound) {
      modeBtn._jianpuBound = true;
      modeBtn.addEventListener('click', () => {
        movableDo = !movableDo;
        try { localStorage.setItem(STORAGE_KEY_MOVABLE, String(movableDo)); } catch (_) {}
        updateHeader();
      });
    }
    const sndBtn = document.getElementById('btnNpJianpuSound');
    if (sndBtn && !sndBtn._jianpuBound) {
      sndBtn._jianpuBound = true;
      sndBtn.addEventListener('click', () => {
        soundMode = soundMode === 'off' ? 'mix' : (soundMode === 'mix' ? 'solo' : 'off');
        lastTriggeredKey = '';
        if (soundMode !== 'off') ensureAudioCtx();
        syncSoloMute();
        updateHeader();
      });
    }
    updateUiVisibility();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initControls);
  } else {
    initControls();
  }

  window.RooPianoJianpu = {
    setVisible(v) {
      visible = !!v;
      initControls();
      updateUiVisibility();
    },
    setLyricsMode(m) {
      lyricsMode = !!m;
      updateUiVisibility();
    },
    setLyrics(lines) {
      lyricLines = Array.isArray(lines) && lines.length ? lines : null;
      rebuildPhrases();
    },
    setTrack(filePath, nextFilePath) {
      const p = filePath || '';
      nextPath = nextFilePath || '';
      if (p !== currentPath) {
        currentPath = p;
        score = memCache.get(p) || null;
        lyricLines = null;
        phrases = [];
        lastTriggeredKey = '';
        statusText = '';
        errorText = '';
        loadingPath = '';
        if (score) rebuildPhrases();
      }
      if (enabled && visible && lyricsMode) {
        ensureLoaded();
      } else if (enabled) {
        warmCurrentAndNext();
      }
    },
    onTrackStarted(filePath, nextFilePath) {
      const p = filePath || '';
      nextPath = nextFilePath || '';
      if (p !== currentPath) {
        currentPath = p;
        score = memCache.get(p) || null;
        lyricLines = null;
        phrases = [];
        lastTriggeredKey = '';
        statusText = '';
        errorText = '';
        loadingPath = '';
        if (score) rebuildPhrases();
      }
      if (enabled) {
        if (visible && lyricsMode) ensureLoaded();
        else warmCurrentAndNext();
      }
    },
    setTime(sec, playing) {
      baseTimeSec = Number.isFinite(sec) ? sec : 0;
      basePerfMs = performance.now();
      isPlaying = !!playing;
    },
  };
})();
