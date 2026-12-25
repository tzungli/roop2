/* 編輯專輯的「聲音辨識」分頁：逐首用聲音指紋查出曲名與演出者，依資料夾整理出專輯，勾選後隨編輯視窗一起儲存。 */
(function () {
  'use strict';

  const api = () => window.electronAPI || {};
  const el = (id) => document.getElementById(id);
  const text = (v) => String(v == null ? '' : v).trim();
  const AT_ONCE = 3;
  const SEPARATE = 'each';
  const LEVELS = { good: '相符', maybe: '可能相符' };
  const NOTES = { none: '查無資料', unreadable: '無法讀取檔案', busy: '忙碌中', failed: '無法連線' };
  const STOPPERS = {
    nokey: '這個版本無法使用聲音辨識',
    connect: 'AcoustID 需要連結帳號才能查詢',
  };

  let a = null;      // 目前開啟的專輯；關閉時為 null
  let session = 0;
  let bound = false;

  const ask = (t) => ({ id: t.id, path: t.path, title: t.title, artist: t.artist, album: t.album, number: t.number, disc: t.disc, seconds: t.seconds });
  const answered = (t) => !!t.reply && (t.reply.status === 'ok' || t.reply.status === 'none' || t.reply.status === 'unreadable');
  const albumOf = (t) => (t.album_at >= 0 ? t.folder.albums[t.album_at] : null);
  const placeOf = (t, album) => (album && album.places[t.id]) || null;
  const found = (t) => (t.reply && t.reply.status === 'ok' ? t.reply : null);

  /** 這首歌勾選後會改成什麼；只列出真的不同的欄位。 */
  function changesOf(t) {
    const out = {};
    const song = found(t);
    if (song && song.title && song.title !== t.title) out.title = song.title;
    if (song && song.artist && song.artist !== t.artist) out.artist = song.artist;
    const album = albumOf(t);
    if (album) {
      if (album.title !== t.album) out.album = album.title;
      if (album.artist && album.artist !== t.albumArtist) out.albumArtist = album.artist;
      const [disc, number] = placeOf(t, album) || [0, 0];
      if (number && number !== t.number) out.trackNumber = number;
      if (disc && disc !== t.disc) out.diskNumber = disc;
    }
    return out;
  }

  const canPick = (t) => Object.keys(changesOf(t)).length > 0;
  const picked = () => (a ? a.tracks.filter((t) => t.on && canPick(t)) : []);
  const isSure = (t) => !!found(t) && (t.reply.level === 'good' || t.folder.confirmed.has(t.id));

  /** 先幫忙勾選的歌；整個資料夾像是同一張專輯時，歸到別張的歌留給使用者決定。 */
  const suggested = (t) => isSure(t) && canPick(t) && (t.folder.shared < 0 || t.album_at === t.folder.shared);

  // ---------- 辨識 ----------
  async function run() {
    if (!a || a.running) return;
    const mine = session;
    const album = a;
    album.running = true;
    album.stop = false;
    album.halt = '';
    const queue = album.folders.flatMap((f) => f.tracks).filter((t) => !answered(t));
    render();
    const work = async () => {
      while (queue.length && !album.stop && mine === session) {
        const t = queue.shift();
        t.reply = null;
        const reply = await api().identifyTrackSoundNative(ask(t)).catch(() => ({ status: 'failed' }));
        if (mine !== session) return;
        if (STOPPERS[reply.status]) {
          album.halt = reply.status;
          album.stop = true;
          return;
        }
        t.reply = reply;
        if (t.folder.tracks.every((x) => x.reply)) await arrange(t.folder, mine);
        if (mine !== session) return;
        renderFolder(t.folder);
        renderHead();
      }
    };
    await Promise.all(Array.from({ length: AT_ONCE }, work));
    if (mine !== session) return;
    // 中途停止時，已經查到的歌也先整理出專輯
    for (const f of album.folders) if (!f.arranged && f.tracks.some(found)) await arrange(f, mine);
    if (mine !== session) return;
    album.running = false;
    render();
    a.host.changed();
  }

  async function arrange(folder, mine) {
    const res = await api().arrangeSoundAlbumsNative(folder.tracks.map(ask)).catch(() => null);
    if (mine !== session || !res) return;
    folder.albums = res.albums;
    folder.shared = res.shared == null ? -1 : res.shared;
    folder.confirmed = new Set(res.confirmed);
    folder.same = new Set();
    const each = { ...res.each };
    await preferSameCover(folder, each, mine);
    if (mine !== session) return;
    folder.arranged = true;
    for (const t of folder.tracks) {
      t.album_at = t.id in each ? each[t.id] : -1;
      if (!t.touched) t.on = suggested(t);
    }
    a.host.changed();
  }

  /** 同一首歌常收在好幾張專輯裡，封面相同的那一張最有可能。 */
  async function preferSameCover(folder, each, mine) {
    const covers = new Set(folder.tracks.map((t) => t.cover));
    const cover = covers.size === 1 ? [...covers][0] : '';
    if (!cover || folder.albums.length < 2 || a.host.isGenericCover(cover)) return;
    const some = folder.albums.map((x, i) => [x, i]).slice(0, 12);
    const same = await api().compareCoversNative({ filePath: cover }, some.map(([x]) => x.thumbUrl)).catch(() => []);
    if (mine !== session) return;
    const hits = some.filter((_, k) => same[k]);
    if (!hits.length || new Set(hits.map(([x]) => x.title.toLowerCase())).size > 2) return;
    folder.same = new Set(hits.map(([, i]) => i));
    const [best, at] = hits.reduce((x, y) => (Object.keys(y[0].places).length > Object.keys(x[0].places).length ? y : x));
    const covered = Object.keys(best.places).length;
    if (folder.shared < 0 || covered * 5 >= Object.keys(folder.albums[folder.shared].places).length * 4) {
      const before = folder.shared;
      if (folder.shared >= 0) folder.shared = at;
      for (const t of folder.tracks) if (best.places[t.id] || (before >= 0 && each[t.id] === before)) each[t.id] = at;
    }
  }

  // ---------- 畫面 ----------
  function renderHead() {
    const all = a.tracks.length;
    const done = a.tracks.filter(answered).length;
    const hits = a.tracks.filter(found).length;
    const left = all - done;
    const button = el('btnAlbumEditSound');
    button.textContent = a.running ? '停止' : (done ? (left ? '繼續辨識' : '辨識完成') : '開始辨識');
    button.disabled = (!a.running && !left) || (a.running && a.stop);
    const parts = [];
    if (a.running) parts.push(`<span class="album-edit-source-state is-busy">辨識中 ${done}/${all}</span>`);
    if (a.halt) parts.push(`<span class="album-edit-source-state is-busy">${STOPPERS[a.halt]}</span>`);
    if (done) parts.push(`<span>認出 ${hits}/${done} 首</span>`);
    if (a.code) parts.push(`<span>等待核准</span><span data-i18n-skip>${escapeXml(a.code)}</span>`);
    el('albumEditSoundStatus').innerHTML = parts.join('');
    el('btnAlbumEditSoundConnect').hidden = a.halt !== 'connect' || !!a.code;
    el('albumEditSoundCoverField').hidden = !a.tracks.some((t) => albumOf(t));
  }

  const albumText = (x, same) => `${x.title}${x.artist ? ` · ${x.artist}` : ''}${x.year ? ` · ${x.year}` : ''}${same ? ' ＝' : ''}`;

  function trackRow(t) {
    const song = found(t);
    const album = albumOf(t);
    const options = t.folder.albums
      .map((x, i) => ({ x, i }))
      .filter(({ x, i }) => x.places[t.id] || i === t.folder.shared || i === t.album_at);
    const name = text(t.title) || t.file;
    const level = song ? LEVELS[isSure(t) ? 'good' : 'maybe'] : NOTES[t.reply && t.reply.status] || '';
    const ready = canPick(t);
    return `<div class="album-edit-sound-row${song && isSure(t) ? ' is-good' : ''}" data-id="${escapeXml(t.id)}">
      <label class="album-edit-check"><input type="checkbox" data-key="on" aria-label="套用"${t.on && ready ? ' checked' : ''}${ready ? '' : ' disabled'}></label>
      <div class="album-edit-sound-name" title="${escapeXml(t.path)}" data-i18n-skip><div>${escapeXml(`${t.number ? `${t.number}. ` : ''}${name}`)}</div>${says(t.title) ? '' : `<div class="is-muted">${escapeXml(t.file)}</div>`}</div>
      <div class="album-edit-sound-name" data-i18n-skip>${song ? `<div>${escapeXml(song.title)}</div><div class="is-muted">${escapeXml(song.artist)}</div>` : ''}</div>
      ${options.length ? `<select class="album-edit-input" data-key="album" aria-label="專輯" title="${album ? escapeXml(albumText(album)) : ''}">
        <option value="-1">不變更專輯</option>${options.map(({ x, i }) => `<option value="${i}"${i === t.album_at ? ' selected' : ''} data-i18n-skip>${escapeXml(albumText(x))}</option>`).join('')}</select>` : '<span></span>'}
      <span class="album-edit-level">${level}</span></div>`;
  }

  // 「Track 3」這類曲名看不出是哪一首，另外列出檔名
  const says = (title) => !!text(title) && !/^(audio\s*)?(track|title|音軌|曲目|未知\S*|unknown\s*\w*)?[\s._-]*(no)?[\s._-]*\d*$/i.test(text(title));

  function folderHtml(f) {
    const ready = f.tracks.filter(canPick);
    const on = ready.filter((t) => t.on).length;
    const hits = f.tracks.filter(found).length;
    const shared = f.shared >= 0 ? f.albums[f.shared] : null;
    const at = new Set(f.tracks.map((t) => t.album_at));
    const whole = at.size === 1 ? [...at][0] : -1;
    const together = f.albums.map((x, i) => ({ x, i })).filter(({ x, i }) => i === f.shared || Object.keys(x.places).length >= 2);
    const thumb = whole >= 0 ? f.albums[whole] : shared;
    return `<div class="album-edit-sound-head">
      <label class="album-edit-check"><input type="checkbox" data-key="all" aria-label="全選"${ready.length && on === ready.length ? ' checked' : ''}${ready.length ? '' : ' disabled'}></label>
      ${thumb ? `<img src="${escapeXml(thumb.thumbUrl)}" alt="" hidden onload="this.hidden=false" onerror="this.remove()">` : ''}
      <div class="album-edit-sound-folder"><div title="${escapeXml(f.dir)}" data-i18n-skip>${escapeXml(f.name)}</div>
        <div class="is-muted">${f.tracks.some((t) => t.reply) ? `<span>認出 ${hits}/${f.tracks.length} 首</span>` : `<span>${f.tracks.length} 首</span>`}${thumb && f.same && f.same.has(f.albums.indexOf(thumb)) ? '<span>封面相同</span>' : ''}</div></div>
      ${together.length ? `<select class="album-edit-input" data-key="folder" aria-label="整個資料夾的專輯"><option value="${SEPARATE}"${whole < 0 ? ' selected' : ''}>各曲分別選擇</option>${together.map(({ x, i }) => `<option value="${i}"${i === whole ? ' selected' : ''} data-i18n-skip>${escapeXml(albumText(x))}</option>`).join('')}</select>` : ''}
      ${shared && a.folders.length === 1 && !a.running ? `<button type="button" class="btn btn-secondary btn-compact" data-key="whole" title="連同製作人員、廠牌等資料帶入整張專輯"${a.loading ? ' disabled' : ''}>${a.loading ? '讀取中' : '帶入整張'}</button>` : ''}
    </div>${f.tracks.map(trackRow).join('')}`;
  }

  function renderFolder(f) {
    const box = el('albumEditSoundList').querySelector(`[data-folder="${a.folders.indexOf(f)}"]`);
    if (box) box.innerHTML = folderHtml(f);
  }

  function render() {
    renderHead();
    const shown = a.running || a.tracks.some((t) => t.reply);
    el('albumEditSoundList').innerHTML = shown ? a.folders.map((f, i) => `<div class="album-edit-sound-group" data-folder="${i}">${folderHtml(f)}</div>`).join('') : '';
  }

  // ---------- 連結 AcoustID 帳號 ----------
  async function connect() {
    const mine = session;
    const album = a;
    let request;
    try {
      request = await api().connectAcoustIdNative();
    } catch (err) {
      if (mine === session) album.host.status(String(err).includes('BUSY') ? 'AcoustID 忙碌中，請稍後再試' : '無法連線到 AcoustID');
      return;
    }
    if (mine !== session) return;
    album.code = request.code;
    renderHead();
    api().openExternal(request.url);
    const until = Date.now() + 15 * 60 * 1000;
    while (mine === session && Date.now() < until) {
      await new Promise((r) => setTimeout(r, 4000));
      if (mine !== session) return;
      const state = await api().acoustIdConnectionNative().catch(() => 'unknown');
      if (mine !== session) return;
      if (state === 'approved') {
        album.code = '';
        run();
        return;
      }
      if (state === 'none') break;
    }
    if (mine !== session) return;
    album.code = '';
    renderHead();
    album.host.status('AcoustID 帳號尚未連結');
  }

  // ---------- 儲存 ----------
  /** 同一張專輯的歌一起儲存。每組回傳 { payload, releaseId, groupId }。 */
  function groups() {
    const out = new Map();
    for (const t of picked()) {
      const album = albumOf(t);
      const key = album ? `${album.groupId}|${album.releaseId}` : '';
      let g = out.get(key);
      if (!g) {
        g = { payload: { trackIds: [], tracks: [], credits: [] }, releaseId: album ? album.releaseId : '', groupId: album ? album.groupId : '', keepCover: !!album && t.folder.same.has(t.album_at) };
        if (album) {
          g.payload.album = album.title;
          if (album.artist) g.payload.albumArtist = album.artist;
          if (Number(album.year) >= 1900) g.payload.year = Number(album.year);
        }
        out.set(key, g);
      }
      const { title, artist, trackNumber, diskNumber } = changesOf(t);
      g.payload.trackIds.push(t.id);
      if (/^https?:/.test(t.cover) && !/\/cover\?/.test(t.cover)) g.payload.shownCover = t.cover;
      const edit = Object.fromEntries(Object.entries({ id: t.id, title, artist, trackNumber, diskNumber }).filter(([, v]) => v !== undefined));
      if (Object.keys(edit).length > 1) g.payload.tracks.push(edit);
    }
    return [...out.values()];
  }

  async function save(onSaved, onProgress) {
    const all = groups();
    const covers = el('albumEditSoundCover').checked;
    let done = 0;
    for (const g of all) {
      onProgress(++done, all.length);
      if (covers && g.groupId && !g.keepCover) {
        g.payload.coverUrl = (await api().soundAlbumCoverNative(g.releaseId, g.groupId).catch(() => '')) || null;
      }
      let res;
      try {
        res = await api().updateAlbumMetadata(g.payload);
      } catch (err) {
        if (!g.payload.coverUrl) throw err;
        // 封面下載失敗不該擋下其他資料
        g.payload.coverUrl = null;
        res = await api().updateAlbumMetadata(g.payload);
      }
      onSaved(g.payload, res || {});
    }
  }

  // ---------- 開啟、關閉 ----------
  function open(tracks, host) {
    bind();
    session++;
    const folders = new Map();
    const rows = tracks.map((t) => {
      const path = String(t.path || '');
      const cut = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
      const dir = path.slice(0, Math.max(cut, 0));
      if (!folders.has(dir)) folders.set(dir, { dir, name: dir.split(/[\\/]/).slice(-2).join(' / ') || dir, tracks: [], albums: [], shared: -1, confirmed: new Set(), same: new Set(), arranged: false });
      const row = { ...t, path, file: path.slice(cut + 1), folder: folders.get(dir), reply: null, on: false, touched: false, album_at: -1 };
      row.folder.tracks.push(row);
      return row;
    });
    a = { tracks: rows, folders: [...folders.values()], host, running: false, stop: false, halt: '', code: '', loading: false };
    el('albumEditSoundCover').checked = true;
    render();
  }

  function close() {
    session++;
    a = null;
    el('albumEditSoundList').innerHTML = '';
  }

  /** 改為整張帶入時，逐首的勾選就不再套用。 */
  function clearPicks() {
    if (!a) return;
    a.tracks.forEach((t) => { t.on = false; t.touched = true; });
    render();
    a.host.changed();
  }

  async function useWhole(folder) {
    const mine = session;
    a.loading = true;
    render();
    const album = folder.albums[folder.shared];
    const ok = await a.host.useRelease(album.releaseId, album.title, album.places);
    if (mine !== session) return;
    a.loading = false;
    if (ok) clearPicks(); else render();
  }

  function bind() {
    if (bound) return;
    bound = true;
    el('btnAlbumEditSound').addEventListener('click', () => {
      if (a.running) { a.stop = true; renderHead(); } else run();
    });
    el('btnAlbumEditSoundConnect').addEventListener('click', connect);
    const box = el('albumEditSoundList');
    const folderOf = (node) => a.folders[Number(node.closest('[data-folder]').dataset.folder)];
    box.addEventListener('change', (e) => {
      const key = e.target.dataset.key;
      if (!key) return;
      const folder = folderOf(e.target);
      const row = e.target.closest('[data-id]');
      const t = row && a.tracks.find((x) => x.id === row.dataset.id);
      if (key === 'on') {
        t.on = e.target.checked;
        t.touched = true;
      } else if (key === 'album') {
        t.album_at = Number(e.target.value);
        t.on = canPick(t);
        t.touched = true;
      } else if (key === 'all') {
        folder.tracks.forEach((x) => { x.on = e.target.checked && canPick(x); x.touched = true; });
      } else if (key === 'folder' && e.target.value !== SEPARATE) {
        folder.tracks.forEach((x) => { x.album_at = Number(e.target.value); if (!x.touched) x.on = isSure(x) && canPick(x); });
      }
      renderFolder(folder);
      const again = box.querySelector(`[data-folder="${a.folders.indexOf(folder)}"] ${t ? `[data-id="${CSS.escape(t.id)}"] ` : ''}[data-key="${key}"]`);
      if (again) again.focus();
      a.host.changed();
    });
    box.addEventListener('click', (e) => {
      if (e.target.dataset.key === 'whole' && !a.loading) useWhole(folderOf(e.target));
    });
  }

  window.albumSound = { open, close, save, clearPicks, count: () => picked().length };
})();
