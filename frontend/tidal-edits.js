/* 使用者改過的 TIDAL 專輯：TIDAL 傳來的專輯與曲目在顯示、播放之前換成改過的內容。
   修改本身存在資料庫（tidal_edit），這裡只留一份對照。 */
(function () {
  'use strict';

  const byTrack = new Map();   // 曲目 id → 改過的欄位
  const byAlbum = new Map();   // TIDAL 專輯 id → 專輯名稱與藝術家
  const albums = new Set();    // 改過任何內容的專輯

  const albumIdOf = (a) => String((a && (a.tidalId || a.tidalAlbumId)) || '').replace(/^tidal_(?:album_)?/, '');
  const trackIdOf = (t) => String((t && t.id) || '');

  async function load() {
    const api = window.electronAPI;
    if (!api || !api.kvCacheGetAllNative) return;
    const [tracks, edited] = await Promise.all(['tidal_edit', 'tidal_edit_album'].map((ns) => api.kvCacheGetAllNative(ns).catch(() => null)));
    if (!tracks || !edited) return;
    byTrack.clear();
    byAlbum.clear();
    albums.clear();
    for (const [id, raw] of Object.entries(tracks)) {
      let entry;
      try { entry = JSON.parse(raw); } catch (_) { continue; }
      const now = Object.fromEntries(Object.entries(entry.fields || {}).map(([k, c]) => [k, c.now]));
      byTrack.set(id, now);
      const names = byAlbum.get(entry.albumId) || {};
      if (now.album) names.title = now.album;
      if (now.albumArtist) names.artist = now.albumArtist;
      byAlbum.set(entry.albumId, names);
    }
    for (const key of Object.keys(edited)) albums.add(key.replace(/^tidal:/, ''));
  }

  const has = (album) => !!(album && album.isTidal && albums.has(albumIdOf(album)));

  /** 只有音樂庫裡的曲目會換；always 用在正要加入音樂庫的曲目。 */
  function track(t, always = false) {
    const now = t && t.isTidal && byTrack.get(trackIdOf(t));
    if (!now || !(always || getLibraryIndex().tracksById.has(trackIdOf(t)))) return t;
    const next = { ...t, ...now };
    if ('diskNumber' in now) next.discNumber = now.diskNumber;
    if ('year' in now) next.date = null;
    // 音樂庫自己的曲目已經是改過的，維持同一個物件
    return Object.keys(now).every((k) => (t[k] || null) === (now[k] || null)) ? t : next;
  }

  function trackList(list, always = false) {
    return byTrack.size && Array.isArray(list) ? list.map((t) => track(t, always)) : list;
  }

  const libraryAlbum = (id) => (state.albums || []).find((a) => a && a.isTidal && albumIdOf(a) === id);

  function album(a) {
    if (!has(a)) return a;
    const own = libraryAlbum(albumIdOf(a));
    if (!own || own === a) return a;
    const out = { ...a, tracks: trackList(a.tracks) };
    for (const key of ['title', 'artist', 'year', 'cover', 'genre', 'subGenre', 'label']) out[key] = own[key];
    out.date = own.date || null;
    return out;
  }

  /** 最愛以專輯名稱和藝術家為鍵，同一張 TIDAL 專輯不論從哪裡開啟都要用同一組名稱。 */
  function names(a) {
    const now = a && a.isTidal && byAlbum.get(albumIdOf(a));
    return now ? { title: now.title || a.title, artist: now.artist || a.artist } : a;
  }

  const whole = (res) => (res && res.album ? { ...res, album: album(res.album), tracks: trackList(res.tracks) } : res);
  const albumList = (list) => (albums.size && Array.isArray(list) ? list.map(album) : list);
  const ANSWERS = {
    getAlbum: whole, getAlbumItemsOnly: whole, getFavoriteAlbums: albumList, getAllFavoriteAlbums: albumList,
    getFavoriteTracks: (list) => trackList(list), getAllFavoriteTracks: (list) => trackList(list),
  };

  /** 讓 TIDAL 服務回傳的專輯頁內容與最愛都帶著修改。 */
  function follow(service) {
    for (const [name, change] of Object.entries(ANSWERS)) {
      const ask = service[name].bind(service);
      service[name] = async (...args) => change(await ask(...args));
    }
  }

  window.RooTidalEdits = { load, follow, has, track, tracks: trackList, album, names, libraryAlbum: (a) => libraryAlbum(albumIdOf(a)) };
})();
