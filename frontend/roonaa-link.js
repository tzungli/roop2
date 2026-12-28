/* 訊號路徑裡的 rooNAA：DAC 實際收到的格式、網路與緩衝狀態。只在訊號路徑開著時更新。 */
(function () {
  'use strict';

  const DLNA_ID = 'uuid:726f6f4e-4100-5000-8000-';
  const LAST_UPSAMPLING = [0, 6, 3]; // 到這一版為止，來源是 rooPlayer 時也可能升頻
  const DIRECT = 'rooNAA 直接輸出，不做任何處理';
  const OUTDATED = '這一版 rooNAA 仍會自行升頻，請更新 rooNAA';
  const VOLUME = '音量由 rooNAA 調整，100% 時才直接輸出'; // 只有 DLNA；Roo Bridge 的音量在 rooPlayer 調整
  const LENGTHS = [100, 200, 300, 500, 800, 1000, 1500, 2000];
  const WEAK_DBM = -70;

  const links = new Map();
  let timer = null;

  const el = (id) => document.getElementById(id);

  function setText(id, text) {
    const node = el(id);
    // 英文介面會把內容換成譯文，所以和上次的原文比較
    if (!node || node._source === text) return;
    node._source = text;
    node.textContent = text;
    node.hidden = !text;
  }

  function isNewer(version, than) {
    const parts = String(version || '').split('.').map(Number);
    if (parts.length < 3 || parts.some(Number.isNaN)) return false;
    const at = parts.findIndex((n, i) => n !== (than[i] || 0));
    return at >= 0 && parts[at] > (than[at] || 0);
  }

  function activeDevice() {
    const active = state.activeDlnaDevice;
    if (!active || active.id !== state.activeAudioZone) return null;
    return (state.availableDevices || []).find((d) => d && d.id === active.id) || active;
  }

  function deviceFormat(quality) {
    const { format, rate, dop } = quality.device;
    if (!format || !rate) return { text: '', dsd: false };
    const dsdBits = /^DSD_U(\d+)/.exec(format);
    if (dop) return { text: `${dsdRateName(rate * 16)} DoP`, dsd: true };
    if (dsdBits) return { text: `${dsdRateName(rate * Number(dsdBits[1]))} Native`, dsd: true };
    const bits = (/^S(\d+)/.exec(format) || [])[1];
    return { text: `PCM ${formatKhz(rate)}${bits ? ` ${bits}bit` : ''}`, dsd: false };
  }

  function network(link) {
    const speed = link.speed ? `${Math.round(link.speed)} Mbit/s` : '';
    const signal = Number.isFinite(link.signal) ? `${link.signal} dBm` : '';
    return [signal, speed].filter(Boolean).join(' · ') || '—';
  }

  function setNetwork(name, link) {
    el(`roonaa${name}Row`).hidden = !link;
    if (!link) return;
    setText(`roonaa${name}`, network(link));
    el(`roonaa${name}`).classList.toggle('is-weak', Number.isFinite(link.signal) && link.signal < WEAK_DBM);
  }

  function setBuffer(buffer) {
    el('roonaaLengthRow').hidden = !buffer;
    el('roonaaAutoRow').hidden = !buffer;
    if (!buffer) return;
    const select = el('roonaaLength');
    if (document.activeElement !== select) {
      const lengths = LENGTHS.includes(buffer.set) ? LENGTHS : [...LENGTHS, buffer.set].sort((a, b) => a - b);
      if (select.dataset.lengths !== lengths.join()) {
        select.dataset.lengths = lengths.join();
        select.replaceChildren(...lengths.map((ms) => new Option(`${ms} ms`, ms)));
      }
      select.value = buffer.set;
    }
    el('roonaaAuto').checked = !!buffer.auto;
    setText('roonaaGrown', buffer.now > buffer.set ? `已自動加長到 ${buffer.now} ms` : '');
  }

  function render() {
    const dev = activeDevice();
    const bridge = !!dev && !!dev.bridge;
    const dlna = !!dev && String(dev.id).startsWith(DLNA_ID);
    const quality = bridge ? links.get(dev.id) : null;
    const show = dlna || !!quality;
    el('timelineStepDac').hidden = !show;
    el('timelineOutputLine').hidden = !show;
    if (!show) return;

    el('roonaaStatus').hidden = !quality;
    if (!quality) {
      setText('timelineDacDesc', '');
      const full = state.lineOut || state.volume >= 0.995;
      const direct = full ? DIRECT : VOLUME;
      setText('timelineDacNote', isNewer(dev.modelNumber, LAST_UPSAMPLING) ? direct : '舊版 rooNAA 可能自行升頻，請更新 rooNAA');
      return;
    }

    const { source, device } = quality;
    const format = deviceFormat(quality);
    setText('timelineDacDesc', format.text && device.exact ? `${format.text}（原樣輸出）` : format.text);
    const upsampled = !quality.outputOnly && !source.dsd && !!format.text && (format.dsd || device.rate !== source.rate);
    setText('timelineDacNote', quality.outputOnly ? DIRECT : upsampled ? OUTDATED : '');

    setNetwork('Computer', quality.computer);
    setNetwork('Receiver', quality.receiver);
    if (quality.receiver) setText('roonaaReceiverLabel', quality.receiver.wifi ? 'rooNAA Wi-Fi' : 'rooNAA 有線網路');
    setText('roonaaLevel', `${Math.min(quality.level, quality.wanted)} / ${quality.wanted} ms`);
    setText('roonaaDropouts', String(quality.dropouts));
    el('roonaaDropouts').classList.toggle('is-weak', quality.dropouts > 0);
    setText('roonaaResends', String(quality.resends));
    setBuffer(quality.buffer);
  }

  function change(values) {
    const dev = activeDevice();
    if (!dev || !dev.bridge) return;
    window.electronAPI.slimSetBuffer(dev.id, values).catch((e) => showToast(`無法變更緩衝：${e}`));
  }

  function setOpen(open) {
    clearInterval(timer);
    timer = open ? setInterval(render, 1000) : null;
    if (open) render();
  }

  function init() {
    if (!window.electronAPI || !window.electronAPI.onSlimLink) return;
    window.electronAPI.onSlimLink(({ deviceId, quality }) => {
      if (quality) links.set(deviceId, quality);
      else links.delete(deviceId);
      if (timer) render();
    });
    el('roonaaLength').addEventListener('change', (e) => {
      change({ ms: Number(e.target.value) });
      e.target.blur();
    });
    el('roonaaAuto').addEventListener('change', (e) => change({ auto: e.target.checked }));
  }

  window.RooNaaLink = { setOpen };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
