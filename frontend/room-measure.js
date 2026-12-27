/* 量測校正 ➔ 用麥克風量測：選麥克風、設定音量、量測、完成。
 * 測試音與計算都在 src-tauri/src/commands/room_measure.rs 與 crates/roo-dsp/src/room_measure.rs，
 * 量到的脈衝響應交給 room-correction.js，和匯入的檔案走同一條路。
 */
(function () {
  'use strict';

  const api = window.electronAPI;
  const correction = window.RoomCorrection;
  if (!api || !api.roomMeasureMics || !correction) return;

  const EN = {
    '用麥克風量測': 'Measure with a Microphone', '關閉': 'Close',
    '麥克風': 'Microphone', '音量': 'Level', '量測': 'Measure', '完成': 'Done',
    '重新整理': 'Refresh', '播放設備': 'Output', 'Windows 預設裝置': 'Windows default device', 'AirPlay 不支援': 'AirPlay not supported', '沒有可用的播放設備。': 'No output device available.',
    '校正會套用到': 'The correction applies to', '麥克風校正檔…': 'Microphone Calibration…', '移除': 'Remove',
    '麥克風朝上時請用 90° 的檔案': 'Use the 90° file if the microphone points up',
    '量測用': 'Measurement', '不建議': 'Not recommended',
    '請接上量測麥克風，再按「重新整理」。': 'Connect a measurement microphone, then press Refresh.',
    '這是虛擬音源，收不到喇叭的聲音。': 'This is a virtual source. It cannot hear the speakers.',
    '麥克風放在聆聽位置，與耳朵同高。': 'Put the microphone at the listening position, at ear height.',
    '這類麥克風的低頻不準確，建議改用 UMIK-1 之類的量測麥克風。': 'Microphones of this kind are not accurate in the bass. A measurement microphone such as the UMIK-1 is recommended.',
    'AirPlay 設備無法量測，請選擇其他播放設備。': 'AirPlay devices cannot be measured. Choose another output.',
    '上一步': 'Back', '下一步': 'Next', '停止': 'Stop',
    '播放測試音': 'Play Test Sound', '再測一次': 'Test Again',
    '測試音會從小聲開始，逐漸變大。請保持安靜。': 'The test sound starts quietly and gets louder. Please keep quiet.',
    '麥克風收到的音量': 'Microphone level', '左喇叭': 'Left speaker', '右喇叭': 'Right speaker',
    '正在聽房間的背景噪音…': 'Listening to the noise of the room…', '等待設備播放…': 'Waiting for the device to play…',
    '正在播放測試音…': 'Playing the test sound…', '計算中…': 'Calculating…',
    '音量足夠，可以量測。': 'Loud enough to measure.',
    '可以量測，但雜訊偏大。把擴大機調大聲一點再測一次，結果會更準。': 'You can measure, but there is some noise. Turn the amplifier up a little and test again for a better result.',
    '測試音不夠大聲。請把擴大機調大聲一點，或等安靜時再測一次。': 'The test sound is not loud enough. Turn the amplifier up a little, or test again when it is quieter.',
    '麥克風的輸入快要過大。請把麥克風的增益調低，再測一次。': 'The microphone input is close to its limit. Lower the gain of the microphone and test again.',
    '麥克風沒有收到測試音。請確認擴大機已開啟，並檢查輸出設備和麥克風是否選對。': 'The microphone did not pick up the test sound. Check that the amplifier is on and that the right output and microphone are chosen.',
    '沒有收到左喇叭的聲音。': 'Nothing was heard from the left speaker.', '沒有收到右喇叭的聲音。': 'Nothing was heard from the right speaker.',
    'Windows 可能會改變這支麥克風的聲音，請在 Windows 音效設定關閉它的「音訊增強功能」。': 'Windows may change the sound of this microphone. Turn off its audio enhancements in the Windows sound settings.',
    '開始量測': 'Start Measuring', '重新量測': 'Measure Again',
    '會先後播放左、右喇叭各 10 秒。量測時不要移動麥克風或調整音量。': 'The left and then the right speaker play for 10 seconds each. Do not move the microphone or change the volume meanwhile.',
    '如果是另一邊在響，代表左右接反了。': 'If the other side is playing, left and right are swapped.',
    '不支援量測': 'Not for measurements', '量測完成': 'Measurement finished', '已量測': 'Measured', '個位置': 'positions', '個位置 ': 'position',
    '麥克風往左、右、前或後移約 20 公分再量，多個位置會自動平均，結果更可靠。': 'Move the microphone about 20 cm to the left, right, front or back and measure again. The positions are averaged, which makes the result more reliable.',
    '再量一個位置': 'Measure Another Position', '儲存 WAV…': 'Save WAV…', '已儲存 WAV': 'WAV saved', '查看校正曲線': 'Show the Correction',
    '開啟麥克風權限設定': 'Open Microphone Privacy Settings',
    'Windows 不允許程式使用麥克風。請在隱私權設定開啟「麥克風存取權」和「讓傳統型應用程式存取您的麥克風」。': 'Windows does not let programs use the microphone. In the privacy settings, turn on "Microphone access" and "Let desktop apps access your microphone".',
    '麥克風正被其他程式使用，請關閉該程式後再試一次。': 'Another program is using the microphone. Close it and try again.',
    '找不到這支麥克風，請確認已接好。': 'This microphone cannot be found. Check that it is connected.',
    '無法使用這支麥克風。': 'This microphone cannot be used.',
    '麥克風沒有任何訊號，請確認沒有靜音。': 'The microphone gives no signal. Check that it is not muted.',
    '輸出設備無法播放測試音。': 'The output device cannot play the test sound.',
    '上一次量測還沒結束，請稍候再試。': 'The previous measurement has not ended yet. Try again in a moment.',
    '沒有收到完整的測試音，請再量一次。': 'The test sound was not picked up completely. Measure again.',
    '錄音或播放中斷過，請再量一次。': 'The recording or the playback was interrupted. Measure again.',
    '麥克風的輸入過大。請把麥克風的增益調低，並重新測試音量。': 'The microphone input was too loud. Lower the gain of the microphone and test the level again.',
    '雜訊太大。請等安靜時再量，或把擴大機調大聲後重新測試音量。': 'Too much noise. Measure again when it is quiet, or turn the amplifier up and test the level again.',
    '低頻雜訊偏大，結果可能不準。': 'Rather noisy in the bass, the result may be inaccurate.',
    '左右喇叭量到的聲音幾乎相同，請確認輸出不是單聲道。': 'Both sides sound almost identical. Check that the output is not mono.',
    '左右喇叭的極性可能相反，請檢查喇叭線的正負極。': 'The speakers may have opposite polarity. Check the + and − of the speaker cables.'
  };
  const ERRORS = {
    micDenied: 'Windows 不允許程式使用麥克風。請在隱私權設定開啟「麥克風存取權」和「讓傳統型應用程式存取您的麥克風」。',
    micBusy: '麥克風正被其他程式使用，請關閉該程式後再試一次。',
    micGone: '找不到這支麥克風，請確認已接好。',
    micFailed: '無法使用這支麥克風。',
    micSilent: '麥克風沒有任何訊號，請確認沒有靜音。',
    outputFailed: '輸出設備無法播放測試音。',
    busy: '上一次量測還沒結束，請稍候再試。',
    airplay: 'AirPlay 設備無法量測，請選擇其他播放設備。'
  };
  const PROBLEMS = {
    noSignal: '沒有收到完整的測試音，請再量一次。',
    interrupted: '錄音或播放中斷過，請再量一次。',
    micClipped: '麥克風的輸入過大。請把麥克風的增益調低，並重新測試音量。',
    silentLeft: '沒有收到左喇叭的聲音。',
    silentRight: '沒有收到右喇叭的聲音。',
    noise: '雜訊太大。請等安靜時再量，或把擴大機調大聲後重新測試音量。',
    noisy: '低頻雜訊偏大，結果可能不準。',
    sameSides: '左右喇叭量到的聲音幾乎相同，請確認輸出不是單聲道。',
    polarity: '左右喇叭的極性可能相反，請檢查喇叭線的正負極。'
  };
  const PHASES = { quiet: '正在聽房間的背景噪音…', waiting: '等待設備播放…', level: '正在播放測試音…', sweep: '正在播放測試音…', calculating: '計算中…' };
  const STEPS = ['麥克風', '音量', '量測', '完成'];
  const MIC_KEY = 'roo_room_measure_mic';
  const OUTPUT_KEY = 'roo_room_measure_output';

  const T = (s) => (document.documentElement.getAttribute('data-lang') === 'en' ? (EN[s] || s).trim() : s.trim());
  const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
  const errorCode = (err) => String((err && err.message) || err);

  let overlay = null;
  let opener = null;
  let step = 0;
  let mics = null; // null while loading
  let micId = null;
  let micPicked = false; // by the user
  let outputs = [];
  let outputId = null;
  let level = null; // result of the level test
  let sweep = null; // result of the last measurement
  let measured = []; // files of this session
  let running = false;
  let stopped = false; // the user pressed Stop
  let status = null;
  let error = null;
  let session = 0; // a closed wizard ignores what still arrives

  const mic = () => (mics || []).find((m) => m.id === micId);
  const output = () => outputs.find((o) => o.id === outputId);
  const button = (id, text, primary, disabled) =>
    `<button type="button" class="${primary ? 'rc-apply' : 'dsp-pill'}" data-rm="${id}"${disabled ? ' disabled' : ''}>${T(text)}</button>`;
  const note = (text, cls = '') => `<div class="rm-note ${cls}">${T(text)}</div>`;

  function errorView() {
    if (!error) return '';
    return note(ERRORS[error] || error, 'bad')
      + (error === 'micDenied' ? `<div class="rc-actions">${button('privacy', '開啟麥克風權限設定')}</div>` : '');
  }

  function micView() {
    const rows = (mics || []).map((m) => {
      const badge = { measurement: '量測用', poor: '不建議', virtual: '不建議' }[m.kind] || '';
      return `<button type="button" role="radio" class="rm-mic" data-rm="mic" data-id="${esc(m.id)}" aria-checked="${m.id === micId}">`
        + `<span class="rc-file-name" title="${esc(m.name)}">${esc(m.name)}</span>${badge ? `<span class="rm-badge ${m.kind}">${T(badge)}</span>` : ''}</button>`;
    }).join('');
    const cal = correction.calName();
    const devices = outputs.map((o) => {
      const type = !o.usable ? T(o.id.startsWith('hqp:') ? '不支援量測' : 'AirPlay 不支援') : (o.type || T('Windows 預設裝置'));
      return `<button type="button" role="radio" class="rm-mic" data-rm="output" data-id="${esc(o.id)}" aria-checked="${o.id === outputId}"${o.usable ? '' : ' disabled'}>`
        + `<span class="rc-file-name" title="${esc(o.name)}">${esc(o.name)}</span><span class="rm-badge">${esc(type)}</span></button>`;
    }).join('');
    return note('麥克風放在聆聽位置，與耳朵同高。')
      + (rows ? `<div class="rm-mics" role="radiogroup" aria-label="${T('麥克風')}">${rows}</div>` : '')
      + (mics && !mic() ? note('請接上量測麥克風，再按「重新整理」。', 'fair') : '')
      + (mic() && mic().kind === 'virtual' ? note('這是虛擬音源，收不到喇叭的聲音。', 'bad') : '')
      + (mic() && mic().kind === 'poor' ? note('這類麥克風的低頻不準確，建議改用 UMIK-1 之類的量測麥克風。', 'fair') : '')
      + `<div class="rc-actions">${button('refresh', '重新整理')}<button type="button" class="dsp-pill" data-rm="cal" title="${T('麥克風朝上時請用 90° 的檔案')}">${T('麥克風校正檔…')}</button>`
      + (cal ? `<span class="rc-cal"><span class="rc-file-name" title="${esc(cal)}">${esc(cal)}</span><button type="button" class="rc-remove" data-rm="cal-remove" title="${T('移除')}" aria-label="${T('移除')}">✕</button></span>` : '')
      + `</div><h4 class="rm-heading">${T('播放設備')}</h4>`
      + (devices ? `<div class="rm-mics" role="radiogroup" aria-label="${T('播放設備')}">${devices}</div>` : note('沒有可用的播放設備。', 'bad'));
  }

  const outputLine = (label) => `<div class="rm-output"><span>${T(label)}</span><strong>${esc(output().name)}</strong></div>`;

  function levelText(r) {
    if (!r.heardLeft && !r.heardRight) return ['麥克風沒有收到測試音。請確認擴大機已開啟，並檢查輸出設備和麥克風是否選對。', 'bad'];
    if (r.quality === 'good') return ['音量足夠，可以量測。', 'good'];
    if (r.loud) return ['麥克風的輸入快要過大。請把麥克風的增益調低，再測一次。', r.quality];
    if (!r.heardLeft) return ['沒有收到左喇叭的聲音。', 'bad'];
    if (!r.heardRight) return ['沒有收到右喇叭的聲音。', 'bad'];
    if (r.quality === 'fair') return ['可以量測，但雜訊偏大。把擴大機調大聲一點再測一次，結果會更準。', 'fair'];
    return ['測試音不夠大聲。請把擴大機調大聲一點，或等安靜時再測一次。', 'bad'];
  }

  // The parts that change many times a second are filled in by update().
  const meter = `<div class="rm-meter" role="meter" aria-valuemin="-80" aria-valuemax="0"><i></i></div>`;

  function levelView() {
    const result = !running && level;
    const [text, cls] = result ? levelText(level) : ['測試音會從小聲開始，逐漸變大。請保持安靜。', ''];
    return `${outputLine('播放設備')}<div class="rm-level"><div class="rm-light" aria-hidden="true">${['bad', 'fair', 'good'].map((c) => `<i data-light="${c}"></i>`).join('')}</div>`
      + `<div class="rm-level-main">${meter}<div class="rm-sides"><span data-side="left">${T('左喇叭')}</span><span data-side="right">${T('右喇叭')}</span></div></div></div>`
      + `<div class="rm-phase" aria-live="polite"></div>`
      + (running ? '' : note(text, cls))
      + (result && level.processed ? note('Windows 可能會改變這支麥克風的聲音，請在 Windows 音效設定關閉它的「音訊增強功能」。', 'fair') : '');
  }

  const problems = () => ((sweep && sweep.problems) || []).map((p) => note(PROBLEMS[p.code] || p.code, p.fatal ? 'bad' : 'fair')).join('');

  function sweepView() {
    return `${outputLine('播放設備')}<div class="rm-big"><span data-side="left">${T('左喇叭')}</span><span data-side="right">${T('右喇叭')}</span></div>`
      + `<div class="rm-progress"><i></i></div><div class="rm-phase" aria-live="polite"></div>`
      + (running ? note('如果是另一邊在響，代表左右接反了。') : (sweep ? problems() : note('會先後播放左、右喇叭各 10 秒。量測時不要移動麥克風或調整音量。')));
  }

  function doneView() {
    const count = measured.length === 1 ? '個位置 ' : '個位置';
    return `<div class="rm-done"><strong>${T('量測完成')}</strong><span>${T('已量測')} ${measured.length} ${T(count)}</span></div>${outputLine('校正會套用到')}${problems()}`
      + note('麥克風往左、右、前或後移約 20 公分再量，多個位置會自動平均，結果更可靠。')
      + `<div class="rc-actions">${button('another', '再量一個位置')}${button('save', '儲存 WAV…')}</div>`;
  }

  function footer() {
    if (running) return button('stop', '停止');
    const back = step > 0 && step < 3 ? button('back', '上一步') : '';
    if (step === 0) return button('next', '下一步', true, !mic() || !output() || !output().usable);
    if (step === 1) {
      const usable = level && level.step !== null && level.quality !== 'bad';
      const good = usable && level.quality === 'good';
      return back + button('level', level ? '再測一次' : '播放測試音', !good) + (usable ? button('next', '下一步', good) : '');
    }
    if (step === 2) return back + button('sweep', sweep ? '重新量測' : '開始量測', true);
    return button('show', '查看校正曲線', true);
  }

  function render() {
    if (!overlay) return;
    const focused = overlay.contains(document.activeElement) ? document.activeElement.dataset : null;
    const key = focused && focused.rm ? `[data-rm="${focused.rm}"]${focused.id ? `[data-id="${CSS.escape(focused.id)}"]` : ''}` : '';
    overlay.innerHTML = `<div class="modal-card room-correction rm-card" role="dialog" aria-modal="true" aria-label="${T('用麥克風量測')}" tabindex="-1">
      <div class="rm-head"><h3 class="rc-title">${T('用麥克風量測')}</h3><button type="button" class="rc-remove" data-rm="close" title="${T('關閉')}" aria-label="${T('關閉')}">✕</button></div>
      <ol class="rm-steps">${STEPS.map((s, i) => `<li class="${i === step ? 'active' : (i < step ? 'past' : '')}"${i === step ? ' aria-current="step"' : ''}>${i + 1}　${T(s)}</li>`).join('')}</ol>
      <div class="rm-body">${[micView, levelView, sweepView, doneView][step]()}${errorView()}</div>
      <div class="rm-foot">${footer()}</div></div>`;
    update();
    const again = (key && overlay.querySelector(`${key}:not(:disabled)`)) || overlay.querySelector('.rm-foot .rc-apply:not(:disabled), .rm-foot button:not(:disabled)') || overlay.firstElementChild;
    again.focus({ preventScroll: true });
  }

  function update() {
    if (!overlay) return;
    const s = running ? (status || { phase: 'quiet', micDb: -80, progress: 0 }) : null;
    const reading = s ? s : (step === 1 ? level : null);
    const bar = overlay.querySelector('.rm-meter');
    if (bar) {
      const db = s ? Math.max(-80, Math.min(0, s.micDb)) : -80;
      bar.setAttribute('aria-valuenow', Math.round(db));
      bar.setAttribute('aria-label', T('麥克風收到的音量'));
      bar.firstElementChild.style.width = `${(db + 80) / 0.8}%`;
    }
    const phase = overlay.querySelector('.rm-phase');
    if (phase && phase.textContent !== (s ? T(PHASES[s.phase] || '') : '')) phase.textContent = s ? T(PHASES[s.phase] || '') : '';
    const progress = overlay.querySelector('.rm-progress i');
    if (progress) progress.style.width = `${s && (s.phase === 'sweep' || s.phase === 'calculating') ? s.progress * 100 : 0}%`;
    overlay.querySelectorAll('[data-side]').forEach((el) => {
      const heard = reading && (el.dataset.side === 'left' ? reading.heardLeft : reading.heardRight);
      el.classList.toggle('active', !!(step === 2 ? s && s.side === el.dataset.side : heard));
    });
    let light = '';
    if (step === 1 && reading && (reading.heardLeft || reading.heardRight || !running)) {
      light = running ? (reading.snr >= 25 ? 'good' : (reading.snr >= 15 ? 'fair' : 'bad')) : levelText(level)[1];
    }
    overlay.querySelectorAll('[data-light]').forEach((el) => el.classList.toggle('active', el.dataset.light === light));
  }

  // One of the two jobs of the player. The music stops for it and stays ready to go on.
  async function run(job) {
    const id = session;
    running = true;
    stopped = false;
    error = null;
    status = null;
    render();
    try {
      const out = await beginRoomMeasure(outputId);
      if (id !== session || stopped) return null;
      return await job(out);
    } catch (err) {
      const code = errorCode(err);
      if (id === session && code !== 'cancelled') error = code;
      return null;
    } finally {
      endRoomMeasure();
      if (id === session) running = false;
      else if (!overlay) resumeAfterRoomMeasure();
    }
  }

  async function testLevel() {
    const id = session;
    level = null;
    const result = await run((out) => api.roomMeasureLevel(micId, out));
    if (id !== session) return;
    level = result;
    render();
  }

  async function measure() {
    const id = session;
    sweep = null;
    const result = await run((out) => api.roomMeasureSweep(micId, out, level.step, correction.fileStamp()));
    if (id !== session) return;
    sweep = result;
    if (result && result.path) {
      measured.push(result.path);
      correction.addMeasurement(result.path, { id: outputId, name: output().name });
      step = 3;
    }
    render();
  }

  async function loadMics() {
    const id = session;
    mics = null;
    let found = [];
    try {
      found = await api.roomMeasureMics();
    } catch (err) {
      error = errorCode(err);
    }
    if (id !== session) return;
    mics = found;
    if (!mic() || !micPicked) {
      const usual = localStorage.getItem(MIC_KEY);
      // Only what can be a real microphone at the listening position is chosen without asking.
      const best = mics.find((m) => m.id === usual && m.kind !== 'virtual') || mics.find((m) => m.kind === 'measurement')
        || mics.find((m) => m.kind === 'unknown');
      if (micId !== (best ? best.id : null)) level = null;
      micId = best ? best.id : null;
      micPicked = false;
    }
    render();
  }

  // The choice stays when the player bar changes its device.
  function loadOutputs() {
    outputs = roomMeasureTargets();
    if (output() && output().usable) return;
    const usable = (id) => outputs.find((o) => o.usable && o.id === id);
    const best = usable(localStorage.getItem(OUTPUT_KEY)) || usable(state.activeAudioZone) || usable('local') || outputs.find((o) => o.usable);
    setOutput(best ? best.id : null);
  }

  // Another device can be much louder, so that nothing found with the last one counts.
  function setOutput(id) {
    if (outputId === id) return;
    outputId = id;
    level = null;
    sweep = null;
    measured = [];
  }

  async function refresh() {
    const id = session;
    await Promise.all([loadMics(), refreshAudioDevices()]);
    if (id !== session || step !== 0) return;
    loadOutputs();
    render();
  }

  const go = (to) => {
    step = to;
    error = null;
    render();
  };

  const ACTIONS = {
    close,
    stop: () => { stopped = true; return api.roomMeasureCancel(); },
    refresh,
    mic: (btn) => {
      if (micId !== btn.dataset.id) level = null;
      micId = btn.dataset.id;
      micPicked = true;
      render();
    },
    output: (btn) => {
      setOutput(btn.dataset.id);
      localStorage.setItem(OUTPUT_KEY, outputId);
      render();
    },
    cal: async () => { await correction.pickCal(); render(); },
    'cal-remove': async () => { await correction.removeCal(); render(); },
    next: () => {
      if (step === 0) localStorage.setItem(MIC_KEY, micId);
      if (step === 1) sweep = null;
      go(step + 1);
    },
    back: () => go(step - 1),
    level: testLevel,
    sweep: measure,
    another: () => { sweep = null; go(2); },
    save: async () => {
      if (await api.roomMeasureExport(measured[measured.length - 1])) showToast(T('已儲存 WAV'));
    },
    show: () => {
      close();
      correction.show();
    },
    privacy: () => api.openExternal('ms-settings:privacy-microphone')
  };

  async function open() {
    if (overlay) return;
    opener = document.activeElement;
    session += 1;
    step = 0;
    mics = null;
    micPicked = false;
    level = null;
    sweep = null;
    measured = [];
    error = null;
    running = false;
    outputId = null;
    loadOutputs();
    overlay = document.createElement('div');
    overlay.className = 'modal-overlay rm-overlay';
    overlay.setAttribute('data-i18n-skip', '');
    document.body.appendChild(overlay);
    render();
    await loadMics();
  }

  function close() {
    if (!overlay) return;
    const busy = running;
    if (busy) api.roomMeasureCancel();
    session += 1;
    running = false;
    overlay.remove();
    overlay = null;
    // Otherwise the music goes on when the test sound has ended, see run().
    if (!busy) resumeAfterRoomMeasure();
    if (opener && opener.isConnected) opener.focus({ preventScroll: true });
  }

  document.addEventListener('click', async (e) => {
    const btn = overlay && e.target.closest && e.target.closest('[data-rm]');
    if (!btn || !overlay.contains(btn)) return;
    try {
      await ACTIONS[btn.dataset.rm](btn);
    } catch (err) {
      showToast(errorCode(err));
    }
  });

  // The wizard keeps the keyboard, so that no shortcut of the player starts music behind it.
  document.addEventListener('keydown', (e) => {
    if (!overlay) return;
    e.stopPropagation();
    if (e.key === 'Escape') {
      close();
    } else if (e.key === 'Tab') {
      const all = [...overlay.querySelectorAll('button:not(:disabled)')];
      const at = all.indexOf(document.activeElement);
      const next = all[(at + (e.shiftKey ? -1 : 1) + all.length) % all.length];
      e.preventDefault();
      if (next) next.focus();
    }
  }, true);

  api.onRoomMeasureStatus((s) => {
    if (!running) return;
    status = s;
    update();
  });
  new MutationObserver(render).observe(document.documentElement, { attributes: true, attributeFilter: ['data-lang'] });

  window.RoomMeasure = { open };
})();
