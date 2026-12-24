/* MusicBrainz 專輯辨識：設定列的進度與暫停、待確認與更正視窗、同一作品的其他錄音。 */
(function () {
  'use strict';

  const PAUSED_KEY = 'rooplayer_identify_paused';
  const WORKS_SHOWN = 6;
  const api = () => window.electronAPI || {};
  const el = (id) => document.getElementById(id);

  let status = { running: false, waiting: false, remaining: 0, matched: 0, review: 0, none: 0 };
  let queue = [];
  let position = 0;
  let busy = false;
  let worksSeq = 0;

  function isPaused() {
    try { return localStorage.getItem(PAUSED_KEY) === '1'; } catch (_) { return false; }
  }

  function setPaused(paused) {
    try { localStorage.setItem(PAUSED_KEY, paused ? '1' : '0'); } catch (_) {}
  }

  function start() {
    if (isPaused() || !getCreditsAutoScanPref() || !api().startIdentifyNative) return;
    api().startIdentifyNative().catch(() => {});
  }

  function stop() {
    if (api().stopIdentifyNative) api().stopIdentifyNative().catch(() => {});
  }

  // ---------- 設定列 ----------
  function renderStatus() {
    const text = el('identifyProgressText');
    const pause = el('btnIdentifyPause');
    const review = el('btnIdentifyReview');
    if (!text || !pause || !review) return;
    const parts = [`已辨識 ${status.matched} 張`, `找不到 ${status.none} 張`];
    if (status.running) parts.push(`剩餘 ${status.remaining} 張`);
    if (status.running && status.waiting) parts.push('資料庫忙碌中');
    text.textContent = parts.join('・');
    text.style.display = status.running || status.matched || status.none || status.review ? 'block' : 'none';
    const allowed = getCreditsAutoScanPref();
    pause.textContent = isPaused() ? '繼續' : '暫停';
    pause.style.display = allowed && (status.running || isPaused()) ? '' : 'none';
    review.textContent = `待確認 ${status.review} 張`;
    review.style.display = status.review > 0 ? '' : 'none';
  }

  async function refreshStatus() {
    if (!api().getIdentifyStatusNative) return;
    const next = await api().getIdentifyStatusNative().catch(() => null);
    if (next) status = next;
    renderStatus();
  }

  // ---------- 確認與更正視窗 ----------
  const current = () => queue[position] || null;

  function closeModal() {
    el('identifyModal').style.display = 'none';
    queue = [];
    refreshStatus();
  }

  function setBusy(on) {
    busy = on;
    el('identifyModal').querySelectorAll('button:not(#btnCloseIdentify), input').forEach((b) => { b.disabled = on; });
  }

  function candidateRow(candidate, item) {
    const row = document.createElement('div');
    row.className = 'identify-candidate';
    const chosen = item.status === 'matched' && item.releaseId === candidate.releaseId;
    if (chosen) row.classList.add('is-current');
    const facts = [candidate.date, candidate.country, candidate.label].filter(Boolean).join('・');
    row.innerHTML = `
      <div class="identify-candidate-main" data-i18n-skip>
        <div class="identify-candidate-title">${escapeXml(candidate.title)}</div>
        <div class="identify-candidate-sub">${escapeXml(candidate.artist)}</div>
        ${facts ? `<div class="identify-candidate-sub">${escapeXml(facts)}</div>` : ''}
      </div>
      <div class="identify-candidate-fit"><span>${candidate.trackCount ? `${candidate.trackCount} 首` : ''}</span><span>${candidate.fit ? `相符 ${candidate.fit}%` : ''}</span></div>`;
    const open = document.createElement('button');
    open.type = 'button';
    open.className = 'btn btn-secondary btn-compact';
    open.textContent = '查看';
    open.addEventListener('click', () => {
      const url = `https://musicbrainz.org/release/${encodeURIComponent(candidate.releaseId)}`;
      if (api().openExternal) api().openExternal(url);
      else window.open(url, '_blank', 'noopener');
    });
    const choose = document.createElement('button');
    choose.type = 'button';
    choose.className = 'btn btn-primary btn-compact';
    choose.textContent = chosen ? '目前使用' : '就是這張';
    choose.addEventListener('click', () => submit(candidate.releaseId));
    row.append(open, choose);
    return row;
  }

  function renderModal() {
    const item = current();
    if (!item) {
      closeModal();
      return;
    }
    const cover = el('identifyCover');
    cover.src = formatCoverSrc(item.localCover, 256) || createSvgCover(item.localTitle, item.localArtist, '#27272a', '#09090b');
    el('identifyLocalTitle').textContent = item.localTitle;
    el('identifyLocalArtist').textContent = item.localArtist;
    el('identifyLocalCount').textContent = `${item.localTrackCount} 首`;
    el('identifyPosition').textContent = queue.length > 1 ? `${position + 1} / ${queue.length}` : '';
    el('btnIdentifySkip').style.display = queue.length > 1 ? '' : 'none';
    el('identifyReleaseInput').value = '';
    const list = el('identifyCandidates');
    list.innerHTML = '';
    const candidates = item.candidates.slice();
    if (item.status === 'matched' && !candidates.some((c) => c.releaseId === item.releaseId)) {
      candidates.unshift({ releaseId: item.releaseId, title: item.title, artist: item.artist, date: item.date, country: '', label: '', trackCount: 0, fit: 0 });
    }
    candidates.forEach((c) => list.appendChild(candidateRow(c, item)));
    if (!candidates.length) {
      const empty = document.createElement('div');
      empty.className = 'empty-hint';
      empty.textContent = '尚無候選版本';
      list.appendChild(empty);
    }
  }

  function next() {
    position += 1;
    renderModal();
  }

  const ERRORS = {
    INVALID_RELEASE: '請貼上 MusicBrainz 發行版本（release）的網址',
    DOES_NOT_FIT: '這個版本的曲目和這張專輯對不起來',
    BUSY: 'MusicBrainz 忙碌中，請稍後再試',
    ALBUM_NOT_FOUND: '音樂庫中找不到這張專輯',
  };

  async function submit(release) {
    const item = current();
    if (busy || !item) return;
    setBusy(true);
    try {
      if (release === null) await api().rejectIdentifyNative(item.albumKey);
      else await api().chooseIdentifyNative(item.albumKey, release);
      setBusy(false);
      next();
    } catch (err) {
      setBusy(false);
      showToast(ERRORS[String((err && err.message) || err)] || '無法儲存，請稍後再試');
    }
  }

  function openWith(items) {
    queue = items;
    position = 0;
    el('identifyModal').style.display = 'flex';
    renderModal();
  }

  async function openReview() {
    const items = await api().getIdentifyReviewNative().catch(() => []);
    if (items.length) openWith(items);
    else refreshStatus();
  }

  async function openForAlbum(album) {
    const item = await api().getIdentifyAlbumNative(canonicalAlbumKeyForJs(album)).catch(() => null);
    if (item) openWith([item]);
    else showToast(ERRORS.ALBUM_NOT_FOUND);
  }

  // ---------- 專輯頁：同一作品的其他錄音 ----------
  function recordingRow(recording) {
    const album = resolveLibraryOrVirtualAlbum(recording);
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'work-recording-row';
    const cover = formatCoverSrc(recording.coverPath, 128) || createSvgCover(recording.albumTitle, recording.albumArtist, '#27272a', '#09090b');
    const who = recording.performers.length ? recording.performers.join('、') : recording.albumArtist;
    row.innerHTML = `
      <img src="${escapeXml(cover)}" alt="" loading="lazy">
      <span class="work-recording-main" data-i18n-skip>
        <span class="work-recording-who">${escapeXml(who)}</span>
        <span class="work-recording-album">${escapeXml(recording.albumTitle)}</span>
      </span>
      <span class="work-recording-year">${recording.year || ''}</span>`;
    if (album) row.addEventListener('click', () => openAlbumDetail(album));
    else row.disabled = true;
    return row;
  }

  function renderWorks(works, all) {
    const list = el('albumWorksList');
    list.innerHTML = '';
    (all ? works : works.slice(0, WORKS_SHOWN)).forEach((work) => {
      const group = document.createElement('div');
      group.className = 'work-group';
      const head = document.createElement('div');
      head.className = 'work-group-title';
      head.setAttribute('data-i18n-skip', '');
      head.textContent = work.composer ? `${work.composer}：${work.title}` : work.title;
      const rows = document.createElement('div');
      rows.className = 'work-recordings';
      work.recordings.forEach((r) => rows.appendChild(recordingRow(r)));
      group.append(head, rows);
      list.appendChild(group);
    });
    const more = el('btnAlbumWorksAll');
    more.style.display = !all && works.length > WORKS_SHOWN ? '' : 'none';
    more.onclick = () => renderWorks(works, true);
  }

  async function renderAlbumWorks(album) {
    const section = el('albumWorksSection');
    const correct = el('btnIdentifyCorrect');
    const seq = ++worksSeq;
    if (correct) correct.style.display = album.isTidal ? 'none' : '';
    if (!section || !api().getOtherRecordingsNative) return;
    const works = album.isTidal ? [] : await api().getOtherRecordingsNative(canonicalAlbumKeyForJs(album)).catch(() => []);
    if (seq !== worksSeq || state.activeAlbumDetail !== album) return;
    section.style.display = works.length ? '' : 'none';
    renderWorks(works, false);
  }

  function init() {
    if (!el('identifyModal') || !api().getIdentifyStatusNative) return;
    el('btnIdentifyPause').addEventListener('click', () => {
      setPaused(!isPaused());
      if (isPaused()) stop();
      else start();
      renderStatus();
    });
    el('btnIdentifyReview').addEventListener('click', openReview);
    el('btnIdentifyCorrect').addEventListener('click', () => state.activeAlbumDetail && openForAlbum(state.activeAlbumDetail));
    el('btnCloseIdentify').addEventListener('click', closeModal);
    el('btnIdentifyNone').addEventListener('click', () => submit(null));
    el('btnIdentifySkip').addEventListener('click', () => { if (!busy) next(); });
    el('btnIdentifyUse').addEventListener('click', () => submit(el('identifyReleaseInput').value));
    el('identifyReleaseInput').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') submit(e.target.value);
    });
    el('identifyModal').addEventListener('click', (e) => { if (e.target === e.currentTarget) closeModal(); });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && el('identifyModal').style.display !== 'none') closeModal();
    });
    api().onIdentifyProgress((payload) => {
      if (!payload) return;
      status = payload;
      renderStatus();
    });
    refreshStatus();
  }

  window.RooIdentify = { start, stop, renderStatus, renderAlbumWorks };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
