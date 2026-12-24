/* rooDSP ➔ 卷積濾波器 (IR) ➔ 量測校正：匯入 REW 量測檔，算出低頻校正檔並套用到目前的設備，
 * 300 Hz 以上另外建議參數等化器的頻段。
 * 計算都在 crates/roo-dsp/src/room_correction.rs 與 treble_eq.rs，這裡只負責選檔、預覽與套用。
 */
(function () {
  'use strict';

  const root = document.getElementById('roomCorrectionRoot');
  const api = window.electronAPI;
  if (!root || !api || !api.roomCorrectionAnalyze) return;

  const EN = {
    '量測校正': 'Measurement Correction', '匯入量測檔…': 'Import Measurements…', '用麥克風量測': 'Measure with a Microphone', '套用到': 'Apply to', '麥克風校正檔…': 'Microphone Calibration…',
    '如何用 REW 量測': 'How to measure with REW',
    '麥克風放在聆聽位置，與耳朵同高。左右喇叭分開，各量一次，音量保持不變。': 'Put the microphone at the listening position, at ear height. Measure the left and right speakers separately at the same volume.',
    '每次量測都用 File → Export → Export impulse response as WAV 匯出，檔名以 L 或 R 開頭。': 'Export every measurement with File → Export → Export impulse response as WAV. Start the file names with L or R.',
    '一次選取所有檔案匯入。多量幾個位置（例如往左、右、前、後各移 20 公分）會自動平均，結果更可靠。': 'Import all files at once. Extra positions (for example 20 cm to the left, right, front and back) are averaged and make the result more reliable.',
    '選填：REW 匯出的 WAV 不含麥克風校正，可另外載入麥克風的 .txt 或 .cal 檔。麥克風朝上時請用 90° 的檔案。': 'Optional: WAV files from REW do not include the microphone calibration, so you can load its .txt or .cal file here. Use the 90° file if the microphone points up.',
    '左': 'Left', '右': 'Right', '左＋右': 'Left + Right', '移除': 'Remove', '聲道': 'Channel',
    '左聲道': 'Left channel', '右聲道': 'Right channel', '個位置平均': 'positions averaged',
    '校正前': 'Before', '校正後（預估）': 'After (estimated)', '校正量': 'Correction',
    '平坦': 'Flat', '衰減快': 'Fast decay', '平坦與衰減的取捨': 'Balance between flat response and fast decay',
    '文字檔沒有時間資訊，無法調整衰減。': 'Text files hold no timing, so the decay cannot be adjusted.',
    '這組量測沒有能靠濾波器縮短的共振，調整不會改變結果。': 'These measurements hold no resonance that a filter can shorten, so there is nothing to adjust.',
    '頻率': 'Frequency', '衰減時間': 'Decay time', '不需要校正': 'No correction needed',
    '產生並套用': 'Create and Apply', '計算中…': 'Calculating…', '已套用量測校正': 'Measurement correction applied',
    '輸出成 Roon 校正檔': 'Export for Roon', '已儲存 Roon 校正檔': 'Roon correction file saved',
    '在 Roon 的 MUSE 新增 Convolution 並選這個 zip，不必解壓縮。建議把 Headroom Management 設為 −3 dB。': 'In Roon, add Convolution in MUSE and choose this zip without unpacking it. Setting Headroom Management to −3 dB is recommended.',
    '低頻校正前後的頻率響應': 'Frequency response before and after correction',
    '讀不到這個檔案': 'This file cannot be read',
    '這個文字檔沒有頻率響應資料，請在 REW 用 Export measurement as text 匯出': 'This text file holds no frequency response. Use Export measurement as text in REW',
    '頻率範圍不足，需要涵蓋 40 到 1000 Hz': 'The frequency range is too small, it must cover 40 to 1000 Hz',
    '檔案沒有聲音': 'The file is silent',
    '這不是脈衝響應，請在 REW 用 Export impulse response as WAV 匯出': 'This is not an impulse response. Use Export impulse response as WAV in REW',
    '衝擊之後的錄音太短，至少需要 0.3 秒': 'The recording after the impulse is too short, at least 0.3 s is needed',
    '衝擊之後的錄音偏短，最低頻的結果較不準': 'The recording after the impulse is rather short, the lowest frequencies are less accurate',
    '波形有削波，請降低音量再量一次': 'The waveform is clipped. Lower the volume and measure again',
    '雜訊太大，請提高音量或在安靜時重量': 'Too much noise. Raise the volume or measure again when it is quiet',
    '低頻雜訊偏大，結果可能不準': 'Rather noisy in the bass, the result may be inaccurate',
    '信噪比': 'S/N',
    '缺少左聲道的量測檔': 'A measurement of the left channel is missing', '缺少右聲道的量測檔': 'A measurement of the right channel is missing',
    '有兩份內容完全相同的量測，請確認左右沒有選到同一個檔案': 'Two measurements are identical. Check that left and right are not the same file',
    '檔案的長度或取樣率不同，仍可計算，建議用相同設定重新匯出': 'The files differ in length or sample rate. The result is still valid, but exporting with the same settings is better',
    '左右音量相差很多，請確認量測時音量沒有改變': 'Left and right differ a lot in level. Check that the volume was not changed between measurements',
    '麥克風校正檔無法辨識，這次沒有使用': 'The microphone calibration file was not recognized and is not used',
    '麥克風校正只套用到 WAV，REW 的文字檔視為已包含校正': 'The microphone calibration is applied to WAV files only, REW text files are taken as already calibrated',
    '量測檔': 'Measurements', '300 Hz 以下的低頻校正（卷積）': 'Bass Correction Below 300 Hz (Convolution)', '300 Hz 以上的音色微調（PEQ）': 'Tone Adjustment Above 300 Hz (PEQ)',
    '使用中': 'Active', '未載入': 'None loaded', '尚未套用': 'Not applied', '設定已變更，尚未套用': 'Changed, not applied yet', '與目前的 PEQ 不同': 'Differs from the current PEQ',
    '檔案無法讀取，沒有作用': 'File cannot be read, no effect',
    '已載入，卷積關閉中': 'Loaded, convolution is off', '已載入，類比處理開啟時無效': 'Loaded, no effect while Analog Processing is on', '已載入，DSF 直通時無效': 'Loaded, no effect during DSF direct playback',
    '已套用，卷積關閉中': 'Applied, convolution is off', '已套用，PEQ 關閉中': 'Applied, PEQ is off', '已套用，類比處理開啟時無效': 'Applied, no effect while Analog Processing is on', '已套用，DSF 直通時無效': 'Applied, no effect during DSF direct playback',
    '套用時會取代 {n}': 'Applying replaces {n}', '套用時會取代 {n}。要保留它，可以只套用下方的 PEQ': 'Applying replaces {n}. To keep it, apply only the PEQ below',
    '載入的 IR 在 300 Hz 以上已有最多 {n} dB 的調整，再套用 PEQ 可能重複校正': 'The loaded IR already changes the range above 300 Hz by up to {n} dB. Applying the PEQ as well may correct it twice', '左右平均': 'Average of both sides', '左、右': 'Left, right', '目標': 'Target',
    '高頻斜度': 'Treble slope', 'dB／倍頻程': 'dB/octave', '類型': 'Type', '增益': 'Gain',
    '峰值': 'Peak', '高架': 'High shelf',
    '套用到 PEQ': 'Apply to PEQ', '還原套用前的 PEQ': 'Restore Previous PEQ', '已套用到 PEQ': 'Applied to the PEQ', '已還原 PEQ': 'PEQ restored',
    '不需要調整，量測結果已經接近目標': 'No adjustment needed, the response is already close to the target',
    '可靠度有限': 'Limited reliability',
    '左右各只有 {n} 個位置，建議各量 5 個': 'Only {n} position(s) per side, 5 are recommended',
    '沒有麥克風校正檔，8 kHz 以上不採用（麥克風朝上請載入 90° 的檔案）': 'No microphone calibration, so nothing above 8 kHz is used (load the 90° file if the microphone points up)',
    '文字檔無法排除反射的影響，建議改用 WAV': 'Reflections cannot be removed from text files, WAV files are recommended',
    '左右最多相差 {n} dB。PEQ 左右共用，只調整兩邊都有的偏差': 'Left and right differ by up to {n} dB. The PEQ treats both sides alike, so only shared deviations are adjusted',
    '套用時會關閉 PEQ 現有的 {n} 個 300 Hz 以上頻段': 'Applying switches off {n} existing PEQ band(s) above 300 Hz',
    'PEQ 沒有足夠的空頻段，請先關閉幾段': 'The PEQ has too few free bands. Switch some off first',
    '類比處理開啟時無法使用 PEQ': 'The PEQ is not available while Analog Processing is on',
    '量測檔的高頻資料不足': 'The measurements hold too little treble',
    '300 Hz 以上調整前後的頻率響應': 'Frequency response above 300 Hz before and after the adjustment'
  };
  const NOTES = {
    fewPositions: '左右各只有 {n} 個位置，建議各量 5 個',
    noCal: '沒有麥克風校正檔，8 kHz 以上不採用（麥克風朝上請載入 90° 的檔案）',
    notGated: '文字檔無法排除反射的影響，建議改用 WAV',
    sidesDiffer: '左右最多相差 {n} dB。PEQ 左右共用，只調整兩邊都有的偏差'
  };
  const PROBLEMS = {
    unreadable: '讀不到這個檔案',
    notResponse: '這個文字檔沒有頻率響應資料，請在 REW 用 Export measurement as text 匯出',
    range: '頻率範圍不足，需要涵蓋 40 到 1000 Hz',
    silent: '檔案沒有聲音',
    notImpulse: '這不是脈衝響應，請在 REW 用 Export impulse response as WAV 匯出',
    short: '衝擊之後的錄音太短，至少需要 0.3 秒',
    shortish: '衝擊之後的錄音偏短，最低頻的結果較不準',
    clipped: '波形有削波，請降低音量再量一次',
    noise: '雜訊太大，請提高音量或在安靜時重量',
    noisy: '低頻雜訊偏大，結果可能不準',
    missingLeft: '缺少左聲道的量測檔',
    missingRight: '缺少右聲道的量測檔',
    duplicate: '有兩份內容完全相同的量測，請確認左右沒有選到同一個檔案',
    lengths: '檔案的長度或取樣率不同，仍可計算，建議用相同設定重新匯出',
    balance: '左右音量相差很多，請確認量測時音量沒有改變',
    badCal: '麥克風校正檔無法辨識，這次沒有使用',
    calText: '麥克風校正只套用到 WAV，REW 的文字檔視為已包含校正'
  };

  const isEn = () => document.documentElement.getAttribute('data-lang') === 'en';
  const T = (s) => (isEn() ? (EN[s] || s) : s);
  const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
  const baseName = (p) => p.replace(/\\/g, '/').split('/').pop();
  const signed = (v) => `${v < -0.05 ? '−' : v > 0.05 ? '+' : ''}${Math.abs(v).toFixed(1)}`;

  let files = []; // { path, channels, side }
  let calPath = null;
  let decay = 0;
  let analysis = null;
  let slope = -0.8; // dB per octave
  let treble = null; // suggested PEQ bands, null when the files hold too little treble
  let trebleRun = 0;
  let trebleTimer = null;
  let runId = 0;
  let timer = null;
  let roonFile = null; // last exported zip
  let applied = null; // { path, key } of the correction file that was created last
  let guideOpen = null; // null = open until there are files

  function guessSide(file) {
    if (file.channels >= 2) return 'both';
    const name = baseName(file.path).replace(/\.[^.]+$/, '');
    const has = (word) => new RegExp(`(^|[^a-z])(${word})(?![a-z])`, 'i').test(name);
    const left = has('l|left') || name.includes('左');
    const right = has('r|right') || name.includes('右');
    if (left !== right) return left ? 'left' : 'right';
    const count = (side) => files.filter((f) => f.side === side).length;
    return count('left') <= count('right') ? 'left' : 'right';
  }

  const request = () => ({ files: files.map(({ path, side }) => ({ path, side })), calPath, decay: decay / 100 });

  async function analyze() {
    clearTimeout(timer);
    const id = ++runId;
    // The exported file belongs to the previous settings.
    roonFile = null;
    const roonNote = root.querySelector('.rc-roon');
    if (roonNote) roonNote.remove();
    if (!files.length) {
      analysis = null;
      treble = null;
      render();
      return;
    }
    let result;
    try {
      [result] = await Promise.all([api.roomCorrectionAnalyze(request()), loadTreble()]);
    } catch (err) {
      showToast(String((err && err.message) || err));
      return;
    }
    if (id !== runId) return;
    const had = !!(analysis && analysis.correction);
    analysis = result;
    // Keep the slider element while it is being dragged.
    if (had && result.correction && root.querySelector('.rc-footer')) {
      renderResult();
      renderTreble();
    } else {
      render();
    }
  }

  async function loadTreble() {
    clearTimeout(trebleTimer);
    const id = ++trebleRun;
    const result = await api.roomCorrectionTreble(request(), slope);
    if (id === trebleRun) treble = result;
  }

  const problemText = (p) => {
    const snr = (p.code === 'noise' || p.code === 'noisy') && p.value !== null ? `（${T('信噪比')} ${Math.round(p.value)} dB）` : '';
    const level = p.code === 'balance' ? `（${Math.abs(p.value).toFixed(1)} dB）` : '';
    const extra = snr || level;
    return esc(T(PROBLEMS[p.code] || p.code) + (isEn() ? extra.replace('（', ' (').replace('）', ')') : extra));
  };
  const problemLine = (p) => `<div class="rc-problem${p.fatal ? ' fatal' : ''}">${p.fatal ? '✕' : '⚠'} ${problemText(p)}</div>`;

  function fileRow(file, i) {
    const problems = ((analysis && analysis.problems) || []).filter((p) => p.index === i);
    const sides = file.channels >= 2 ? [['both', '左＋右'], ['left', '左'], ['right', '右']] : [['left', '左'], ['right', '右']];
    return `<li class="rc-file"><div class="rc-file-main"><span class="rc-file-name" title="${esc(file.path)}">${esc(baseName(file.path))}</span>${file.device ? `<span class="rc-file-device">${esc(file.device.name)}</span>` : ''}`
      + `<span class="rc-sides" role="group" aria-label="${T('聲道')}">${sides.map(([id, t]) =>
        `<button type="button" class="${file.side === id ? 'active' : ''}" data-rc="side" data-i="${i}" data-side="${id}" aria-pressed="${file.side === id}">${T(t)}</button>`).join('')}</span>`
      + `<button type="button" class="rc-remove" data-rc="remove" data-i="${i}" title="${T('移除')}" aria-label="${T('移除')}">✕</button></div>${problems.map(problemLine).join('')}</li>`;
  }

  // Chart geometry, in viewBox units
  const W = 560, H = 250, L = 38, R = 10, TOP = 10, BOTTOM = 26, MIN = -25, MAX = 13;
  const px = (f) => L + (W - L - R) * Math.log(f / 20) / Math.log(50);
  const py = (v) => TOP + (H - TOP - BOTTOM) * (MAX - v) / (MAX - MIN);

  function chart(id, channel, freqs) {
    const line = (values, cls) => `<path class="${cls}" d="${values.map((v, i) => `${i ? 'L' : 'M'}${px(freqs[i]).toFixed(1)} ${py(v).toFixed(1)}`).join('')}"/>`;
    const cut = channel.after.map((v, i) => v - channel.before[i]);
    const grid = [-20, -10, 0, 10].map((v) => `<path class="rc-grid" d="M${L} ${py(v)}H${W - R}"/><text x="${L - 6}" y="${py(v) + 4}" text-anchor="end">${v < 0 ? '−' : ''}${Math.abs(v)}</text>`).join('')
      + [20, 50, 100, 200, 500, 1000].map((f) => `<path class="rc-grid" d="M${px(f)} ${TOP}V${H - BOTTOM}"/><text x="${px(f)}" y="${H - 8}" text-anchor="${f === 1000 ? 'end' : 'middle'}">${f}${f === 1000 ? ' Hz' : ''}</text>`).join('');
    const name = T(id === 'left' ? '左聲道' : '右聲道');
    const positions = channel.positions > 1 ? `<span class="rc-positions">${channel.positions} ${T('個位置平均')}</span>` : '';
    const rows = channel.bands.map((b) => {
      const t = (v) => (v === null ? '' : v.toFixed(2));
      const times = b.decayBefore !== null && b.decayAfter !== null ? `${t(b.decayBefore)} → ${t(b.decayAfter)} s` : '–';
      return `<tr><td>${Math.round(b.freq)} Hz</td><td>${signed(b.gainDb)} dB</td><td>${times}</td></tr>`;
    }).join('');
    return `<figure class="rc-chart" data-side="${id}"><figcaption><strong>${name}</strong>${positions}<span class="rc-readout"></span></figcaption>`
      + `<svg viewBox="0 0 ${W} ${H}" role="img" aria-label="${name} ${T('低頻校正前後的頻率響應')}"><clipPath id="rcClip-${id}"><rect x="${L}" y="${TOP}" width="${W - L - R}" height="${H - TOP - BOTTOM}"/></clipPath>${grid}`
      + `<g clip-path="url(#rcClip-${id})">${line(channel.before, 'rc-before')}${line(cut, 'rc-cut')}${line(channel.after, 'rc-after')}</g><path class="rc-cursor" d=""/></svg>`
      + (rows ? `<table class="rc-table"><thead><tr><th>${T('頻率')}</th><th>${T('校正量')}</th><th>${T('衰減時間')}</th></tr></thead><tbody>${rows}</tbody></table>`
        : `<div class="rc-none">${T('不需要校正')}</div>`) + '</figure>';
  }

  function renderResult() {
    const c = analysis.correction;
    root.querySelector('.rc-charts').innerHTML = chart('left', c.left, c.freqs) + chart('right', c.right, c.freqs);
  }

  // ----- 300 Hz 以上：建議的 PEQ 頻段 -----
  const TW = 1120, TH = 260, TMIN = -12, TMAX = 6;
  const tx = (f) => L + (TW - L - R) * Math.log(f / 150) / Math.log(20000 / 150);
  const ty = (v) => TOP + (TH - TOP - BOTTOM) * (TMAX - v) / (TMAX - TMIN);
  const fill = (text, n) => T(text).replace('{n}', n);

  // Bands of the user that would act on the range of the suggestion as well
  const actsAbove = (b) => b.on && (b.freq >= 300 || b.type === 'highshelf' || b.type === 'lowpass');
  // The device of the microphone measurement; imported files belong to the device of the player bar.
  const measuredOn = () => (files.find((f) => f.device) || {}).device || null;
  const dspNow = () => {
    if (typeof state === 'undefined' || !state.dsp) return null;
    const device = measuredOn();
    return device && device.id !== state.activeAudioZone ? getZoneDspProfile(device.id) : state.dsp;
  };
  const peqNow = () => (dspNow() || {}).peq || null;
  const targetLabel = () => {
    const device = measuredOn();
    return device ? `<span class="rc-target">${T('套用到')} <strong>${esc(device.name)}</strong></span>` : '';
  };
  const appliedText = (text) => {
    const device = measuredOn();
    return device ? `${T(text)}${isEn() ? ': ' : '：'}${device.name}` : T(text);
  };

  // ----- 狀態：都由目前實際的設定判斷 -----
  // Why a stage that is set up has no effect, '' when it works
  function blocked(dsp) {
    if (isAnalogExclusiveMode(dsp)) return '類比處理開啟時無效';
    const device = measuredOn();
    const here = dsp === state.dsp || !device || device.id === state.activeAudioZone;
    return here && !onlineBarMode() && dsfDirectActive(state.queue[state.currentTrackIndex], dsp) ? 'DSF 直通時無效' : '';
  }
  const stateOf = (text) => ({ text, on: text === '使用中' });

  function convState(dsp, prefix) {
    const { enabled, irPath } = dsp.conv;
    if (convInfoCache && convInfoCache.path === irPath && convInfoCache.info && !convInfoCache.info.ok) return stateOf('檔案無法讀取，沒有作用');
    const reason = enabled ? blocked(dsp) : '卷積關閉中';
    return stateOf(reason ? `${prefix}，${reason}` : '使用中');
  }

  function loadedState() {
    if (typeof state === 'undefined' || !state.dsp || !state.dsp.conv) return null;
    return state.dsp.conv.irPath ? convState(state.dsp, '已載入') : stateOf('未載入');
  }

  function bassState() {
    const dsp = dspNow();
    if (!dsp || !dsp.conv) return null;
    if (!applied || dsp.conv.irPath !== applied.path) return stateOf('尚未套用');
    return applied.key === JSON.stringify(request()) ? convState(dsp, '已套用') : stateOf('設定已變更，尚未套用');
  }

  function trebleState() {
    const dsp = dspNow();
    if (!dsp || !dsp.peq || !treble || !(analysis && analysis.correction)) return null;
    const { peq } = dsp;
    if (!treble.bands.length) return peq.undo ? stateOf('與目前的 PEQ 不同') : null;
    const same = (a, b) => a.type === b.type && Math.abs(a.freq - b.freq) < 0.01 && Math.abs(a.gain - b.gain) < 0.001 && Math.abs(a.q - b.q) < 0.001;
    const above = peq.bands.filter(actsAbove);
    if (above.length !== treble.bands.length || !treble.bands.every((b) => above.some((a) => same(a, b)))) {
      return stateOf(peq.undo ? '與目前的 PEQ 不同' : '尚未套用');
    }
    const reason = peq.enabled ? blocked(dsp) : 'PEQ 關閉中';
    return stateOf(reason ? `已套用，${reason}` : '使用中');
  }

  // Writes only what changed: this runs with every update of the signal path.
  function setHtml(el, html) {
    if (!el || el.dataset.html === html) return;
    el.dataset.html = html;
    el.innerHTML = html;
  }

  function showStates() {
    [['#convState', loadedState], ['.rc-bass-state', bassState], ['.rc-treble-state', trebleState]].forEach(([selector, get]) => {
      const el = document.querySelector(selector);
      if (!el) return;
      const now = get();
      el.classList.toggle('on', !!(now && now.on));
      setHtml(el, now ? T(now.text) : '');
    });
    setHtml(root.querySelector('.rc-replaces'), replacesText());
    setHtml(root.querySelector('.rc-doubled'), doubledText());
  }

  function replacesText() {
    const conv = (dspNow() || {}).conv;
    if (!conv || !conv.irPath || (applied && applied.path === conv.irPath)) return '';
    return esc(fill(treble && treble.bands.length ? '套用時會取代 {n}。要保留它，可以只套用下方的 PEQ' : '套用時會取代 {n}', baseName(conv.irPath)));
  }

  // The suggestion comes from the measurements alone, so a full-range IR would add to it.
  function doubledText() {
    const conv = (dspNow() || {}).conv;
    const info = conv && conv.enabled && convInfoCache && convInfoCache.path === conv.irPath ? convInfoCache.info : null;
    if (!info || !(info.trebleChangeDb >= 1) || !treble || !treble.bands.length) return '';
    return `<div class="rc-problem">⚠ ${esc(fill('載入的 IR 在 300 Hz 以上已有最多 {n} dB 的調整，再套用 PEQ 可能重複校正', info.trebleChangeDb.toFixed(1)))}</div>`;
  }

  function changePeq(change, options = {}) {
    const device = measuredOn();
    if (!device || device.id === state.activeAudioZone) return editPeq(change, options);
    changeZoneDsp(device.id, (dsp) => {
      change(dsp.peq);
      dsp.peq.preset = options.preset || 'custom';
    });
  }

  function trebleChart(t) {
    const line = (values, cls) => `<path class="${cls}" d="${values.map((v, i) => `${i ? 'L' : 'M'}${tx(t.freqs[i]).toFixed(1)} ${ty(v).toFixed(1)}`).join('')}"/>`;
    const grid = [-12, -9, -6, -3, 0, 3, 6].map((v) => `<path class="rc-grid" d="M${L} ${ty(v)}H${TW - R}"/><text x="${L - 6}" y="${ty(v) + 4}" text-anchor="end">${v < 0 ? '−' : ''}${Math.abs(v)}</text>`).join('')
      + [[200, '200'], [300, '300'], [500, '500'], [1000, '1k'], [2000, '2k'], [5000, '5k'], [10000, '10k'], [20000, '20k Hz']].map(([f, s]) => `<path class="rc-grid" d="M${tx(f)} ${TOP}V${TH - BOTTOM}"/><text x="${tx(f)}" y="${TH - 8}" text-anchor="${f === 20000 ? 'end' : 'middle'}">${s}</text>`).join('');
    // Outside the range that is used
    const shade = (from, to) => `<rect class="rc-unused" x="${tx(from)}" y="${TOP}" width="${tx(to) - tx(from)}" height="${TH - TOP - BOTTOM}"/>`;
    return `<figure class="rc-chart rc-treble-chart"><figcaption><strong>${T('左右平均')}</strong>${t.positions > 1 ? `<span class="rc-positions">${t.positions} ${T('個位置平均')}</span>` : ''}<span class="rc-readout"></span></figcaption>`
      + `<svg viewBox="0 0 ${TW} ${TH}" role="img" aria-label="${T('300 Hz 以上調整前後的頻率響應')}"><clipPath id="rcClip-treble"><rect x="${L}" y="${TOP}" width="${TW - L - R}" height="${TH - TOP - BOTTOM}"/></clipPath>${shade(150, 300)}${shade(t.top, 20000)}${grid}`
      + `<g clip-path="url(#rcClip-treble)">${line(t.left, 'rc-side')}${line(t.right, 'rc-side')}${line(t.target, 'rc-target')}${line(t.average, 'rc-before')}${t.bands.length ? line(t.eq, 'rc-cut') + line(t.after, 'rc-after') : ''}</g><path class="rc-cursor" d=""/></svg></figure>`;
  }

  function trebleNotes(t) {
    const notes = t.notes.filter((n) => n.code !== 'sidesDiffer').map((n) => esc(fill(NOTES[n.code] || n.code, n.value)));
    const sides = t.notes.find((n) => n.code === 'sidesDiffer');
    return (notes.length ? `<div class="rc-problem">⚠ ${T('可靠度有限')}${isEn() ? ': ' : '：'}${notes.join(isEn() ? '. ' : '；')}</div>` : '')
      + (sides ? `<div class="rc-problem">⚠ ${esc(fill(NOTES.sidesDiffer, sides.value.toFixed(1)))}</div>` : '');
  }

  function trebleResult() {
    if (!treble) return `<div class="rc-note">${T('量測檔的高頻資料不足')}</div>`;
    const keys = [['rc-key-before', '校正前'], ['rc-key-side', '左、右'], ['rc-key-target', '目標']]
      .concat(treble.bands.length ? [['rc-key-after', '校正後（預估）'], ['rc-key-cut', '校正量']] : []);
    const rows = treble.bands.map((b) => `<tr><td>${T(b.type === 'highshelf' ? '高架' : '峰值')}</td><td>${Math.round(b.freq)} Hz</td><td>${signed(b.gain)} dB</td><td>${b.q.toFixed(2)}</td></tr>`).join('');
    return trebleNotes(treble)
      + `<div class="rc-legend">${keys.map(([cls, text]) => `<span><i class="${cls}"></i>${T(text)}</span>`).join('')}</div>${trebleChart(treble)}`
      + (rows ? `<table class="rc-table"><thead><tr><th>${T('類型')}</th><th>${T('頻率')}</th><th>${T('增益')}</th><th>Q</th></tr></thead><tbody>${rows}</tbody></table>`
        : `<div class="rc-none">${T('不需要調整，量測結果已經接近目標')}</div>`);
  }

  function trebleActions() {
    const peq = peqNow();
    const replaced = peq && peq.enabled ? peq.bands.filter(actsAbove).length : 0;
    const usable = !!(analysis && analysis.correction && treble && treble.bands.length);
    return (usable && replaced ? `<span class="rc-note">${esc(fill('套用時會關閉 PEQ 現有的 {n} 個 300 Hz 以上頻段', replaced))}</span>` : '')
      + (peq && peq.undo ? `<button type="button" class="dsp-pill" data-rc="peq-undo">${T('還原套用前的 PEQ')}</button>` : '')
      + (usable ? `${targetLabel()}<button type="button" class="rc-apply" data-rc="peq-apply">${T('套用到 PEQ')}</button>` : '');
  }

  const slopeText = () => `${signed(slope)} ${T('dB／倍頻程')}`;
  const slopePct = () => Math.round((slope + 1.5) / 1.5 * 100);

  function trebleSection(c) {
    const peq = peqNow();
    if (!c && !(peq && peq.undo)) return '';
    const control = c && treble
      ? `<div class="rc-decay"><span>${T('高頻斜度')}</span><input type="range" class="rc-range rc-slope" min="-1.5" max="0" step="0.1" value="${slope}" style="--rc-pct:${slopePct()}%" aria-label="${T('高頻斜度')}"><span class="rc-slope-value">${slopeText()}</span></div>` : '';
    return `<section class="rc-step rc-treble"><div class="rc-head"><h4 class="rc-subtitle">${T('300 Hz 以上的音色微調（PEQ）')}</h4><span class="rc-state rc-treble-state"></span></div><div class="rc-doubled"></div><div class="rc-treble-result">${c ? trebleResult() : ''}</div>
      <div class="rc-footer">${control}<div class="rc-output rc-treble-actions">${trebleActions()}</div></div></section>`;
  }

  function renderTreble() {
    const result = root.querySelector('.rc-treble-result');
    if (!result) return;
    result.innerHTML = trebleResult();
    setHtml(root.querySelector('.rc-treble-actions'), trebleActions());
    showStates();
  }

  function applyTreble() {
    if (isAnalogExclusiveMode(dspNow())) return showToast(T('類比處理開啟時無法使用 PEQ'));
    const current = peqNow();
    // A switched-off equalizer keeps bands that nobody hears, they must not come back with it.
    const keep = current.bands.map((b) => current.enabled && b.on && !actsAbove(b));
    const free = keep.map((k, i) => i).filter((i) => !keep[i]);
    if (free.length < treble.bands.length) return showToast(T('PEQ 沒有足夠的空頻段，請先關閉幾段'));
    changePeq((peq) => {
      if (!peq.undo) peq.undo = { enabled: peq.enabled, preset: peq.preset, bands: peq.bands.map((b) => ({ ...b })) };
      const unused = peq.bands.filter((b, i) => !keep[i]);
      peq.bands = placePeqBands(peq.bands, treble.bands.map((b) => ({ on: true, type: b.type, freq: b.freq, gain: b.gain, q: b.q })), free);
      unused.forEach((b) => { b.on = false; });
      peq.enabled = true;
    });
    const bypass = document.getElementById('toggleMuseBypassAll');
    if (bypass && dspNow() === state.dsp) bypass.checked = false;
    sync();
    showToast(appliedText('已套用到 PEQ'));
  }

  function undoTreble() {
    const { undo } = peqNow();
    changePeq((peq) => {
      peq.enabled = undo.enabled;
      peq.bands = undo.bands;
      delete peq.undo;
    }, { preset: undo.preset });
    sync();
    showToast(appliedText('已還原 PEQ'));
  }

  // The convolution, the equalizer, the device or the track changed.
  function sync() {
    showStates();
    const actions = root.querySelector('.rc-treble-actions');
    const peq = peqNow();
    if (!actions || (!(analysis && analysis.correction) && !(peq && peq.undo))) {
      if (!!actions !== !!(peq && peq.undo)) render();
      return;
    }
    setHtml(actions, trebleActions());
  }

  function decayControl(c) {
    const reason = !c.hasDecay ? '文字檔沒有時間資訊，無法調整衰減。' : (c.adjustable ? '' : '這組量測沒有能靠濾波器縮短的共振，調整不會改變結果。');
    if (reason) return `<div class="rc-note">${T(reason)}</div>`;
    return `<div class="rc-decay"><span>${T('平坦')}</span><input type="range" class="rc-range" min="0" max="100" step="5" value="${decay}" style="--rc-pct:${decay}%" aria-label="${T('平坦與衰減的取捨')}"><span>${T('衰減快')}</span></div>`;
  }

  function render() {
    const open = guideOpen === null ? !files.length : guideOpen;
    const c = analysis && analysis.correction;
    const general = ((analysis && analysis.problems) || []).filter((p) => p.index === null);
    root.innerHTML = `<h3 class="rc-title">${T('量測校正')}</h3>
      <h4 class="rc-subtitle">${T('量測檔')}</h4>
      <div class="rc-actions">${api.roomMeasureMics ? `<button type="button" class="dsp-pill win-only" data-rc="measure">${T('用麥克風量測')}</button>` : ''}
      <button type="button" class="dsp-pill" data-rc="pick">${T('匯入量測檔…')}</button>
      <button type="button" class="dsp-pill" data-rc="cal">${T('麥克風校正檔…')}</button>
      ${calPath ? `<span class="rc-cal"><span class="rc-file-name" title="${esc(calPath)}">${esc(baseName(calPath))}</span><button type="button" class="rc-remove" data-rc="cal-remove" title="${T('移除')}" aria-label="${T('移除')}">✕</button></span>` : ''}</div>
      <details class="rc-guide"${open ? ' open' : ''}><summary>${T('如何用 REW 量測')}</summary><ol>
        <li>${T('麥克風放在聆聽位置，與耳朵同高。左右喇叭分開，各量一次，音量保持不變。')}</li>
        <li>${T('每次量測都用 File → Export → Export impulse response as WAV 匯出，檔名以 L 或 R 開頭。')}</li>
        <li>${T('一次選取所有檔案匯入。多量幾個位置（例如往左、右、前、後各移 20 公分）會自動平均，結果更可靠。')}</li>
        <li>${T('選填：REW 匯出的 WAV 不含麥克風校正，可另外載入麥克風的 .txt 或 .cal 檔。麥克風朝上時請用 90° 的檔案。')}</li></ol></details>
      ${files.length ? `<ul class="rc-files">${files.map(fileRow).join('')}</ul>` : ''}
      ${general.map(problemLine).join('')}
      ${files.length && !analysis ? `<div class="rc-note">${T('計算中…')}</div>` : ''}
      ${c ? `<section class="rc-step"><div class="rc-head"><h4 class="rc-subtitle">${T('300 Hz 以下的低頻校正（卷積）')}</h4><span class="rc-state rc-bass-state"></span></div>
      <div class="rc-legend"><span><i class="rc-key-before"></i>${T('校正前')}</span><span><i class="rc-key-after"></i>${T('校正後（預估）')}</span><span><i class="rc-key-cut"></i>${T('校正量')}</span></div>
      <div class="rc-charts"></div>
      <div class="rc-footer">${decayControl(c)}<div class="rc-output"><span class="rc-note rc-replaces"></span><button type="button" class="dsp-pill" data-rc="roon">${T('輸出成 Roon 校正檔')}</button>${targetLabel()}<button type="button" class="rc-apply" data-rc="apply">${T('產生並套用')}</button></div></div>
      ${roonFile ? `<div class="rc-roon"><strong title="${esc(roonFile)}">${esc(baseName(roonFile))}</strong><br>${T('在 Roon 的 MUSE 新增 Convolution 並選這個 zip，不必解壓縮。建議把 Headroom Management 設為 −3 dB。')}</div>` : ''}</section>` : ''}
      ${trebleSection(c)}`;
    if (c) renderResult();
    showStates();
  }

  async function pick() {
    const picked = await api.roomCorrectionPickFiles();
    for (const file of picked || []) {
      if (files.some((f) => f.path === file.path)) continue;
      files.push({ ...file, side: guessSide(file) });
    }
    if (!picked || !picked.length) return;
    render();
    await analyze();
  }

  function fileStamp() {
    const now = new Date();
    const two = (n) => String(n).padStart(2, '0');
    return `${now.getFullYear()}${two(now.getMonth() + 1)}${two(now.getDate())}-${two(now.getHours())}${two(now.getMinutes())}${two(now.getSeconds())}`;
  }

  async function exportRoon(btn) {
    btn.disabled = true;
    try {
      const saved = await api.roomCorrectionExportRoon(request(), fileStamp());
      if (!saved) return;
      roonFile = saved;
      render();
      showToast(T('已儲存 Roon 校正檔'));
    } finally {
      btn.disabled = false;
    }
  }

  async function apply(btn) {
    btn.disabled = true;
    try {
      const device = measuredOn();
      const req = request();
      const path = await api.roomCorrectionSave(req, fileStamp());
      applied = { path, key: JSON.stringify(req) };
      applyConvIr(path, device ? device.id : undefined);
      sync();
      showToast(appliedText('已套用量測校正'));
    } finally {
      btn.disabled = false;
    }
  }

  async function pickCal() {
    const path = await api.roomCorrectionPickCal();
    if (!path) return;
    calPath = path;
    render();
    await analyze();
  }

  function removeCal() {
    calPath = null;
    render();
    return analyze();
  }

  // For room-measure.js
  window.RoomCorrection = {
    pickCal,
    removeCal,
    sync,
    fileStamp,
    calName: () => (calPath ? baseName(calPath) : ''),
    // Measurements of different devices must not be averaged.
    addMeasurement: (path, device) => {
      files = files.filter((f) => !f.device || f.device.id === device.id);
      files.push({ path, channels: 2, side: 'both', device });
      render();
      return analyze();
    },
    show: () => root.scrollIntoView({ block: 'start', behavior: 'smooth' })
  };

  const ACTIONS = {
    measure: () => window.RoomMeasure.open(),
    pick,
    apply,
    roon: exportRoon,
    cal: pickCal,
    'cal-remove': removeCal,
    'peq-apply': applyTreble,
    'peq-undo': undoTreble,
    side: (btn) => { files[btn.dataset.i].side = btn.dataset.side; render(); return analyze(); },
    remove: (btn) => { files.splice(btn.dataset.i, 1); analysis = null; render(); return analyze(); }
  };

  root.addEventListener('click', async (e) => {
    if (e.target.closest('.rc-guide summary')) {
      guideOpen = !root.querySelector('.rc-guide').open;
      return;
    }
    const btn = e.target.closest('[data-rc]');
    if (!btn) return;
    try {
      await ACTIONS[btn.dataset.rc](btn);
    } catch (err) {
      showToast(String((err && err.message) || err));
    }
  });

  root.addEventListener('input', (e) => {
    if (e.target.matches('.rc-slope')) {
      slope = Number(e.target.value);
      e.target.style.setProperty('--rc-pct', `${slopePct()}%`);
      root.querySelector('.rc-slope-value').textContent = slopeText();
      clearTimeout(trebleTimer);
      trebleTimer = setTimeout(() => loadTreble().then(renderTreble).catch((err) => showToast(String((err && err.message) || err))), 120);
      return;
    }
    if (!e.target.matches('.rc-range')) return;
    decay = Number(e.target.value);
    e.target.style.setProperty('--rc-pct', `${decay}%`);
    clearTimeout(timer);
    timer = setTimeout(analyze, 120);
  });

  // Values at the pointer
  root.addEventListener('pointermove', (e) => {
    const svg = e.target.closest('.rc-chart svg');
    if (!svg || !analysis || !analysis.correction) return;
    const figure = svg.closest('.rc-chart');
    if (figure.matches('.rc-treble-chart')) {
      const area = svg.getBoundingClientRect();
      const at = ((e.clientX - area.left) / area.width * TW - L) / (TW - L - R);
      const k = Math.round(Math.max(0, Math.min(1, at)) * (treble.freqs.length - 1));
      svg.querySelector('.rc-cursor').setAttribute('d', `M${tx(treble.freqs[k])} ${TOP}V${TH - BOTTOM}`);
      figure.querySelector('.rc-readout').textContent =
        `${Math.round(treble.freqs[k])} Hz　${signed(treble.average[k])} → ${signed(treble.after[k])} dB（${T('目標')} ${signed(treble.target[k])}）`;
      return;
    }
    const { freqs } = analysis.correction;
    const channel = analysis.correction[figure.dataset.side];
    const box = svg.getBoundingClientRect();
    const share = ((e.clientX - box.left) / box.width * W - L) / (W - L - R);
    const i = Math.round(Math.max(0, Math.min(1, share)) * (freqs.length - 1));
    svg.querySelector('.rc-cursor').setAttribute('d', `M${px(freqs[i])} ${TOP}V${H - BOTTOM}`);
    figure.querySelector('.rc-readout').textContent =
      `${Math.round(freqs[i])} Hz　${signed(channel.before[i])} → ${signed(channel.after[i])} dB`;
  });
  root.addEventListener('pointerout', (e) => {
    const svg = e.target.closest('.rc-chart svg');
    if (!svg || svg.contains(e.relatedTarget)) return;
    svg.querySelector('.rc-cursor').setAttribute('d', '');
    svg.closest('.rc-chart').querySelector('.rc-readout').textContent = '';
  });

  new MutationObserver(render).observe(document.documentElement, { attributes: true, attributeFilter: ['data-lang'] });
  render();
})();
