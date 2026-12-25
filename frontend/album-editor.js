/* 編輯專輯：封面、專輯資料、曲目、製作人員，以及從線上版本整張帶入。只寫入本機資料庫。
   音樂庫裡的 TIDAL 專輯也一樣，改過的欄位優先於 TIDAL 傳來的資料。 */
(function () {
  'use strict';

  const api = () => window.electronAPI || {};
  const el = (id) => document.getElementById(id);
  const text = (v) => String(v == null ? '' : v).trim();
  const norm = (v) => text(v).replace(/\s+/g, ' ').toLowerCase();

  const SOURCES = { musicbrainz: 'MusicBrainz', itunes: 'iTunes', tidal: 'TIDAL', discogs: 'Discogs' };
  // Discogs 的使用條款要求資料旁要有這段文字並連回該頁
  const sourceTag = (r) => (r.source === 'discogs'
    ? `<a class="album-edit-credit-link" href="${escapeXml(r.url)}" data-link data-i18n-skip>Data provided by Discogs</a>`
    : `<span data-i18n-skip>${SOURCES[r.source]}</span>`);
  function openLink(e) {
    const link = e.target.closest('[data-link]');
    if (!link) return false;
    e.preventDefault();
    api().openExternal(link.href);
    return true;
  }
  const LEVELS = { good: '相符', maybe: '可能相符', weak: '差異較大' };
  const FIELDS = {
    title: 'albumEditTitleInput', artist: 'albumEditArtistInput', year: 'albumEditYearInput', genre: 'albumEditGenreInput',
    label: 'albumEditLabelInput', catalogNumber: 'albumEditCatalogInput', barcode: 'albumEditBarcodeInput',
  };
  const PARTS = [
    ['cover', '封面'], ['album', '專輯資料'], ['titles', '曲名'], ['numbers', '曲序'], ['artists', '演出者'], ['credits', '製作人員'],
  ];
  // 畫面上的身分 → 資料庫的角色；指揮、樂團、合唱團、獨奏者都存成 musician
  const GROUPS = {
    composer: ['作曲', 'composer'], lyricist: ['作詞', 'lyricist'], arranger: ['編曲', 'arranger'], producer: ['製作人', 'producer'],
    conductor: ['指揮', 'musician', 'Conductor'], orchestra: ['樂團', 'musician', '樂團'], choir: ['合唱團', 'musician', '合唱團'],
    soloist: ['獨奏者', 'musician', 'Soloist'], musician: ['樂手', 'musician', ''], artist: ['歌手', 'artist', ''], engineer: ['工程', 'engineer', ''],
  };
  // 只是重複角色名稱、不必當成說明顯示的原始文字
  const PLAIN_DETAIL = /^(associated )?performer$|^(musician|composer|lyricist|arranger|producer|engineer|artist|album ?artist|soloists?|conductor|orchestra|performing orchestra|choir|music|lyrics|writer|獨奏者?|指揮|樂團|合唱團)$/i;

  let s = null;        // 目前開啟的專輯；關閉時為 null
  let session = 0;     // 每次開啟都不同，用來丟掉過期的回應
  let bound = false;

  const isLocalTrack = (t) => t && t.id && !t.isTidal && !String(t.filePath || t.path || '').toLowerCase().startsWith('tidal://');
  const discOf = (t) => Number(t.discNumber || t.diskNumber) || 0;
  const clean = (v) => (v && !isUnknownArtist(v) ? text(v) : '');
  const copy = (v) => JSON.parse(JSON.stringify(v));
  const mainRole = (group) => GROUPS[group][1];

  function status(msg = '', isError = true) {
    const node = el('albumEditStatusText');
    if (!node) return;
    node.textContent = msg;
    node.classList.toggle('is-error', !!msg && isError);
  }

  // ---------- 製作人員：資料庫的列 ⇄ 畫面的列 ----------
  // 畫面的一列是「一個人的一種身分」，tracks 是他參與的曲目；'' 代表整張專輯
  function detailOf(group, raw) {
    const value = text(raw).replace(/\s+/g, ' ');
    if (!value || PLAIN_DETAIL.test(value)) return '';
    if (group === 'soloist') return text(value.replace(/\b(soloists?|solo)\b|獨[奏唱]者?/gi, '').replace(/^[\s(,:-]+|[\s),:-]+$/g, ''));
    if (['conductor', 'orchestra', 'choir'].includes(group)) return '';
    const inner = /^(?:instrument|vocal) \((.+)\)$/i.exec(value);
    return inner ? inner[1] : value;
  }

  function rawOf(row) {
    if (row.raw !== undefined) return row.raw;
    const detail = text(row.detail);
    if (row.group === 'soloist') {
      if (!detail) return 'Soloist';
      if (!/[\u4e00-\u9fff]/.test(detail)) return `${detail} soloist`;
      return `${detail}${/[音聲]$/.test(detail) ? '獨唱' : '獨奏'}`;
    }
    if (['conductor', 'orchestra', 'choir'].includes(row.group)) return GROUPS[row.group][2];
    return detail;
  }

  function toRows(credits) {
    const rows = new Map();
    for (const c of credits) {
      const name = text(c.name);
      if (!name || !c.role) continue;
      const role = Object.values(GROUPS).some((g) => g[1] === c.role) ? c.role : 'musician';
      const group = role === 'musician' ? getCreditGroup('musician', c.roleRaw, name) : role;
      const detail = detailOf(group, c.roleRaw);
      const key = [group, norm(name), norm(detail)].join('|');
      const row = rows.get(key) || { group, name, detail, raw: text(c.roleRaw), tracks: [] };
      if (!row.tracks.includes(c.track)) row.tracks.push(c.track);
      rows.set(key, row);
    }
    // 不同來源都提到同一人時，沒有說明的那一列已包含在有說明的列裡
    const all = [...rows.values()];
    const kept = all.filter((row) => row.detail || !all.some((o) => o !== row && o.detail && o.group === row.group
      && norm(o.name) === norm(row.name) && row.tracks.every((t) => o.tracks.includes(t))));
    const order = Object.keys(GROUPS);
    return kept.sort((a, b) => order.indexOf(a.group) - order.indexOf(b.group));
  }

  const rowKey = (row) => [row.group, norm(row.name), norm(row.detail), [...row.tracks].sort().join(',')].join('|');
  const usable = (rows) => rows.filter((r) => text(r.name));

  function changedRoles() {
    if (!s.creditsLoaded) return [];
    const byRole = (rows, role) => usable(rows).filter((r) => mainRole(r.group) === role).map(rowKey).sort().join('\n');
    return [...new Set(Object.values(GROUPS).map((g) => g[1]))].filter((role) => byRole(s.credits, role) !== byRole(s.orig.credits, role));
  }

  // ---------- 目前的內容與原本的差異 ----------
  const albumChanged = (key) => text(s.album[key]) !== text(s.orig.album[key]);
  const trackChanged = (t, key) => text(t[key]) !== text(s.orig.tracks[t.at][key]);
  const coverChanged = () => !!(s.cover.filePath || s.cover.dataUrl || s.cover.url || s.cover.clear);

  function changeSummary() {
    const parts = [];
    if (coverChanged()) parts.push('封面');
    const fields = Object.keys(FIELDS).filter(albumChanged).length;
    if (fields) parts.push(`專輯資料 ${fields} 項`);
    const tracks = s.tracks.filter((t) => ['title', 'artist', 'number', 'disc'].some((k) => trackChanged(t, k))).length;
    if (tracks) parts.push(`曲目 ${tracks} 首`);
    if (changedRoles().length) parts.push('製作人員');
    const heard = window.albumSound.count();
    if (heard) parts.push(`聲音辨識 ${heard} 首`);
    return parts;
  }

  function refreshSummary() {
    if (!s) return;
    const parts = changeSummary();
    status('');
    if (parts.length) el('albumEditStatusText').innerHTML = `<span>將變更</span>${parts.map((p) => `<span>${p}</span>`).join('')}`;
    el('btnAlbumEditSave').disabled = !parts.length || s.saving;
  }

  // ---------- 封面與專輯欄位 ----------
  function renderCover() {
    const img = el('albumEditCoverPreview');
    const fallback = createSvgCover(s.album.title || 'Album', s.album.artist || 'Artist', '#27272a', '#18181b');
    const { filePath, dataUrl, url, clear } = s.cover;
    img.onerror = () => { img.onerror = null; img.src = fallback; if (url) coverFailed(url); };
    img.src = clear ? fallback : (dataUrl || url || formatCoverSrc(filePath || s.source.cover) || fallback);
    el('albumEditCoverDropzone').classList.toggle('is-changed', coverChanged());
    if (document.activeElement !== el('albumEditCoverUrl')) el('albumEditCoverUrl').value = url || '';
  }

  function setCover(next) {
    s.cover = next;
    renderCover();
    refreshSummary();
    compareCovers(true);
  }

  /** 這個網址沒有圖片：線上版本的封面退回原本的，還原時換下一張。 */
  function coverFailed(url) {
    if (!s || s.cover.url !== url) return;
    if (s.release && s.release.coverUrl === url) {
      s.release.coverUrl = '';
      s.parts.cover = false;
      applyPart('cover');
      renderCover();
      renderRelease();
      refreshSummary();
    } else if (s.earlier && s.earlier.some((c) => c.url === url)) {
      s.earlier = s.earlier.filter((c) => c.url !== url);
      setCover({});
      restoreCover();
    }
  }

  const sameCover = (a, b) => (a.filePath || a.url || '') === (b.filePath || b.url || '');

  /** 依序換回：尚未儲存前的封面、先前用過的、檔案內嵌的、線上找到的。 */
  async function restoreCover() {
    const mine = session;
    if (!s.earlier) {
      if (s.findingCovers) return;
      s.findingCovers = true;
      status('正在尋找先前的封面', false);
      const found = await api().earlierCoversNative(allTrackIds()).catch(() => null);
      if (mine !== session || !s) return;
      s.findingCovers = false;
      refreshSummary();
      const { covers = [], title = '', artist = '' } = found || {};
      const online = title && !/^unknown album$/i.test(title) ? getCachedLocalOnlineCover({ title, artist }) : '';
      const all = [ownCover(), ...[...covers, online].map((c) => (/^https?:/.test(c) ? { url: c } : { filePath: c }))]
        .filter((c) => c.filePath || c.url);
      const list = all.filter((c, i) => all.findIndex((o) => sameCover(o, c)) === i);
      if (found) s.earlier = list;
      else if (!list.length) { status('找不到先前的封面'); return; }
      return showEarlier(list);
    }
    showEarlier(s.earlier);
  }

  function showEarlier(list) {
    const own = ownCover();
    const shown = Object.keys(s.cover).length ? s.cover : own;
    const next = list[(list.findIndex((c) => sameCover(c, shown)) + 1) % (list.length || 1)];
    if (!next || sameCover(next, shown)) { status('找不到先前的封面'); return; }
    if (s.release) { s.parts.cover = false; renderRelease(); }
    setCover(sameCover(next, own) ? {} : { ...next });
  }

  function markAlbumField(key) {
    const field = el(FIELDS[key]).closest('.album-edit-field');
    const changed = albumChanged(key);
    field.classList.toggle('is-changed', changed);
    field.querySelector('.album-edit-old').textContent = changed ? text(s.orig.album[key]) : '';
  }

  function renderAlbumFields() {
    for (const [key, id] of Object.entries(FIELDS)) {
      if (el(id).value !== s.album[key]) el(id).value = s.album[key];
      markAlbumField(key);
    }
  }

  // ---------- 曲目 ----------
  function renderTracks() {
    const release = s.release;
    const used = new Set(s.tracks.map((t) => t.pair).filter((p) => p >= 0));
    const manyDiscs = release && new Set(release.tracks.map((r) => r.disc)).size > 1;
    const field = (t, key, label, extra = '') => {
      const changed = trackChanged(t, key);
      const old = changed ? text(s.orig.tracks[t.at][key]) : '';
      return `<div class="album-edit-cell${changed ? ' is-changed' : ''}" data-key="${key}">
        <input type="text" class="album-edit-input" value="${escapeXml(t[key])}" aria-label="${label}" autocomplete="off" spellcheck="false" ${extra}>
        <span class="album-edit-old" data-i18n-skip>${escapeXml(old)}</span></div>`;
    };
    const options = (t) => {
      const rows = release.tracks.map((r, i) => (used.has(i) && i !== t.pair ? '' : `<option value="${i}"${i === t.pair ? ' selected' : ''}>${escapeXml(`${manyDiscs ? `${r.disc}-` : ''}${r.number}. ${r.title}`)}</option>`));
      return `<select class="album-edit-input" data-key="pair" aria-label="線上曲目"><option value="-1">不對應</option>${rows.join('')}</select>`;
    };
    el('albumEditTracks').classList.toggle('has-release', !!release);
    el('albumEditTracks').innerHTML = `
      <div class="album-edit-track-row is-head"><span>碟片</span><span>曲序</span><span>曲名</span><span>演出者</span>${release ? '<span>線上曲目</span>' : ''}<span class="album-edit-time">長度</span></div>
      ${s.tracks.map((t) => `<div class="album-edit-track-row" data-at="${t.at}">
        ${field(t, 'disc', '碟片', 'inputmode="numeric" maxlength="3"')}${field(t, 'number', '曲序', 'inputmode="numeric" maxlength="4"')}
        ${field(t, 'title', '曲名')}${field(t, 'artist', '演出者')}${release ? options(t) : ''}
        <span class="album-edit-time">${t.seconds ? formatDuration(t.seconds) : ''}</span></div>`).join('')}`;
  }

  function syncTrackArtists() {
    if (!el('albumEditSyncTrackArtist').checked) return;
    const artist = text(s.album.artist);
    if (artist) s.tracks.forEach((t) => { t.artist = artist; });
    renderTracks();
  }

  // ---------- 製作人員 ----------
  const allTrackIds = () => s.tracks.map((t) => t.id);
  const isWhole = (row) => row.tracks.includes('') || s.tracks.every((t) => row.tracks.includes(t.id));

  function scopeText(row) {
    if (isWhole(row)) return '整張專輯';
    const picked = s.tracks.filter((t) => row.tracks.includes(t.id));
    if (picked.length === 1) return picked[0].title;
    return `${picked.length} 首`;
  }

  function renderCredits() {
    const box = el('albumEditCredits');
    if (!s.creditsLoaded) { box.innerHTML = '<div class="album-edit-empty">讀取中</div>'; return; }
    const before = new Set(s.orig.credits.map(rowKey));
    const now = new Set(usable(s.credits).map(rowKey));
    const gone = s.orig.credits.filter((r) => !now.has(rowKey(r)));
    const roles = (group) => Object.entries(GROUPS).map(([k, g]) => `<option value="${k}"${k === group ? ' selected' : ''}>${g[0]}</option>`).join('');
    const noDetail = ['conductor', 'orchestra', 'choir'];
    box.innerHTML = `${s.credits.map((row, i) => `
      <div class="album-edit-credit-row${text(row.name) && !before.has(rowKey(row)) ? ' is-changed' : ''}" data-row="${i}">
        <select class="album-edit-input" data-key="group" aria-label="身分">${roles(row.group)}</select>
        <input type="text" class="album-edit-input" data-key="name" value="${escapeXml(row.name)}" placeholder="姓名" aria-label="姓名" autocomplete="off" spellcheck="false">
        <input type="text" class="album-edit-input" data-key="detail" value="${escapeXml(row.detail)}" placeholder="樂器或說明" aria-label="樂器或說明" autocomplete="off" spellcheck="false"${noDetail.includes(row.group) ? ' disabled' : ''}>
        <button type="button" class="album-edit-scope" data-key="scope" aria-expanded="${s.scopeOpen === row}"${row.tracks.length === 1 && row.tracks[0] ? ' data-i18n-skip' : ''}>${escapeXml(scopeText(row))}</button>
        <button type="button" class="album-edit-remove" data-key="remove" title="移除" aria-label="移除">✕</button>
        ${s.scopeOpen === row ? `<div class="album-edit-scope-list">
          <label class="album-edit-check"><input type="checkbox" data-scope=""${isWhole(row) ? ' checked' : ''}><span>整張專輯</span></label>
          ${s.tracks.map((t) => `<label class="album-edit-check"><input type="checkbox" data-scope="${escapeXml(t.id)}"${isWhole(row) || row.tracks.includes(t.id) ? ' checked' : ''}><span data-i18n-skip>${escapeXml(`${t.number ? `${t.number}. ` : ''}${t.title}`)}</span></label>`).join('')}
        </div>` : ''}
      </div>`).join('')}
      ${gone.length ? `<div class="album-edit-gone">${gone.map((r) => `<span><span>${GROUPS[r.group][0]}</span> <s data-i18n-skip>${escapeXml(r.name)}${r.detail ? `（${escapeXml(r.detail)}）` : ''}</s></span>`).join('')}</div>` : ''}`;
  }

  async function loadCredits(mine) {
    let rows = [];
    try {
      const res = await api().getAlbumCreditsNative(s.key, allTrackIds());
      rows = (res && res.credits) || [];
    } catch (_) {
      return; // 讀不到就不讓人存出一份空的名單
    }
    if (mine !== session || !s) return;
    const known = new Set(allTrackIds());
    // 曲目的演出者在「曲目」分頁編輯，這裡只列另外記錄的歌手
    const performers = new Set(rows.filter((c) => c.source === 'track_meta').map((c) => `${c.trackId}|${norm(c.personName)}`));
    s.orig.credits = toRows(rows
      .filter((c) => c.source !== 'track_meta' && (!c.trackId || known.has(c.trackId)))
      .filter((c) => c.role !== 'artist' || !(performers.has(`${c.trackId}|${norm(c.personName)}`) || !c.trackId))
      .map((c) => ({ track: c.trackId || '', name: c.personName, role: c.role, roleRaw: c.roleRaw })));
    s.credits = copy(s.orig.credits);
    s.creditsLoaded = true;
    renderCredits();
    refreshSummary();
  }

  // ---------- 線上比對 ----------
  function albumForSearch() {
    return {
      albumKey: s.key, title: s.album.title, artist: s.album.artist, year: Number(s.album.year) || null,
      catalogNumber: s.album.catalogNumber, barcode: s.album.barcode, filePath: s.filePath,
      // 比對永遠用原本的曲目，套用過某個版本後再找也不受影響
      tracks: s.orig.tracks.map((t) => ({
        id: t.id, title: t.title, artist: t.artist, number: Number(t.number) || 0, disc: Number(t.disc) || 1, seconds: t.seconds || 0,
      })),
    };
  }

  /** 有些圖片同時掛在好幾張專輯上（例如素材照片），不能當成線索。 */
  function isGenericCover(path) {
    return new Set(state.tracks.filter((t) => t && t.cover === path).map((t) => norm(t.album))).size > 2;
  }

  const isOnlineCover = (src) => /^https?:/.test(text(src)) && !/\/cover\?/.test(src);

  /** 專輯的封面是本機封面服務的網址，取回原本的檔案路徑。 */
  function ownCover() {
    const src = text(s.source.cover);
    const served = src.match(/\/cover\?(?:.*&)?path=([^&]+)/);
    if (served) return { filePath: decodeURIComponent(served[1]) };
    return /^https?:/.test(src) ? { url: src } : { filePath: src };
  }

  /** 把找到的版本與這張專輯的封面比對，封面相同的排前面。 */
  async function compareCovers(again = false) {
    const mine = session;
    const own = ownCover();
    const cover = Object.keys(s.cover).length ? s.cover : own;
    const all = Object.values(s.search).flatMap((r) => r.releases);
    if (again) all.forEach((r) => { r.sameCover = undefined; });
    const todo = all.filter((r) => r.sameCover === undefined && r.thumbUrl);
    todo.forEach((r) => { r.sameCover = false; });
    if (!todo.length || cover.clear || !(cover.filePath || cover.dataUrl || cover.url)) return;
    if (cover === own && isGenericCover(own.filePath)) return;
    const { filePath = '', dataUrl = '', url = '' } = cover;
    const same = await api().compareCoversNative({ filePath, dataUrl, url }, todo.map((r) => r.thumbUrl)).catch(() => []);
    if (mine !== session || !s || (cover !== own && cover !== s.cover)) return;
    todo.forEach((r, i) => { r.sameCover = !!same[i]; });
    // 好幾張不同的專輯都是同一張圖，那只是通用圖片
    const hits = all.filter((r) => r.sameCover);
    if (new Set(hits.map((r) => norm(r.title))).size > 3) hits.forEach((r) => { r.sameCover = false; });
    if (hits.length) renderResults();
  }

  const SOURCE_STATUS = { searching: '搜尋中', busy: '忙碌中，請稍後再試', failed: '無法連線', off: '未登入', denied: 'Token 無效' };

  function renderResults() {
    const states = Object.entries(SOURCES).filter(([k]) => s.search[k]).map(([k, name]) => {
      const r = s.search[k];
      const note = (k === 'discogs' && r.status === 'off' ? '未設定 Token' : SOURCE_STATUS[r.status]) || `${r.releases.length} 筆`;
      return `<span class="album-edit-source-state${r.status === 'searching' ? ' is-busy' : ''}"><span data-i18n-skip>${name}</span> <span>${note}</span></span>`;
    });
    el('albumEditSearchStatus').innerHTML = states.join('');

    const order = Object.keys(LEVELS);
    const all = Object.values(s.search).flatMap((r) => r.releases)
      .sort((a, b) => (a.level !== 'good') - (b.level !== 'good') || !!b.sameCover - !!a.sameCover
        || order.indexOf(a.level) - order.indexOf(b.level) || b.score - a.score);
    const close = all.filter((r) => r.level !== 'weak' || r.sameCover);
    const shown = s.showWeak || !close.length ? all : close;
    const waiting = Object.values(s.search).some((r) => r.status === 'searching');
    const box = el('albumEditSearchResults');
    if (!all.length) {
      box.innerHTML = waiting || !states.length ? '' : '<div class="album-edit-empty">找不到相符的專輯</div>';
      return;
    }
    s.shown = shown;
    box.innerHTML = shown.map((r, i) => {
      const facts = [r.year, r.label, r.catalogNumber, r.format, r.country].filter(Boolean).join(' · ');
      const current = s.release && s.release.id === r.id && s.release.source === r.source;
      return `<div class="album-edit-result is-${r.level}${current ? ' is-current' : ''}">
        <img src="${escapeXml(r.thumbUrl || '')}" alt="" loading="lazy" onerror="this.style.visibility='hidden'">
        <div class="album-edit-result-main">
          <div class="album-edit-result-title" data-i18n-skip>${escapeXml(r.title)}</div>
          <div class="album-edit-result-sub" data-i18n-skip>${escapeXml(r.artist)}</div>
          <div class="album-edit-result-sub is-muted" data-i18n-skip>${escapeXml(facts)}</div>
        </div>
        <div class="album-edit-result-fit">
          <span class="album-edit-level">${LEVELS[r.level]}</span>
          ${r.sameCover ? '<span class="album-edit-same">封面相同</span>' : ''}
          <span title="這個版本共 ${r.trackCount} 首">符合 ${r.matched}/${r.localCount} 首</span>
          ${sourceTag(r)}
        </div>
        <button type="button" class="btn ${i === 0 && r.level === 'good' && !current ? 'btn-primary' : 'btn-secondary'} btn-compact" data-pick="${i}"${s.loading ? ' disabled' : ''}>${s.loading === r ? '讀取中' : (current ? '已帶入' : '帶入')}</button>
      </div>`;
    }).join('') + (all.length > shown.length ? `<button type="button" class="btn btn-secondary btn-compact album-edit-more" data-more>顯示其他 ${all.length - shown.length} 筆</button>` : '');
  }

  function search() {
    const mine = session;
    const run = ++s.searchRun;
    const query = text(el('albumEditSearchQuery').value);
    const album = albumForSearch();
    s.search = {};
    s.showWeak = !!query;
    for (const source of Object.keys(SOURCES)) {
      s.search[source] = { status: 'searching', releases: [] };
      api().searchAlbumReleasesNative(source, album, query)
        .catch(() => ({ status: 'failed', releases: [] }))
        .then((res) => {
          if (mine !== session || !s || run !== s.searchRun) return;
          s.search[source] = res;
          renderResults();
          compareCovers();
        });
    }
    renderResults();
  }

  /** places：聲音辨識已知的位置（曲目 → [碟片, 曲序]），比依曲名與長度的比對可靠。 */
  function placePairs(release, places) {
    const pairs = [];
    for (const [trackId, [disc, number]] of Object.entries(places)) {
      const index = release.tracks.findIndex((r) => r.number === number && (!disc || r.disc === disc));
      if (index >= 0 && !pairs.some((p) => p.index === index)) pairs.push({ trackId, index });
    }
    const taken = (p) => pairs.some((q) => q.trackId === p.trackId || q.index === p.index);
    return [...pairs, ...release.pairs.filter((p) => !taken(p))];
  }

  async function pick(result, places = null) {
    if (s.loading) return false;
    const mine = session;
    s.loading = result;
    renderResults();
    let release = null;
    try {
      release = await api().getAlbumReleaseNative(result.source, result.id, result.country || '', albumForSearch());
    } catch (err) {
      if (mine === session && s) {
        const code = String((err && err.message) || err);
        status(code === 'BUSY' ? `${SOURCES[result.source]} 忙碌中，請稍後再試` : `無法讀取《${result.title}》的資料`);
      }
    }
    if (mine !== session || !s) return false;
    s.loading = null;
    if (release) {
      if (places) release.pairs = placePairs(release, places);
      if (s.release) undoRelease(false);
      s.before = copy({ album: s.album, tracks: s.tracks, credits: s.credits, cover: s.cover });
      s.release = release;
      s.parts = Object.fromEntries(PARTS.map(([k]) => [k, hasPart(release, k)]));
      s.tracks.forEach((t) => {
        const pair = release.pairs.find((p) => p.trackId === t.id);
        t.pair = pair ? pair.index : -1;
      });
      PARTS.forEach(([k]) => applyPart(k));
      renderForm();
      showTab('tracks');
    } else {
      renderResults();
    }
    return !!release;
  }

  function hasPart(release, part) {
    if (part === 'cover') return !!release.coverUrl;
    if (part === 'credits') return release.credits.length > 0 && s.creditsLoaded;
    return part === 'album' || release.pairs.length > 0;
  }

  /** 把線上版本的一部分填進表單；沒勾選時還原成帶入之前的內容。 */
  function applyPart(part) {
    const { release: r, before } = s;
    const on = s.parts[part];
    if (part === 'cover') {
      s.cover = on ? { url: r.coverUrl } : copy(before.cover);
    } else if (part === 'album') {
      const genre = (r.genre && genreOfTag(r.genre)) || '';
      const remote = { title: r.title, artist: r.artist, year: r.year, genre, label: r.label, catalogNumber: r.catalogNumber, barcode: r.barcode };
      // 重發版的年份不取代原本就正確的首發年份
      if (r.originalYear && r.originalYear === text(before.album.year)) remote.year = '';
      for (const key of Object.keys(FIELDS)) s.album[key] = (on && text(remote[key])) || before.album[key];
    } else if (part === 'credits') {
      applyRemoteCredits(on);
    } else {
      const keys = { titles: ['title'], numbers: ['disc', 'number'], artists: ['artist'] }[part];
      s.tracks.forEach((t) => {
        const remote = on && t.pair >= 0 ? r.tracks[t.pair] : null;
        for (const key of keys) {
          const old = before.tracks[t.at][key];
          const value = remote ? text(remote[key]) : '';
          t[key] = value && !(key === 'disc' && !old && value === '1') ? value : old;
        }
      });
    }
  }

  function applyRemoteCredits(on) {
    if (!s.creditsLoaded) return;
    const rows = copy(s.before.credits);
    s.scopeOpen = null;
    if (!on) { s.credits = rows; return; }
    const local = new Map(s.tracks.filter((t) => t.pair >= 0).map((t) => [t.pair, t.id]));
    const remote = toRows(s.release.credits
      .filter((c) => c.track == null || local.has(c.track))
      .map((c) => ({ track: c.track == null ? '' : local.get(c.track), name: c.name, role: c.role, roleRaw: c.roleRaw })));
    // 線上有列出的身分才換掉；沒有對應到的曲目保留原本的人
    const replaced = new Set(remote.map((r) => r.group));
    const paired = new Set(local.values());
    const kept = rows.map((r) => (replaced.has(r.group) ? { ...r, tracks: r.tracks.filter((t) => t && !paired.has(t)) } : r))
      .filter((r) => r.tracks.length);
    for (const row of kept) {
      const same = remote.find((r) => r.group === row.group && norm(r.name) === norm(row.name) && norm(r.detail) === norm(row.detail));
      if (same) same.tracks = [...new Set([...same.tracks, ...row.tracks])];
      else remote.push(row);
    }
    const order = Object.keys(GROUPS);
    s.credits = remote.sort((a, b) => order.indexOf(a.group) - order.indexOf(b.group));
  }

  function undoRelease(render = true) {
    Object.assign(s, copy(s.before), { release: null, before: null, scopeOpen: null });
    if (render) renderForm();
  }

  function renderRelease() {
    const box = el('albumEditRelease');
    box.style.display = s.release ? '' : 'none';
    if (!s.release) { box.innerHTML = ''; return; }
    box.innerHTML = `
      <div class="album-edit-release-name"><span data-i18n-skip>${escapeXml(s.release.title)}</span><span class="is-muted">${sourceTag(s.release)}</span></div>
      <div class="album-edit-release-parts">${PARTS.map(([k, name]) => `<label class="album-edit-check"><input type="checkbox" data-part="${k}"${s.parts[k] ? ' checked' : ''}${hasPart(s.release, k) ? '' : ' disabled'}><span>${name}</span></label>`).join('')}</div>
      <button type="button" class="btn btn-secondary btn-compact" id="btnAlbumEditUndo">還原</button>`;
  }

  function renderForm() {
    renderCover();
    renderAlbumFields();
    renderRelease();
    renderTracks();
    renderCredits();
    renderResults();
    refreshSummary();
  }

  function showTab(name) {
    document.querySelectorAll('#albumEditTabs [data-tab]').forEach((tab) => {
      const on = tab.dataset.tab === name;
      tab.setAttribute('aria-selected', String(on));
      tab.tabIndex = on ? 0 : -1;
      el(tab.getAttribute('aria-controls')).hidden = !on;
    });
  }

  // ---------- 開啟、關閉、儲存 ----------
  function open(album) {
    const tidal = !!(album && album.isTidal);
    const tracks = ((album && album.tracks) || []).filter(tidal ? (t) => t && t.id && t.isTidal : isLocalTrack);
    if (!tracks.length) {
      showToast('此專輯沒有可編輯的曲目');
      return;
    }
    bind();
    const mine = ++session;
    const label = text(album.label) || (isManualAlbumLabel(album) ? '' : text(albumLabelValue(album)));
    const fields = {
      title: text(album.title), artist: clean(album.artist), year: text(album.year), genre: album.genre === 'Unclassified' ? '' : (getSubGenreName(album.subGenre) || text(album.genre)),
      label, catalogNumber: '', barcode: '',
    };
    const rows = tracks.map((t, at) => ({
      at, id: String(t.id), title: text(t.title), artist: clean(t.artist), number: text(Number(t.trackNumber) || ''), disc: text(discOf(t) || ''),
      seconds: Number(t.duration) || 0, pair: -1,
    }));
    s = {
      source: album, tidal, key: canonicalAlbumKeyForJs(album), filePath: tidal ? '' : String(tracks[0].filePath || ''),
      album: fields, tracks: rows, credits: [], cover: {}, creditsLoaded: false, release: null, before: null, parts: {},
      search: {}, searchRun: 0, shown: [], showWeak: false, loading: null, scopeOpen: null, saving: false,
      orig: copy({ album: fields, tracks: rows, credits: [] }),
    };
    const list = el('albumEditGenreList');
    list.innerHTML = CANONICAL_GENRES.flatMap((g) => [g, ...getSubGenresFor(g).map((x) => getSubGenreName(x.key))])
      .map((g) => `<option value="${escapeXml(g)}"></option>`).join('');
    el('albumEditSyncTrackArtist').checked = new Set(rows.map((t) => norm(t.artist)).filter(Boolean)).size <= 1;
    el('albumEditSearchQuery').value = '';
    el('albumEditSearchQuery').placeholder = [fields.title, fields.artist].filter(Boolean).join(' ');
    // 聲音辨識要讀取本機檔案
    el('albumEditTabSound').hidden = tidal;
    el('btnAlbumEditTidalOriginal').hidden = !RooTidalEdits.has(album);
    window.albumSound.open((tidal ? [] : rows).map((t, i) => ({
      id: t.id, path: String(tracks[i].filePath || ''), title: t.title, artist: t.artist, album: text(tracks[i].album) || fields.title,
      albumArtist: fields.artist, number: Number(t.number) || 0, disc: Number(t.disc) || 0, seconds: t.seconds, cover: String(tracks[i].cover || ''),
    })), {
      changed: refreshSummary, status, isGenericCover,
      useRelease: (id, title, places) => pick({ source: 'musicbrainz', id, title }, places),
    });
    renderForm();
    showTab('search');
    el('albumEditModal').style.display = 'flex';
    loadCredits(mine);
    Promise.resolve(api().kvCacheGetNative ? api().kvCacheGetNative('album_details', s.key) : null).catch(() => null).then((raw) => {
      if (mine !== session || !s) return;
      let details = {};
      try { details = JSON.parse(raw) || {}; } catch (_) {}
      for (const key of ['catalogNumber', 'barcode']) {
        const value = text(details[key]);
        if (!value) continue;
        s.orig.album[key] = value;
        if (!s.album[key]) s.album[key] = value;
      }
      renderAlbumFields();
      search();
    });
  }

  function hide() {
    session++;
    s = null;
    window.albumSound.close();
    el('albumEditModal').style.display = 'none';
    el('albumEditCoverPreview').removeAttribute('src');
    status('');
  }

  async function close() {
    if (!s || s.saving) return;
    const mine = session;
    if (changeSummary().length) {
      const leave = await showAppConfirm({ title: '捨棄變更', message: '尚未儲存的變更將會捨棄。', confirmText: '捨棄', cancelText: '繼續編輯', danger: true });
      if (!leave || mine !== session) return;
    }
    hide();
  }

  function wholeNumber(value, max) {
    const v = text(value);
    if (!v) return 0;
    return /^\d+$/.test(v) && Number(v) <= max ? Number(v) : null;
  }

  /** 只送出真的改過的欄位；格式不對時回傳 null 並指出位置。 */
  function buildPayload() {
    const fail = (msg, tab) => { status(msg); if (tab) showTab(tab); return null; };
    const a = s.album;
    if (!text(a.title)) return fail('請輸入專輯名稱');
    if (!text(a.artist) && s.orig.album.artist) return fail('請輸入專輯藝術家');
    const payload = { trackIds: allTrackIds(), tracks: [], credits: [] };
    if (albumChanged('title')) payload.album = text(a.title);
    if (albumChanged('artist')) payload.albumArtist = text(a.artist);
    if (albumChanged('year')) {
      const year = Number(text(a.year));
      if (!text(a.year)) payload.clearYear = true;
      else if (!Number.isInteger(year) || year < 1900 || year > 2100) return fail('發行年份須為 1900 至 2100 之間的整數');
      else payload.year = year;
    }
    for (const key of ['genre', 'label', 'catalogNumber', 'barcode']) if (albumChanged(key)) payload[key] = text(a[key]);
    for (const t of s.tracks) {
      const edit = { id: t.id };
      if (trackChanged(t, 'title')) {
        if (!text(t.title)) return fail('曲名不可空白', 'tracks');
        edit.title = text(t.title);
      }
      if (trackChanged(t, 'artist')) {
        if (!text(t.artist)) return fail('演出者不可空白', 'tracks');
        edit.artist = text(t.artist);
      }
      for (const [key, name] of [['number', 'trackNumber'], ['disc', 'diskNumber']]) {
        if (!trackChanged(t, key)) continue;
        const value = wholeNumber(t[key], 9999);
        if (value === null) return fail('碟片與曲序須為數字', 'tracks');
        edit[name] = value;
      }
      if (Object.keys(edit).length > 1) payload.tracks.push(edit);
    }
    for (const role of changedRoles()) {
      const people = usable(s.credits).filter((r) => mainRole(r.group) === role)
        .flatMap((r) => r.tracks.map((trackId) => ({ trackId, name: text(r.name), roleRaw: rawOf(r) })));
      payload.credits.push({ role, people });
    }
    const { filePath, dataUrl, url, clear } = s.cover;
    payload.shownCover = ownCover().url || null;
    return Object.assign(payload, { coverFilePath: filePath || null, coverDataUrl: dataUrl || null, coverUrl: url || null, clearCover: !!clear });
  }

  /** 評分、最愛與稍後聆聽以專輯名稱和藝術家為鍵，改名時一起搬過去。 */
  function moveAlbumMarks(before, after) {
    const oldKey = getListenLaterKey(before);
    const newKey = getListenLaterKey(after);
    // TIDAL 專輯的評分與稍後聆聽以專輯編號為鍵，不受改名影響
    if (!after.isTidal && oldKey !== newKey) {
      const stars = getAlbumRating(before);
      if (stars) {
        if (!getAlbumRating(after)) setAlbumRating(after, stars);
        setAlbumRating(before, 0);
      }
      const later = getListenLaterAlbums();
      if (later.some((i) => i && i.key === oldKey)) {
        saveListenLaterAlbums(later.map((i) => (i && i.key === oldKey ? { ...i, key: newKey, title: after.title, artist: after.artist } : i)));
      }
    }
    const [oldFav, newFav] = [getAlbumKey(before), getAlbumKey(after)];
    if (oldFav !== newFav && isAlbumFavorite(before)) {
      const others = state.favorites.albums.filter((k) => ![oldFav, newFav].includes(String(k).toLowerCase()));
      state.favorites.albums = [...others, newFav];
      const snapshot = favoriteAlbumSnapshots.get(oldFav);
      favoriteAlbumSnapshots.delete(oldFav);
      favoriteAlbumSnapshots.set(newFav, { ...(snapshot || {}), title: after.title, artist: after.artist, year: after.year || '', cover: after.cover || '', tracks: after.tracks, tracksCount: after.tracks.length });
      saveFavorites();
    }
  }

  /** 輸入的可以是曲風或子類型的名稱；清空時等重新判斷。 */
  function mainGenreOf(name) {
    const same = (x) => text(x).toLowerCase() === text(name).toLowerCase();
    return CANONICAL_GENRES.find((g) => getSubGenresFor(g).some((x) => same(x.key) || same(x.zh) || same(x.en)))
      || canonicalizeGenre(name, {});
  }

  function updateTrack(t, payload, edit, coverPath) {
    if (payload.album) t.album = payload.album;
    if (payload.albumArtist) t.albumArtist = payload.albumArtist;
    if (payload.clearYear || payload.year) { t.year = payload.year || null; t.date = null; }
    if (payload.genre !== undefined) t.genre = mainGenreOf(payload.genre);
    if (coverPath !== undefined) t.cover = coverPath;
    if (edit) {
      if (edit.title) t.title = edit.title;
      if (edit.artist) t.artist = edit.artist;
      if (edit.trackNumber !== undefined) t.trackNumber = edit.trackNumber || null;
      if (edit.diskNumber !== undefined) { t.diskNumber = edit.diskNumber || null; if ('discNumber' in t) t.discNumber = t.diskNumber; }
    }
    // 由製作人員列推得的文字，重新開啟專輯頁時會再填一次
    for (const { role } of payload.credits) if (['composer', 'lyricist', 'producer', 'arranger'].includes(role)) t[role] = null;
  }

  /** 音樂庫與每個播放佇列裡的曲目；佇列裡的可能是各自的一份。 */
  const everyTrack = () => new Set([state.tracks, state.queue, ...Object.values(state.zones || {}).map((z) => z && z.queue)].flatMap((l) => l || []));

  /** 把存好的內容套到畫面上的曲目與正在播放的歌。 */
  function applySaved(payload, res) {
    const coverPath = res.coverPath === null || res.coverPath === undefined ? undefined : (res.coverPath || null);
    const ids = new Set(payload.trackIds);
    const edits = new Map(payload.tracks.map((t) => [t.id, t]));
    for (const t of everyTrack()) {
      if (t && ids.has(String(t.id))) updateTrack(t, payload, edits.get(String(t.id)), coverPath);
    }
    const current = state.queue[state.currentTrackIndex];
    if (current && ids.has(String(current.id))) {
      refreshPlayerAfterAlbumEdit(current);
    }
  }

  async function save() {
    if (!s || s.saving) return;
    const heard = window.albumSound.count();
    const own = changeSummary().length - (heard ? 1 : 0) > 0;
    const payload = own ? buildPayload() : { trackIds: allTrackIds(), tracks: [], credits: [] };
    if (!payload) return;
    const saving = s;
    saving.saving = true;
    el('btnAlbumEditSave').disabled = true;
    status('正在儲存變更...', false);
    let coverKept = false;
    try {
      const saved = new Set();
      if (own) {
        let res;
        try {
          res = await api().updateAlbumMetadata(payload);
        } catch (err) {
          // 線上版本的封面下載失敗，不該擋下其他資料，也不動原本的封面
          if (!payload.coverUrl || !saving.release || payload.coverUrl !== saving.release.coverUrl) throw err;
          payload.coverUrl = null;
          res = await api().updateAlbumMetadata(payload);
          coverKept = true;
        }
        if (!Number((res && res.updated) || 0)) throw new Error('找不到這些曲目');
        applySaved(payload, res);
        payload.trackIds.forEach((id) => saved.add(id));
      }
      // 逐首辨識的歌可能分到不同專輯，最後才存，蓋過整張專輯的設定
      let failed = null;
      if (heard) {
        await window.albumSound.save((group, res) => {
          applySaved(group, res);
          group.trackIds.forEach((id) => saved.add(id));
        }, (done, all) => status(`正在儲存變更 ${done}/${all}`, false)).catch((err) => { failed = err; });
        if (failed && !saved.size) throw failed;
      }
      const ids = new Set(payload.trackIds);
      const before = { title: saving.source.title, artist: saving.source.artist };
      hide();
      if (saving.tidal) await RooTidalEdits.load();
      rebuildLibraryCollections();
      if (heard || payload.genre !== undefined || payload.albumArtist || payload.album) await refreshGenreClasses();
      const albums = (state.albums || []).filter((a) => a && !!a.isTidal === saving.tidal && (a.tracks || []).some((t) => ids.has(String(t.id))));
      const album = albums[0];
      // 線上找到的封面記在專輯名稱底下，改名後要跟著走
      for (const a of payload.clearCover ? [] : albums) {
        const online = [a.cover, ...a.tracks.map((t) => t.cover), a.cover || heard ? '' : payload.shownCover].find(isOnlineCover);
        if (online) applyOnlineCoverFallbackToAlbum(a, online);
      }
      if (album) {
        const key = canonicalAlbumKeyForJs(album);
        // 分成好幾張專輯時，原本的評分與最愛不知道該跟哪一張走，留在原處
        if (albums.length === 1 || !heard) moveAlbumMarks(before, album);
        if (payload.label !== undefined || key !== saving.key) await reloadAlbumLabel(album, key, saving.key);
        if (saving.release && saving.release.source === 'musicbrainz' && saving.parts.credits) await link(saving, album, key);
        if (isShown(saving)) {
          openAlbumDetail(albums.find((a) => canonicalAlbumKeyForJs(a) === saving.key) || album, { replace: true });
        }
      }
      renderAll();
      showToast(failed ? `已更新 ${saved.size} 首曲目，其餘儲存失敗：${(failed && failed.message) || failed}` : (coverKept ? '封面無法下載，已保留原本的封面' : `已更新專輯資料 (${saved.size} 首曲目)`));
    } catch (err) {
      if (s === saving) status(`儲存失敗：${(err && err.message) || err}`);
      else console.warn('[AlbumEditor]', err);
    } finally {
      saving.saving = false;
      if (s === saving) el('btnAlbumEditSave').disabled = false;
    }
  }

  /** 專輯頁正開著這張專輯；TIDAL 專輯可能是從 TIDAL 開啟的，不是音樂庫的那一份。 */
  const isShown = (saved) => state.currentView === 'albumDetail'
    && (state.activeAlbumDetail === saved.source || (saved.tidal && canonicalAlbumKeyForJs(state.activeAlbumDetail) === saved.key));

  /** 放棄這張 TIDAL 專輯的所有修改。 */
  async function restoreTidalOriginal() {
    if (!s || s.saving) return;
    const saving = s;
    const mine = session;
    const go = await showAppConfirm({ title: '恢復 TIDAL 原始資料', message: '這張專輯的所有修改都會移除，改回 TIDAL 提供的資料。', confirmText: '恢復', danger: true });
    if (!go || mine !== session) return;
    saving.saving = true;
    el('btnAlbumEditSave').disabled = true;
    status('正在恢復 TIDAL 原始資料', false);
    try {
      if (!await api().restoreTidalOriginalNative(allTrackIds())) throw new Error('找不到這些曲目');
      const fresh = new Map((await api().getLibraryCatalog()).tracks.filter((t) => t && t.isTidal).map((t) => [String(t.id), t]));
      const ids = new Set(saving.tracks.map((t) => t.id));
      const current = state.queue[state.currentTrackIndex];
      for (const t of everyTrack()) {
        const now = t && ids.has(String(t.id)) && fresh.get(String(t.id));
        if (!now) continue;
        for (const key of ['title', 'artist', 'albumArtist', 'album', 'year', 'genre', 'cover', 'trackNumber', 'diskNumber']) t[key] = now[key];
        if ('discNumber' in t) t.discNumber = now.diskNumber;
        for (const key of ['date', 'composer', 'lyricist', 'producer', 'arranger']) t[key] = null;
        if (t === current) refreshPlayerAfterAlbumEdit(t);
      }
      const before = { title: saving.source.title, artist: saving.source.artist };
      hide();
      await RooTidalEdits.load();
      rebuildLibraryCollections();
      await refreshGenreClasses();
      const album = RooTidalEdits.libraryAlbum(saving.source);
      if (album) {
        moveAlbumMarks(before, album);
        manualAlbumLabels.delete(saving.key);
        album.label = '';
        await reloadAlbumLabel(album, saving.key, saving.key);
        if (isShown(saving)) openAlbumDetail(album, { replace: true });
      }
      renderAll();
      showToast('已恢復 TIDAL 原始資料');
    } catch (err) {
      if (s === saving) status(`恢復失敗：${(err && err.message) || err}`);
      else console.warn('[AlbumEditor]', err);
    } finally {
      saving.saving = false;
      if (s === saving) el('btnAlbumEditSave').disabled = !changeSummary().length;
    }
  }

  /** 記下這張專輯是哪個 MusicBrainz 版本，人物與作品的連結才會跟曲庫其他專輯接上。 */
  async function link(saved, album, key) {
    const pairs = saved.tracks.filter((t) => t.pair >= 0).map((t) => ({ trackId: t.id, index: t.pair }));
    const local = {
      albumKey: key, title: album.title, artist: album.artist,
      tracks: saved.tracks.map((t) => ({ id: t.id, title: t.title, artist: t.artist, number: Number(t.number) || 0, disc: Number(t.disc) || 1, seconds: t.seconds })),
    };
    await api().linkAlbumReleaseNative(saved.release.id, local, pairs).catch((e) => console.warn('[AlbumEditor] link', e));
  }

  // ---------- 事件 ----------
  function readImage(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ''));
      reader.onerror = () => reject(new Error('圖片讀取失敗'));
      reader.readAsDataURL(blob);
    });
  }

  async function takeImage(blob) {
    const mine = session;
    try {
      const dataUrl = await readImage(blob);
      if (mine === session && s) setCover({ dataUrl });
    } catch (err) {
      status(err.message);
    }
  }

  async function pasteImage() {
    try {
      for (const item of await navigator.clipboard.read()) {
        const type = item.types.find((t) => t.startsWith('image/'));
        if (type) { await takeImage(await item.getType(type)); return; }
      }
      const link = text(await navigator.clipboard.readText());
      if (/^https?:\/\//.test(link)) { setCover({ url: link }); return; }
      status('剪貼簿中沒有圖片或圖片網址');
    } catch (_) {
      status('請按 Ctrl+V 貼上圖片');
    }
  }

  function bindCover() {
    const zone = el('albumEditCoverDropzone');
    const choose = async () => {
      const mine = session;
      try {
        const filePath = await api().pickCoverImage();
        if (filePath && mine === session && s) setCover({ filePath });
      } catch (err) {
        status(`選取圖片失敗：${(err && err.message) || err}`);
      }
    };
    zone.addEventListener('click', choose);
    el('btnAlbumEditPickFile').addEventListener('click', choose);
    el('btnAlbumEditPasteCover').addEventListener('click', pasteImage);
    el('btnAlbumEditRestoreCover').addEventListener('click', restoreCover);
    el('btnAlbumEditClearCover').addEventListener('click', () => setCover(s.source.cover ? { clear: true } : {}));
    zone.addEventListener('dragover', (e) => { e.preventDefault(); zone.classList.add('is-dragover'); });
    zone.addEventListener('dragleave', () => zone.classList.remove('is-dragover'));
    zone.addEventListener('drop', (e) => {
      e.preventDefault();
      zone.classList.remove('is-dragover');
      const file = [...((e.dataTransfer && e.dataTransfer.files) || [])].find((f) => f.type.startsWith('image/'));
      if (file) takeImage(file); else status('請拖曳 JPG、PNG 或 WebP 圖片檔案');
    });
    el('albumEditModal').addEventListener('paste', (e) => {
      const item = [...((e.clipboardData && e.clipboardData.items) || [])].find((i) => i.type.startsWith('image/'));
      if (!item || !s) return;
      e.preventDefault();
      takeImage(item.getAsFile());
    });
    el('albumEditCoverUrl').addEventListener('change', (e) => {
      const url = text(e.target.value);
      if (!url) { if (s.cover.url) setCover({}); return; }
      if (/^https?:\/\//.test(url)) setCover({ url }); else status('請輸入有效的 http:// 或 https:// 圖片網址');
    });
  }

  function bindTracks() {
    const box = el('albumEditTracks');
    box.addEventListener('input', (e) => {
      const cell = e.target.closest('.album-edit-cell');
      if (!cell) return;
      const t = s.tracks[Number(cell.parentElement.dataset.at)];
      const key = cell.dataset.key;
      t[key] = e.target.value;
      const changed = trackChanged(t, key);
      cell.classList.toggle('is-changed', changed);
      cell.querySelector('.album-edit-old').textContent = changed ? s.orig.tracks[t.at][key] : '';
      refreshSummary();
    });
    box.addEventListener('change', (e) => {
      if (e.target.dataset.key !== 'pair') return;
      s.tracks[Number(e.target.closest('[data-at]').dataset.at)].pair = Number(e.target.value);
      ['titles', 'numbers', 'artists', 'credits'].filter((k) => s.parts[k]).forEach(applyPart);
      renderTracks();
      renderCredits();
      refreshSummary();
    });
  }

  function bindCredits() {
    const box = el('albumEditCredits');
    const rowOf = (node) => s.credits[Number(node.closest('[data-row]').dataset.row)];
    // 改過的列不再沿用資料庫原本的角色文字
    const touch = (row) => { delete row.raw; };
    box.addEventListener('input', (e) => {
      const key = e.target.dataset.key;
      if (key !== 'name' && key !== 'detail') return;
      const row = rowOf(e.target);
      row[key] = e.target.value;
      if (key === 'detail') touch(row);
      refreshSummary();
    });
    box.addEventListener('change', (e) => {
      const row = e.target.closest('[data-row]') && rowOf(e.target);
      if (!row) return;
      if (e.target.dataset.key === 'group') {
        row.group = e.target.value;
        if (['conductor', 'orchestra', 'choir'].includes(row.group)) row.detail = '';
        touch(row);
      } else if (e.target.dataset.scope !== undefined) {
        const id = e.target.dataset.scope;
        const picked = new Set(isWhole(row) ? allTrackIds() : row.tracks);
        if (!id) { if (e.target.checked) allTrackIds().forEach((t) => picked.add(t)); else picked.clear(); }
        else if (e.target.checked) picked.add(id); else picked.delete(id);
        row.tracks = [...picked].filter(Boolean);
        const at = e.target.closest('.album-edit-scope-list').scrollTop;
        renderCredits();
        const list = box.querySelector('.album-edit-scope-list');
        if (list) { list.scrollTop = at; const again = list.querySelector(`[data-scope="${CSS.escape(id)}"]`); if (again) again.focus(); }
        refreshSummary();
        return;
      }
      // 正要點的按鈕不能因為重畫而消失
      setTimeout(() => { if (s && !box.contains(document.activeElement)) renderCredits(); }, 0);
      if (e.target.dataset.key === 'group') renderCredits();
      refreshSummary();
    });
    box.addEventListener('click', (e) => {
      const key = e.target.dataset.key;
      if (key !== 'scope' && key !== 'remove') return;
      const row = rowOf(e.target);
      if (key === 'remove') s.credits.splice(s.credits.indexOf(row), 1);
      if (key === 'remove' || s.scopeOpen === row) s.scopeOpen = null; else s.scopeOpen = row;
      renderCredits();
      refreshSummary();
    });
    el('btnAlbumEditAddCredit').addEventListener('click', () => {
      if (!s.creditsLoaded) return;
      const last = s.credits[s.credits.length - 1];
      s.credits.push({ group: last ? last.group : 'composer', name: '', detail: '', tracks: allTrackIds() });
      renderCredits();
      const names = box.querySelectorAll('[data-key="name"]');
      names[names.length - 1].focus();
      names[names.length - 1].scrollIntoView({ block: 'nearest' });
    });
  }

  function bind() {
    if (bound) return;
    bound = true;
    el('btnCloseAlbumEdit').addEventListener('click', close);
    el('btnAlbumEditCancel').addEventListener('click', close);
    el('btnAlbumEditSave').addEventListener('click', save);
    el('btnAlbumEditTidalOriginal').addEventListener('click', restoreTidalOriginal);
    bindCover();
    bindTracks();
    bindCredits();
    for (const [key, id] of Object.entries(FIELDS)) {
      el(id).addEventListener('input', (e) => {
        s.album[key] = e.target.value;
        markAlbumField(key);
        if (key === 'artist') syncTrackArtists();
        refreshSummary();
      });
    }
    el('albumEditSyncTrackArtist').addEventListener('change', () => { syncTrackArtists(); refreshSummary(); });
    el('btnAlbumEditSearch').addEventListener('click', search);
    el('albumEditSearchQuery').addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); search(); }
    });
    el('albumEditSearchResults').addEventListener('click', (e) => {
      if (openLink(e)) return;
      if (e.target.closest('[data-more]')) { s.showWeak = true; renderResults(); return; }
      const btn = e.target.closest('[data-pick]');
      if (btn && !s.loading) pick(s.shown[Number(btn.dataset.pick)]);
    });
    el('albumEditRelease').addEventListener('change', (e) => {
      const part = e.target.dataset.part;
      if (!part) return;
      s.parts[part] = e.target.checked;
      applyPart(part);
      renderCover();
      renderAlbumFields();
      renderTracks();
      renderCredits();
      refreshSummary();
    });
    el('albumEditRelease').addEventListener('click', (e) => { if (openLink(e)) return; if (e.target.id === 'btnAlbumEditUndo') undoRelease(); });
    const tabs = [...document.querySelectorAll('#albumEditTabs [data-tab]')];
    tabs.forEach((tab) => {
      tab.addEventListener('click', () => showTab(tab.dataset.tab));
      tab.addEventListener('keydown', (e) => {
        const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
        if (!step) return;
        const shown = tabs.filter((x) => !x.hidden);
        const next = shown[(shown.indexOf(tab) + step + shown.length) % shown.length];
        showTab(next.dataset.tab);
        next.focus();
      });
    });
  }

  window.openAlbumEditModal = open;
  window.closeAlbumEditModal = close;
})();
