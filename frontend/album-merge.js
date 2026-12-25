/* 合併專輯：找出被拆成好幾張的專輯、手動選取合併、預覽，以及拆開（規則見 crates/roo-library/src/album_merge.rs）。
 * 評分、最愛與稍後聆聽以專輯名稱為鍵存在前端，合併時交給合併紀錄保管，拆開時還給原本的專輯。 */
(function () {
  'use strict';

  const api = () => window.electronAPI || {};
  const el = (id) => document.getElementById(id);
  const text = (v) => String(v ?? '').trim();
  const coverOf = (album, px = 256) => formatCoverSrc(album.cover, px) || createSvgCover(album.title, album.artist, '#27272a', '#09090b');

  /** 建議清單：{ key, complete, title, checked, discs: [{ album, number, size }] } */
  let groups = [];
  let draft = null;
  let busy = false;
  let loadSeq = 0;
  /** 選取模式中選到的專輯；null 表示沒有在選取。以第一首歌的 id 當鍵，重新繪製後仍認得。 */
  let picked = null;

  const isLocalAlbum = (a) => !!(a && !a.isTidal && Array.isArray(a.tracks) && a.tracks.length && a.tracks.every((t) => t && t.id && !t.isTidal));
  const mergeIdOf = (a) => (isLocalAlbum(a) && a.tracks[0].mergeId) || '';
  const albumId = (a) => String(a.tracks[0].id);
  const discNumbers = (a) => [...new Set(a.tracks.map((t) => Number(t.discNumber || t.diskNumber) || 1))].sort((x, y) => x - y);
  const toDisc = (album, number) => ({ album, number, size: discNumbers(album).length });
  const songCount = (discs) => discs.reduce((n, d) => n + d.album.tracks.length, 0);

  function albumsByTrack() {
    const map = new Map();
    for (const a of state.albums || []) if (isLocalAlbum(a)) for (const t of a.tracks) map.set(String(t.id), a);
    return map;
  }

  // ---------- 評分、最愛與稍後聆聽 ----------
  function readMark(album) {
    const later = getListenLaterAlbums().find((i) => i && i.key === getListenLaterKey(album));
    return { title: album.title, artist: album.artist, stars: getAlbumRating(album), favorite: isAlbumFavorite(album), later: later || null };
  }

  const hasMark = (m) => !!(m && (m.stars || m.favorite || m.later));

  function clearMark(album) {
    if (getAlbumRating(album)) setAlbumRating(album, 0);
    const later = getListenLaterAlbums();
    const key = getListenLaterKey(album);
    if (later.some((i) => i && i.key === key)) saveListenLaterAlbums(later.filter((i) => i && i.key !== key));
    if (isAlbumFavorite(album)) {
      const fav = getAlbumKey(album);
      state.favorites.albums = state.favorites.albums.filter((k) => String(k).toLowerCase() !== fav);
      favoriteAlbumSnapshots.delete(fav);
      saveFavorites();
    }
  }

  function setMark(album, mark) {
    if (mark.stars && !getAlbumRating(album)) setAlbumRating(album, mark.stars);
    const key = getListenLaterKey(album);
    const later = getListenLaterAlbums();
    if (mark.later && !later.some((i) => i && i.key === key)) {
      saveListenLaterAlbums([{ ...mark.later, key, id: album.id, title: album.title, artist: album.artist, coverUrl: album.cover || '' }, ...later]);
    }
    if (mark.favorite && !isAlbumFavorite(album)) {
      const fav = getAlbumKey(album);
      state.favorites.albums = [...state.favorites.albums, fav];
      favoriteAlbumSnapshots.set(fav, { title: album.title, artist: album.artist, year: album.year || '', cover: album.cover || '', tracksCount: album.tracks.length, tracks: album.tracks });
      saveFavorites();
    }
  }

  // ---------- 合併與拆開 ----------
  /** 把 Rust 回傳的曲目內容套到畫面上的同一批歌，佇列中的也一起改。 */
  function applyTracks(tracks) {
    const byId = new Map(tracks.map((t) => [String(t.id), t]));
    const done = new Set();
    const update = (t) => {
      const now = t && !t.isTidal && byId.get(String(t.id));
      if (!now || done.has(t)) return;
      done.add(t);
      Object.assign(t, { album: now.album, albumArtist: now.albumArtist, year: now.year ?? null, date: null, cover: now.cover || '', coverPath: now.cover || '', trackNumber: now.trackNumber ?? null, diskNumber: now.diskNumber ?? null });
      if ('discNumber' in t) t.discNumber = t.diskNumber;
      if (now.mergeId) t.mergeId = now.mergeId;
      else delete t.mergeId;
    };
    (state.tracks || []).forEach(update);
    (state.queue || []).forEach(update);
    for (const z of Object.values(state.zones || {})) ((z && z.queue) || []).forEach(update);
    const current = state.queue[state.currentTrackIndex];
    if (current && !current.isTidal && byId.has(String(current.id))) {
      update(current);
      refreshPlayerAfterAlbumEdit(current);
    }
  }

  async function refreshLibrary(tracks) {
    applyTracks(tracks);
    rebuildLibraryCollections();
    await refreshGenreClasses();
  }

  const ERRORS = { INVALID: '請輸入專輯名稱與藝術家', NOT_FOUND: '找不到這些專輯，請重新整理曲庫' };
  const failed = (what, err) => {
    const message = String((err && err.message) || err);
    showToast(`${what}失敗：${ERRORS[message] || message}`);
  };

  /** plans：[{ title, artist, year, coverDisc, stars, discs }]。全部成功或全部不動。 */
  async function mergeAll(plans) {
    const jobs = plans.map((p) => {
      const albums = p.discs.map((d) => d.album);
      const marks = albums.map(readMark);
      const later = marks.find((m) => m.later);
      return {
        albums,
        mark: { stars: p.stars ?? Math.max(...marks.map((m) => m.stars)), favorite: marks.some((m) => m.favorite), later: later ? later.later : null },
        request: {
          title: text(p.title), artist: text(p.artist), year: Number(p.year) || null, coverDisc: p.coverDisc || 0,
          discs: p.discs.map((d) => ({ trackIds: d.album.tracks.map((t) => String(t.id)), number: d.number })),
          // 已經合併過的專輯，原本各張的標記早就保管好了
          marks: marks.filter((m, i) => hasMark(m) && !mergeIdOf(albums[i])),
        },
      };
    });
    const res = await api().mergeAlbumsNative(jobs.map((j) => j.request));
    jobs.forEach((j) => j.albums.forEach(clearMark));
    await refreshLibrary(res.tracks);
    const byMerge = new Map((state.albums || []).filter(mergeIdOf).map((a) => [mergeIdOf(a), a]));
    const merged = res.ids.map((id) => byMerge.get(id));
    merged.forEach((album, i) => { if (album) setMark(album, jobs[i].mark); });
    renderAll();
    return merged;
  }

  async function split(album) {
    const id = mergeIdOf(album);
    if (!id || busy) return;
    const ok = await showAppConfirm({ title: '拆開專輯', message: `要把《${album.title}》拆回原本的 ${discNumbers(album).length} 張專輯嗎？`, confirmText: '拆開' });
    if (!ok) return;
    busy = true;
    try {
      const ids = new Set(album.tracks.map((t) => String(t.id)));
      const res = await api().splitAlbumNative(id);
      clearMark(album);
      await refreshLibrary(res.tracks);
      const single = (state.albums || []).filter((a) => isLocalAlbum(a) && a.tracks.some((t) => ids.has(String(t.id))));
      for (const mark of res.marks) {
        const key = getAlbumKey(mark);
        const own = single.find((a) => getAlbumKey(a) === key);
        if (own) setMark(own, mark);
      }
      renderAll();
      if (state.currentView === 'albumDetail' && state.activeAlbumDetail === album && single[0]) openAlbumDetail(single[0], { replace: true });
      if (state.currentView === 'albumMerge') load();
      showToast(`已拆成 ${single.length} 張專輯`);
    } catch (err) {
      failed('拆開專輯', err);
    } finally {
      busy = false;
    }
  }

  // ---------- 建議頁 ----------
  async function load() {
    if (!api().getMergeSuggestionsNative) return;
    const seq = ++loadSeq;
    const list = el('albumMergeList');
    if (!groups.length) list.innerHTML = '<div class="album-merge-loading"><span class="spinner"></span></div>';
    const found = await api().getMergeSuggestionsNative().catch((err) => { failed('尋找專輯', err); return []; });
    if (seq !== loadSeq) return;
    const byTrack = albumsByTrack();
    const before = new Map(groups.map((g) => [g.key, g.checked]));
    groups = found.map((g) => ({
      ...g,
      checked: before.get(g.key) ?? g.complete,
      discs: g.discs.map((d) => ({ album: byTrack.get(String(d.trackId)), number: d.number })).filter((d) => d.album).map((d) => toDisc(d.album, d.number)),
    })).filter((g) => new Set(g.discs.map((d) => d.album)).size > 1);
    render();
  }

  function open() {
    navigateTo('albumMerge');
    load();
  }

  function row(group) {
    const node = document.createElement('div');
    node.className = 'album-merge-row';
    node._group = group;
    const artists = [...new Set(group.discs.map((d) => d.album.artist))];
    node.innerHTML = `
      <label class="album-merge-check"><input type="checkbox" ${group.checked ? 'checked' : ''} aria-label="選取"></label>
      <div class="album-merge-covers">${group.discs.slice(0, 4).map((d) => `<img src="${escapeXml(coverOf(d.album))}" alt="" loading="lazy" decoding="async">`).join('')}</div>
      <div class="album-merge-main">
        <div class="album-merge-title" data-i18n-skip>${escapeXml(group.title)}</div>
        <div class="album-merge-sub" data-i18n-skip>${escapeXml(artists.slice(0, 2).join('、'))}</div>
        <div class="album-merge-sub"><span>${group.discs.length} 張</span><span>${songCount(group.discs)} 首</span></div>
      </div>
      <div class="album-merge-names" data-i18n-skip>${group.discs.map((d) => `<div><span class="album-merge-number">${d.number}</span><span>${escapeXml(d.album.title)}</span></div>`).join('')}</div>
      <div class="album-merge-actions">
        <button type="button" class="btn btn-primary btn-compact" data-do="preview">預覽</button>
        <button type="button" class="btn btn-secondary btn-compact" data-do="dismiss">不是同一張</button>
      </div>`;
    node.querySelector('input').addEventListener('change', (e) => { group.checked = e.target.checked; renderHead(); });
    node.querySelector('[data-do="preview"]').addEventListener('click', () => openPreview(group.discs, group.title));
    node.querySelector('[data-do="dismiss"]').addEventListener('click', () => dismiss(group));
    return node;
  }

  function renderHead() {
    const ticked = groups.filter((g) => g.checked).length;
    el('albumMergeCount').textContent = groups.length ? `共 ${groups.length} 組` : '';
    const all = el('btnAlbumMergeAll');
    all.textContent = busy ? '合併中…' : `合併勾選的 ${ticked} 組`;
    all.disabled = !ticked || busy;
    all.style.display = groups.length ? '' : 'none';
    const complete = groups.filter((g) => g.complete).length;
    const tick = el('btnAlbumMergeTick');
    tick.textContent = ticked ? '全部取消勾選' : `勾選碟片齊全的 ${complete} 組`;
    tick.disabled = busy;
    tick.style.display = ticked || complete ? '' : 'none';
  }

  /** 有勾選時全部取消；都沒勾時勾回碟片齊全的組，需要確認的仍由使用者自己勾。 */
  function toggleTicks() {
    const none = !groups.some((g) => g.checked);
    groups.forEach((g) => { g.checked = none && g.complete; });
    document.querySelectorAll('#albumMergeList .album-merge-row').forEach((n) => { n.querySelector('input').checked = n._group.checked; });
    renderHead();
  }

  function render() {
    renderHead();
    const list = el('albumMergeList');
    list.innerHTML = '';
    const section = (title, items) => {
      if (!items.length) return;
      const head = document.createElement('h2');
      head.className = 'album-merge-section';
      head.textContent = title;
      list.append(head, ...items.map(row));
    };
    section('碟片齊全', groups.filter((g) => g.complete));
    section('需要確認', groups.filter((g) => !g.complete));
    if (!groups.length) list.innerHTML = '<div class="empty-hint">沒有找到被拆開的專輯</div>';
  }

  async function dismiss(group) {
    try {
      await api().dismissMergeNative(group.key);
      groups = groups.filter((g) => g !== group);
      render();
    } catch (err) {
      failed('儲存', err);
    }
  }

  const ratingsOf = (discs) => [...new Set(discs.map((d) => getAlbumRating(d.album)).filter(Boolean))].sort();

  async function mergeTicked() {
    const ticked = groups.filter((g) => g.checked);
    // 評分不同時由使用者決定，留給預覽
    const plain = ticked.filter((g) => ratingsOf(g.discs).length < 2);
    const left = ticked.length - plain.length;
    if (busy || !ticked.length) return;
    if (!plain.length) return void showToast(`${left} 組的評分不同，請用預覽個別確認`);
    const ok = await showAppConfirm({ title: '合併專輯', message: `要合併勾選的 ${plain.length} 組專輯嗎？`, confirmText: '合併' });
    if (!ok) return;
    busy = true;
    renderHead();
    try {
      await mergeAll(plain.map((g) => ({ title: g.title, artist: g.discs[0].album.artist, year: g.discs[0].album.year, coverDisc: 0, discs: g.discs })));
      showToast(left ? `已合併 ${plain.length} 組，${left} 組的評分不同，請用預覽個別確認` : `已合併 ${plain.length} 組專輯`);
    } catch (err) {
      failed('合併專輯', err);
    } finally {
      busy = false;
      load();
    }
  }

  // ---------- 預覽 ----------
  function openPreview(discs, title) {
    const first = discs[0].album;
    const stars = ratingsOf(discs);
    draft = {
      title, artist: first.artist, year: first.year || '', cover: first, discs: discs.map((d) => ({ ...d })),
      numbers: discs.map((d) => d.number), ratings: stars, stars: stars[stars.length - 1] || 0,
    };
    for (const key of ['title', 'artist', 'year']) el(`albumMerge${capitalize(key)}`).value = draft[key];
    el('albumMergeModal').style.display = 'flex';
    renderPreview();
    el('albumMergeTitle').focus();
  }

  function closePreview() {
    el('albumMergeModal').style.display = 'none';
    draft = null;
  }

  /** 調換順序時號碼留在原位；一張裡面本來就有好幾片時佔用好幾個號碼。 */
  function renumber() {
    let next = 1;
    draft.discs.forEach((d, i) => {
      d.number = Math.max(next, draft.numbers[i]);
      next = d.number + d.size;
    });
  }

  function renderPreview() {
    renumber();
    el('albumMergeCover').src = coverOf(draft.cover, 360);
    const rating = el('albumMergeRating');
    rating.style.display = draft.ratings.length > 1 ? '' : 'none';
    el('albumMergeRatingChoices').innerHTML = draft.ratings.map((n) => `<button type="button" class="btn btn-compact ${n === draft.stars ? 'btn-primary' : 'btn-secondary'}" data-stars="${n}" aria-pressed="${n === draft.stars}">${n} ★</button>`).join('');
    const list = el('albumMergeDiscs');
    list.innerHTML = '';
    draft.discs.forEach((d, i) => {
      const node = document.createElement('div');
      node.className = 'album-merge-disc';
      const last = d.number + d.size - 1;
      node.innerHTML = `
        <span class="album-merge-number">${last > d.number ? `${d.number}–${last}` : d.number}</span>
        <button type="button" class="album-merge-pick ${d.album === draft.cover ? 'is-chosen' : ''}" data-do="cover" title="使用這張封面" aria-label="使用這張封面" aria-pressed="${d.album === draft.cover}"><img src="${escapeXml(coverOf(d.album))}" alt=""></button>
        <div class="album-merge-main">
          <div class="album-merge-title" data-i18n-skip>${escapeXml(d.album.title)}</div>
          <div class="album-merge-sub"><span data-i18n-skip>${escapeXml(d.album.artist)}</span><span>${d.album.tracks.length} 首</span></div>
        </div>
        <button type="button" class="btn btn-secondary btn-compact" data-do="up" title="上移" aria-label="上移" ${i ? '' : 'disabled'}>↑</button>
        <button type="button" class="btn btn-secondary btn-compact" data-do="down" title="下移" aria-label="下移" ${i < draft.discs.length - 1 ? '' : 'disabled'}>↓</button>
        <button type="button" class="btn btn-secondary btn-compact" data-do="remove" title="移除" aria-label="移除" ${draft.discs.length > 2 ? '' : 'disabled'}>✕</button>`;
      node.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-do]');
        if (btn) change(btn.dataset.do, i);
      });
      list.appendChild(node);
    });
  }

  function change(what, i) {
    const { discs } = draft;
    if (what === 'cover') draft.cover = discs[i].album;
    else if (what === 'remove') {
      const [gone] = discs.splice(i, 1);
      draft.numbers.splice(i, 1);
      if (draft.cover === gone.album) draft.cover = discs[0].album;
      draft.ratings = ratingsOf(discs);
      if (!draft.ratings.includes(draft.stars)) draft.stars = draft.ratings[draft.ratings.length - 1] || 0;
    } else {
      const to = what === 'up' ? i - 1 : i + 1;
      [discs[i], discs[to]] = [discs[to], discs[i]];
    }
    renderPreview();
    const row = el('albumMergeDiscs').children[what === 'up' ? i - 1 : what === 'down' ? i + 1 : Math.min(i, discs.length - 1)];
    const again = row && (row.querySelector(`[data-do="${what}"]:not(:disabled)`) || row.querySelector('button:not(:disabled)'));
    if (again) again.focus();
  }

  async function mergeDraft() {
    if (busy || !draft) return;
    const title = text(el('albumMergeTitle').value);
    const artist = text(el('albumMergeArtist').value);
    const year = text(el('albumMergeYear').value);
    if (!title || !artist) return void showToast(ERRORS.INVALID);
    if (year && !/^(19|20)\d\d$|^2100$/.test(year)) return void showToast('發行年份須為 1900 至 2100 之間的整數');
    busy = true;
    el('btnAlbumMergeSave').disabled = true;
    const manual = !!picked;
    try {
      const { discs, cover, stars } = draft;
      const [album] = await mergeAll([{ title, artist, year, coverDisc: discs.findIndex((d) => d.album === cover), stars, discs }]);
      closePreview();
      if (manual) setPicking(null);
      if (state.currentView === 'albumMerge') load();
      else if (album) openAlbumDetail(album);
      showToast(`已合併成《${title}》`);
    } catch (err) {
      failed('合併專輯', err);
    } finally {
      busy = false;
      el('btnAlbumMergeSave').disabled = false;
    }
  }

  // ---------- 手動選取 ----------
  function setPicking(next) {
    picked = next;
    document.body.classList.toggle('album-picking', !!picked);
    renderPicking();
  }

  function renderPicking() {
    document.querySelectorAll('.album-card').forEach((c) => c.classList.toggle('is-picked', isPicked(c._album)));
    if (!picked) return;
    el('albumPickCount').textContent = `已選 ${picked.size} 張專輯`;
    el('btnAlbumPickMerge').disabled = picked.size < 2;
  }

  const isPicked = (album) => !!(picked && isLocalAlbum(album) && picked.has(albumId(album)));

  function pick(album) {
    if (!isLocalAlbum(album)) return void showToast('只能合併本機專輯');
    if (!picked) setPicking(new Map());
    const id = albumId(album);
    if (!picked.delete(id)) picked.set(id, album);
    renderPicking();
  }

  /** 標題裡有碟片編號就照編號，否則照選取的順序。 */
  function mergePicked() {
    const byTrack = albumsByTrack();
    const albums = [...new Set([...picked.keys()].map((id) => byTrack.get(id)).filter(Boolean))];
    if (albums.length < 2) return void showToast(ERRORS.NOT_FOUND);
    api().getDiscMarksNative(albums.map((a) => a.title)).then((marks) => {
      let discs = albums.map((album, i) => ({ ...toDisc(album, mergeIdOf(album) ? discNumbers(album)[0] : marks[i].number || 0), base: marks[i].title }));
      if (discs.every((d) => d.number)) discs = discs.sort((a, b) => a.number - b.number);
      openPreview(discs, discs[0].base);
    }).catch((err) => failed('合併專輯', err));
  }

  // 選取模式中，點封面只選取，不開啟專輯
  document.addEventListener('click', (e) => {
    const card = picked && e.target.closest && e.target.closest('.album-card');
    if (!card || !card._album) return;
    e.preventDefault();
    e.stopPropagation();
    pick(card._album);
  }, true);

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && draft && !busy) {
      e.stopPropagation();
      closePreview();
    } else if (picked && !draft && e.key === 'Enter' && document.activeElement && document.activeElement.matches('.album-card')) {
      e.preventDefault();
      e.stopPropagation();
      pick(document.activeElement._album);
    } else if (e.key === 'Escape' && picked && !draft) setPicking(null);
  }, true);

  el('btnOpenAlbumMerge').addEventListener('click', open);
  el('btnAlbumMergeAll').addEventListener('click', mergeTicked);
  el('btnAlbumMergeTick').addEventListener('click', toggleTicks);
  el('btnAlbumMergePick').addEventListener('click', () => {
    setPicking(new Map());
    navigateTo('albums');
    document.querySelector('#albumFilters .pill[data-filter="local"]').click();
  });
  el('btnAlbumPickMerge').addEventListener('click', mergePicked);
  el('btnAlbumPickCancel').addEventListener('click', () => setPicking(null));
  el('btnAlbumMergeSave').addEventListener('click', mergeDraft);
  for (const id of ['btnAlbumMergeCancel', 'btnCloseAlbumMerge']) el(id).addEventListener('click', () => { if (!busy) closePreview(); });
  el('albumMergeModal').addEventListener('pointerdown', (e) => { if (e.target === el('albumMergeModal') && !busy) closePreview(); });
  el('albumMergeRatingChoices').addEventListener('click', (e) => {
    const btn = e.target.closest('[data-stars]');
    if (!btn) return;
    draft.stars = Number(btn.dataset.stars);
    renderPreview();
  });
  el('btnSplitAlbumDetail').addEventListener('click', () => split(state.activeAlbumDetail));

  window.RooAlbumMerge = { load, isPicked, mergeIdOf, pick, split };
})();
