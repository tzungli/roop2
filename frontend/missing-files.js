// 搬移、改名或刪除的檔案（由 Rust 掃描時判斷，見 crates/roo-library/src/missing.rs）。
// 搬移的歌曲保留原來的 id，只有路徑改變；最愛、播放清單、播放紀錄與佇列另外存了路徑，在這裡一起更新。
(function () {
  'use strict';

  let missingIds = new Set();

  const pathKey = (p) => String(p || '').trim().replace(/\\/g, '/').toLowerCase();

  function isMissingTrack(track) {
    return !!track && missingIds.size > 0 && !track.isTidal && !track.isKkbox && missingIds.has(String(track.id));
  }

  function setMissing(ids) {
    if (Array.isArray(ids)) missingIds = new Set(ids.map(String));
  }

  // 每首歌只改一次：a 改名成 b、b 又改名成 a 時才不會改回去
  function pathUpdater(moved) {
    const to = new Map(moved.map(m => [pathKey(m.from), m.to]));
    const done = new WeakMap();
    const update = (track) => {
      if (!track || typeof track !== 'object') return false;
      if (done.has(track)) return done.get(track);
      const next = to.get(pathKey(track.filePath || track.path));
      done.set(track, !!next);
      if (!next) return false;
      if (track.filePath) track.filePath = next;
      if (track.path) track.path = next;
      if (track.fileName) track.fileName = next.split(/[\\/]/).pop();
      return true;
    };
    update.key = (key) => {
      const bare = pathKey(key);
      const isLocal = bare.startsWith('local_');
      const next = to.get(isLocal ? bare.slice(6) : bare);
      return next ? `${isLocal ? 'local_' : ''}${pathKey(next)}` : null;
    };
    return update;
  }

  const updateAll = (tracks, update) =>
    (Array.isArray(tracks) ? tracks : []).reduce((changed, t) => update(t) || changed, false);

  function followMovedFiles(moved) {
    if (!Array.isArray(moved) || moved.length === 0) return;
    const update = pathUpdater(moved);

    updateAll(state.tracks, update);
    let queueChanged = updateAll(state.queue, update);
    for (const z of Object.values(state.zones || {})) queueChanged = updateAll(z && z.queue, update) || queueChanged;
    for (const entry of _queueUndoStack) updateAll(entry && entry.queue, update);
    if (queueChanged) schedulePersistPlaybackState();

    const history = getPlaybackHistory();
    if (updateAll(history, update)) {
      try { localStorage.setItem('rooplayer_playback_history', JSON.stringify(history)); } catch (_) {}
    }

    const playlists = getPlaylists();
    if (playlists.reduce((changed, p) => updateAll(p && p.items, update) || changed, false)) persistPlaylists(playlists);

    let favChanged = false;
    const newKeys = new Map();
    state.favorites.tracks = state.favorites.tracks.map((key) => {
      const next = update.key(key);
      if (!next) return key;
      newKeys.set(String(key).toLowerCase().replace(/\\/g, '/'), next);
      favChanged = true;
      return next;
    });
    const renamed = [...newKeys].map(([from, to]) => [from, to, favoriteTrackSnapshots.get(from)]);
    renamed.forEach(([from]) => favoriteTrackSnapshots.delete(from));
    renamed.forEach(([, to, snap]) => { if (snap) favoriteTrackSnapshots.set(to, snap); });
    favChanged = updateAll([...favoriteTrackSnapshots.values()], update) || favChanged;
    for (const album of favoriteAlbumSnapshots.values()) favChanged = updateAll(album && album.tracks, update) || favChanged;
    if (favChanged) saveFavorites();
  }

  // 掃描完成後、把結果併入曲庫之前呼叫
  function applyScan(result) {
    if (!result) return;
    followMovedFiles(result.moved);
    setMissing(result.missing);
    if (result.moved && result.moved.length > 0) showToast(`已接回 ${result.moved.length} 首搬移或改名的歌曲`);
  }

  const missingTracks = () => (missingIds.size ? (state.tracks || []).filter(isMissingTrack) : []);

  function refreshButtons() {
    const show = missingTracks().length > 0;
    document.querySelectorAll('[data-clear-missing]').forEach((btn) => { btn.style.display = show ? '' : 'none'; });
  }

  async function clearMissing() {
    const count = missingTracks().length;
    if (!count || !window.electronAPI || !window.electronAPI.removeMissingTracks) return;
    if (!(await showAppConfirm({
      title: '清除找不到的歌曲',
      message: `有 ${count} 首歌曲找不到檔案。確定要從曲庫移除嗎？`,
      confirmText: '移除',
      danger: true
    }))) return;
    try {
      const result = await window.electronAPI.removeMissingTracks();
      if (!result || !Array.isArray(result.tracks)) return;
      setMissing(result.missing);
      const streaming = (state.tracks || []).filter(t => t.isTidal || t.isKkbox);
      const tracks = appendMissingTracks(result.tracks, streaming, t => t.id);
      state.tracks = tracks;
      rebuildLibraryCollections(tracks.length === result.tracks.length ? result.catalog : null);
      renderAll();
      const left = missingIds.size;
      showToast(left
        ? `已移除 ${result.removed} 首，${left} 首所在的硬碟或網路資料夾沒有連線，予以保留`
        : `已移除 ${result.removed} 首找不到的歌曲`);
    } catch (err) {
      showToast(`❌ 清除失敗：${(err && err.message) || err}`);
    }
  }

  document.addEventListener('click', (e) => {
    if (e.target.closest && e.target.closest('[data-clear-missing]')) clearMissing();
  });

  window.isMissingTrack = isMissingTrack;
  window.RooMissingFiles = { applyScan, setMissing, refreshButtons };
})();
