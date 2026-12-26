/* 設定的「執行記錄」分頁，以及 System Output 播放器的狀況記錄。寫入檔案由 src-tauri/src/app_log.rs 負責。 */
(function () {
  'use strict';

  const MAX_ROWS = 1000;
  const LINE = /^(\d{4}-\d\d-\d\d) (\d\d:\d\d:\d\d)\.\d+ (\w+) +\[([^\]]*)\] ?(.*)$/;
  const note = (level, ...parts) => { if (window.rooLog) window.rooLog(level, ...parts); };

  // ---------------- System Output（共享模式）的播放狀況 ----------------
  function watchSharedPlayer() {
    const audio = document.getElementById('nativeAudio');
    if (!audio) return;
    const at = () => `${audio.currentTime.toFixed(1)} s`;
    audio.addEventListener('error', () => {
      if (!audio.getAttribute('src') || !audio.error) return;
      note('error', `System Output: playback error ${audio.error.code} at ${at()}: ${audio.error.message}`);
    });
    // 播放中資料來不及送到，會聽到中斷
    audio.addEventListener('waiting', () => {
      if (!audio.seeking && audio.currentTime > 0.5 && !audio.ended) note('warn', `System Output: ran out of audio at ${at()}`);
    });
    audio.addEventListener('playing', () => note('info', `System Output: playing from ${at()}`));
    if (audio.setSinkId && navigator.mediaDevices) {
      navigator.mediaDevices.addEventListener('devicechange', () => note('info', 'Windows audio devices changed'));
    }
  }

  // ---------------- 目前設定，放在匯出檔的開頭 ----------------
  function currentState() {
    const lines = [];
    const add = (name, get) => {
      try {
        const value = get();
        if (value !== undefined && value !== null) lines.push(`${name}: ${typeof value === 'string' ? value : JSON.stringify(value)}`);
      } catch (e) {
        lines.push(`${name}: (${e && e.message})`);
      }
    };
    const track = () => state.queue[state.currentTrackIndex];
    const device = (d) => ({ id: d.id, name: d.name, model: d.model, ip: d.ip, protocol: d.protocol, maxSampleRate: d.maxSampleRate });
    add('Output', () => state.activeAudioZone);
    add('Network device', () => state.activeDlnaDevice && device(state.activeDlnaDevice));
    add('Exclusive output', () => state.exclusive);
    add('Playing', () => state.isPlaying);
    add('Track', () => {
      const t = track();
      return t && { file: t.filePath, format: t.formatName, sampleRate: t.sampleRate, bitDepth: t.bitDepth };
    });
    add('rooDSP', () => buildDspOptions(track()));
    add('Network devices', () => (state.availableDevices || []).map(device));
    add('ASIO devices', () => (state.asioDevices || []).map((d) => d.name));
    return lines;
  }

  // ---------------- 分頁 ----------------
  let problemsOnly = false;
  let request = 0;

  function row(line) {
    const el = document.createElement('div');
    el.className = 'app-log-row';
    const m = LINE.exec(line);
    if (!m) {
      el.textContent = line;
      return el;
    }
    const [, day, time, level, source, text] = m;
    if (level === 'ERROR') el.classList.add('is-error');
    else if (level === 'WARN') el.classList.add('is-warning');
    const when = document.createElement('span');
    when.className = 'app-log-time';
    when.textContent = `${day.slice(5)} ${time}`;
    const what = document.createElement('span');
    what.className = 'app-log-text';
    what.textContent = text;
    what.title = source;
    el.append(when, what);
    return el;
  }

  async function refresh() {
    const list = document.getElementById('appLogList');
    const empty = document.getElementById('appLogEmpty');
    if (!list || !window.electronAPI.readAppLog) return;
    const mine = ++request;
    let lines;
    try {
      lines = (await window.electronAPI.readAppLog(problemsOnly, MAX_ROWS)) || [];
    } catch (e) {
      lines = [];
    }
    if (mine !== request) return;
    list.replaceChildren(...lines.reverse().map(row));
    list.scrollTop = 0;
    list.style.display = lines.length ? '' : 'none';
    empty.style.display = lines.length ? 'none' : '';
    empty.textContent = problemsOnly ? '沒有錯誤或警告' : '沒有記錄';
  }

  async function exportLog() {
    const d = new Date();
    const two = (n) => String(n).padStart(2, '0');
    const stamp = `${d.getFullYear()}${two(d.getMonth() + 1)}${two(d.getDate())}-${two(d.getHours())}${two(d.getMinutes())}`;
    try {
      const saved = await window.electronAPI.exportAppLog(`rooPlayer-log-${stamp}.txt`, currentState());
      if (saved) showToast('已匯出執行記錄');
    } catch (e) {
      showToast(`❌ 匯出失敗：${(e && e.message) || e}`);
    }
  }

  function init() {
    watchSharedPlayer();
    const filters = document.querySelectorAll('[data-app-log-filter]');
    filters.forEach((btn) => btn.addEventListener('click', () => {
      problemsOnly = btn.dataset.appLogFilter === 'problems';
      filters.forEach((b) => {
        b.classList.toggle('active', b === btn);
        b.setAttribute('aria-pressed', b === btn ? 'true' : 'false');
      });
      refresh();
    }));
    const on = (id, run) => { const el = document.getElementById(id); if (el) el.addEventListener('click', run); };
    on('btnAppLogRefresh', refresh);
    on('btnAppLogFolder', () => window.electronAPI.openAppLogFolder().catch((e) => showToast(`❌ ${(e && e.message) || e}`)));
    on('btnAppLogExport', exportLog);
  }

  window.RooAppLog = { refresh, currentState };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
