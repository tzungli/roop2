// tauri-shim.js — rooPlayer Tauri 2 Compatibility Bridge
// Implements 100% of window.electronAPI so the original frontend works unmodified!
(function () {
  'use strict';

  // macOS only: style.css hides .win-only elements, and app.js skips exclusive output
  window.rooIsMac = /Macintosh/.test(navigator.userAgent);
  if (window.rooIsMac) document.documentElement.setAttribute('data-os', 'mac');

  function getTauriCore() {
    if (window.__TAURI__ && window.__TAURI__.core) {
      return window.__TAURI__.core;
    }
    if (window.__TAURI_INTERNALS__) {
      return window.__TAURI_INTERNALS__;
    }
    return null;
  }

  function getTauriEvent() {
    if (window.__TAURI__ && window.__TAURI__.event) {
      return window.__TAURI__.event;
    }
    return null;
  }

  // Lets this window play local files through the stream server; loaded at the end of this file
  let streamKey = '';

  // TIDAL tracks in use (see app.js): cache cleanup on the Rust side keeps these files
  const tidalProtectIds = () => (typeof window.getTidalProtectedIds === 'function' ? window.getTidalProtectedIds() : null);

  // ---------------- 執行記錄（設定 → 執行記錄） ----------------
  // 先放進佇列再分批送出，不影響畫面；金鑰、密碼與網址參數由 Rust 端移除
  const logQueue = [];
  let logTimer = null;

  function describeForLog(value) {
    if (typeof value === 'string') return value;
    if (value instanceof Error) {
      const frames = String(value.stack || '').split('\n').filter((l) => /^\s*at |@/.test(l)).slice(0, 4).map((l) => l.trim());
      return [`${value.name}: ${value.message}`, ...frames].join(' | ');
    }
    try {
      return JSON.stringify(value) || String(value);
    } catch (_) {
      return String(value);
    }
  }

  function rooLog(level, ...parts) {
    if (logQueue.length >= 200) return;
    logQueue.push({ level, text: parts.map(describeForLog).join(' ').slice(0, 2500) });
    if (!logTimer) logTimer = setTimeout(sendLog, 300);
  }

  function sendLog() {
    logTimer = null;
    const core = getTauriCore();
    if (!core || !core.invoke) {
      logTimer = setTimeout(sendLog, 1000);
      return;
    }
    // 不經過下面的 invoke，失敗時才不會又產生記錄
    core.invoke('app_log_ui', { lines: logQueue.splice(0) }).catch(() => {});
  }

  window.rooLog = rooLog;
  for (const level of ['error', 'warn']) {
    const original = console[level].bind(console);
    console[level] = (...parts) => {
      original(...parts);
      rooLog(level, ...parts);
    };
  }
  window.addEventListener('error', (e) => rooLog('error', e.error || e.message, `(${e.filename}:${e.lineno})`));
  window.addEventListener('unhandledrejection', (e) => rooLog('error', 'Unhandled:', e.reason));

  // 會改變播放或裝置的指令，連同參數寫進記錄。帶有帳號或金鑰的指令只記名稱
  const trackForLog = (t) => (t ? { file: t.filePath || t.path, format: t.formatName, sampleRate: t.sampleRate, bitDepth: t.bitDepth } : null);
  const all = (a) => a;
  const nameOnly = () => null;
  const LOGGED_COMMANDS = {
    exclusive_start: (a) => a.options,
    exclusive_pause: all,
    exclusive_resume: all,
    exclusive_seek: (a) => ({ streamSeconds: a.streamSeconds }),
    exclusive_stop: all,
    exclusive_queue_next: (a) => a.next,
    audio_get_sox_stream_url: all,
    audio_get_dsd_stream_url: all,
    audio_change_dsp: all,
    dlna_select_device: all,
    dlna_play_track: (a) => ({ deviceId: a.deviceId, startSec: a.startSec, ...trackForLog(a.track), dsp: a.dspOptions }),
    dlna_queue_next_track: (a) => ({ deviceId: a.deviceId, ...trackForLog(a.track), dsp: a.dspOptions }),
    dlna_change_dsp: (a) => ({ deviceId: a.deviceId, dsp: a.dspOptions }),
    dlna_play_live_url: (a) => ({ ...a, coverUrl: null }),
    dlna_pause: all,
    dlna_resume: all,
    dlna_stop: all,
    dlna_seek: all,
    slim_server_start: all,
    slim_server_stop: all,
    slim_play_podcast: all,
    slim_show_song: (a) => ({ deviceId: a.deviceId }),
    airplay_receiver_start: all,
    airplay_receiver_stop: all,
    dlna_receiver_start: all,
    dlna_receiver_stop: all,
    audio_capture_start: all,
    audio_capture_stop: all,
    spotify_connect_start: nameOnly,
    spotify_connect_stop: all,
    spotify_connect_begin_stream: all,
    spotify_connect_end_stream: all,
    spotify_connect_ctl: all,
    radio_start: all,
    radio_stop: all,
    tidal_logout: nameOnly,
    asio_probe: all,
  };

  function logCommand(cmd, args) {
    const pick = Object.prototype.hasOwnProperty.call(LOGGED_COMMANDS, cmd) && LOGGED_COMMANDS[cmd];
    if (!pick) return;
    try {
      const picked = pick(args || {});
      // 沒有設定的項目不寫，記錄才看得清楚
      const text = picked ? JSON.stringify(picked, (_, v) => (v === null || v === '' || v === false ? undefined : v)) : '';
      rooLog('info', text && text !== '{}' ? `${cmd} ${text.replace(/\\\\/g, '\\')}` : cmd);
    } catch (_) {}
  }

  // 沒有丟出例外、只在結果裡回報的失敗
  function logRefusal(cmd, res) {
    if (!res || typeof res !== 'object' || (res.ok !== false && res.success !== false) || res.cancelled) return;
    const why = res.error || res.msg || res.reason;
    if (why) rooLog('warn', `${cmd} was refused:`, res.code || '', why);
  }

  async function invoke(cmd, args = {}) {
    logCommand(cmd, args);
    let core = getTauriCore();
    if (!core) {
      for (let i = 0; i < 30; i++) {
        await new Promise((r) => setTimeout(r, 20));
        core = getTauriCore();
        if (core) break;
      }
    }
    if (core && core.invoke) {
      try {
        const res = await core.invoke(cmd, args);
        logRefusal(cmd, res);
        return res;
      } catch (err) {
        console.error(`[TauriShim] invoke "${cmd}" failed:`, err);
        throw (typeof err === 'string' ? new Error(err) : err);
      }
    }
    console.warn(`[TauriShim] invoke "${cmd}" called before Tauri initialized`);
    return null;
  }

  function listen(eventName, callback) {
    const eventModule = getTauriEvent();
    if (eventModule && eventModule.listen) {
      eventModule.listen(eventName, (event) => {
        try {
          callback(event.payload);
        } catch (e) {
          console.error(`[TauriShim] error handling event "${eventName}":`, e);
        }
      });
    } else {
      let attempts = 0;
      const poll = setInterval(() => {
        attempts++;
        const em = getTauriEvent();
        if (em && em.listen) {
          clearInterval(poll);
          em.listen(eventName, (event) => {
            try {
              callback(event.payload);
            } catch (e) {
              console.error(`[TauriShim] error handling event "${eventName}":`, e);
            }
          });
        } else if (attempts > 60) {
          clearInterval(poll);
        }
      }, 50);
    }
    window.addEventListener(eventName, (e) => callback(e.detail));
  }

  // Native HTTP Fetch Bridge — Bypasses browser CORS and restricted headers for external APIs (KKBOX, iTunes, MusicBrainz, Wikipedia, etc.)
  const originalFetch = window.fetch;
  let isInsideNativeFetch = false;

  function isLocalOrInternalUrl(u) {
    if (!u || typeof u !== 'string') return true;
    const lower = u.trim().toLowerCase();
    if (lower.startsWith('/') || lower.startsWith('./') || lower.startsWith('../') ||
        lower.startsWith('blob:') || lower.startsWith('data:') || lower.startsWith('tauri:') ||
        lower.startsWith('asset:') || lower.startsWith('media:') || lower.startsWith('file:')) {
      return true;
    }
    // Tauri IPC / internal endpoints (e.g. http://ipc.localhost, http://tauri.localhost, http://127.0.0.1:39840)
    try {
      const parsed = new URL(u, window.location.href);
      const host = parsed.hostname.toLowerCase();
      if (host === 'localhost' || host === '127.0.0.1' || host.endsWith('.localhost') || host === 'ipc.localhost') {
        return true;
      }
    } catch (_) {
      if (lower.includes('localhost') || lower.includes('127.0.0.1')) return true;
    }
    return false;
  }

  window.fetch = async function (resource, init = {}) {
    let url = '';
    if (typeof resource === 'string') {
      url = resource;
    } else if (resource && typeof resource.url === 'string') {
      url = resource.url;
    }

    // Only intercept true external web APIs (api.kkbox.com, tidal.com, musicbrainz.org, etc.)
    // Never intercept local IPC, 127.0.0.1 stream server, or re-entrant calls
    if (!isInsideNativeFetch && !isLocalOrInternalUrl(url) && (url.startsWith('http://') || url.startsWith('https://'))) {
      isInsideNativeFetch = true;
      try {
        const method = (init.method || (typeof resource === 'object' && resource.method) || 'GET').toUpperCase();
        let headers = {};
        const rawHeaders = init.headers || (typeof resource === 'object' && resource.headers);
        if (rawHeaders) {
          if (typeof rawHeaders.forEach === 'function') {
            rawHeaders.forEach((val, key) => { headers[key] = val; });
          } else if (Array.isArray(rawHeaders)) {
            rawHeaders.forEach(([key, val]) => { headers[key] = val; });
          } else if (typeof rawHeaders === 'object') {
            headers = { ...rawHeaders };
          }
        }

        let body = null;
        const rawBody = init.body !== undefined ? init.body : (typeof resource === 'object' ? resource.body : null);
        if (rawBody) {
          if (typeof rawBody === 'string') {
            body = rawBody;
          } else if (rawBody instanceof URLSearchParams) {
            body = rawBody.toString();
            if (!headers['Content-Type'] && !headers['content-type']) {
              headers['Content-Type'] = 'application/x-www-form-urlencoded';
            }
          } else if (typeof rawBody === 'object') {
            body = JSON.stringify(rawBody);
            if (!headers['Content-Type'] && !headers['content-type']) {
              headers['Content-Type'] = 'application/json';
            }
          }
        }

        const res = await invoke('native_http_request', {
          request: {
            url,
            method,
            headers,
            body
          }
        });

        if (res && typeof res.status === 'number') {
          return new Response(res.body, {
            status: res.status,
            statusText: res.status >= 200 && res.status < 300 ? 'OK' : 'HTTP Error',
            headers: new Headers(res.headers)
          });
        }
      } catch (err) {
        console.warn('[TauriShim] Native HTTP request proxy error, fallback to browser fetch:', err);
      } finally {
        isInsideNativeFetch = false;
      }
    }

    return originalFetch.apply(this, arguments);
  };

  function normalizeShimTrack(t) {
    if (!t || typeof t !== 'object') return t;
    const p = t.filePath || t.path || '';
    t.filePath = p;
    t.path = p;
    const c = t.cover || t.coverPath || '';
    t.cover = c;
    t.coverPath = c;
    const f = t.formatName || t.format || 'PCM';
    t.formatName = f;
    t.format = f;
    const rawAdded = Number(t.addedAt || t.dateAdded || t.date_added || 0);
    if (Number.isFinite(rawAdded) && rawAdded > 0) {
      // Normalize Unix seconds (10 digits) and milliseconds (13 digits) onto a single ms scale
      const addedMs = rawAdded < 1e12 ? rawAdded * 1000 : rawAdded;
      t.addedAt = addedMs;
      t.dateAdded = addedMs;
    }
    if (t.isTidal || p.startsWith('tidal://')) {
      t.isTidal = true;
      if (!t.tidalId && p.startsWith('tidal://track/')) {
        t.tidalId = p.slice('tidal://track/'.length);
      }
      if (t.tidalAlbumId && !t.albumId) {
        t.albumId = t.tidalAlbumId;
      }
    }
    const normNum = (v) => (v !== null && v !== undefined && v !== '' && Number.isFinite(Number(v))) ? Number(v) : null;
    const rgTg = normNum(t.rgTrackGain ?? t.rg_track_gain);
    const rgTp = normNum(t.rgTrackPeak ?? t.rg_track_peak);
    const rgAg = normNum(t.rgAlbumGain ?? t.rg_album_gain);
    const rgAp = normNum(t.rgAlbumPeak ?? t.rg_album_peak);
    if (rgTg !== null) t.rgTrackGain = rgTg;
    if (rgTp !== null && rgTp > 0) t.rgTrackPeak = rgTp;
    if (rgAg !== null) t.rgAlbumGain = rgAg;
    if (rgAp !== null && rgAp > 0) t.rgAlbumPeak = rgAp;
    return t;
  }

  window.electronAPI = {
    // Window controls
    showWindow: async () => {
      return await invoke('window_show');
    },
    startDragging: async () => {
      try {
        if (window.__TAURI__?.window?.getCurrentWindow) {
          return await window.__TAURI__.window.getCurrentWindow().startDragging();
        }
      } catch (_) {}
      return await invoke('window_start_dragging');
    },
    minimize: async () => {
      try {
        if (window.__TAURI__?.window?.getCurrentWindow) {
          return await window.__TAURI__.window.getCurrentWindow().minimize();
        }
      } catch (e) {
        console.warn('[TauriShim] getCurrentWindow.minimize fallback', e);
      }
      return await invoke('window_minimize');
    },
    isMaximized: async () => {
      try {
        if (window.__TAURI__?.window?.getCurrentWindow) {
          return await window.__TAURI__.window.getCurrentWindow().isMaximized();
        }
      } catch (_) {}
      return await invoke('window_is_maximized');
    },
    isOnScreen: () => invoke('window_is_on_screen'),
    maximizeToggle: async () => {
      try {
        if (window.__TAURI__?.window?.getCurrentWindow) {
          const win = window.__TAURI__.window.getCurrentWindow();
          const isMax = await win.isMaximized();
          await win.toggleMaximize();
          window.dispatchEvent(new CustomEvent('window:maximizedChange', { detail: !isMax }));
          return !isMax;
        }
      } catch (e) {
        console.warn('[TauriShim] getCurrentWindow.maximizeToggle fallback', e);
      }
      const res = await invoke('window_maximize_toggle');
      window.dispatchEvent(new CustomEvent('window:maximizedChange', { detail: !!res }));
      return res;
    },
    close: async () => {
      try {
        return await invoke('window_close');
      } catch (e) {
        console.warn('[TauriShim] window_close invoke failed, trying getCurrentWindow.close fallback', e);
      }
      if (window.__TAURI__?.window?.getCurrentWindow) {
        return await window.__TAURI__.window.getCurrentWindow().close();
      }
      return null;
    },
    setCloseToTray: (enabled) => invoke('window_set_close_to_tray', { enabled: !!enabled }),
    getCloseToTray: () => invoke('window_get_close_to_tray'),
    setUiLanguage: (language) => invoke('ui_language_set', { language }),
    getDisplayInfo: () => invoke('display_get_info'),
    setDisplayEnabled: (enabled) => invoke('display_set_enabled', { enabled: !!enabled }),
    updateDisplayState: (payload) => invoke('display_update_state', { payload }),
    onMaximizedChange: (callback) => {
      listen('window:maximizedChange', callback);
    },

    // HTTP Request helper
    nativeHttpRequest: (request) => invoke('native_http_request', { request }),
    getNetActivityNative: () => invoke('net_activity_topics'),
    onNetActivity: (callback) => listen('net:activity', callback),

    // Library & File Dialogs
    selectFolder: () => invoke('dialog_select_folder'),
    selectNetworkFolder: () => invoke('dialog_select_network_folder'),
    connectSambaShare: (params) => invoke('samba_connect_and_scan', { params }),
    listSambaShares: (params) => invoke('samba_list_shares', params),
    testSambaShare: (uncPath) => invoke('samba_test_share', { uncPath }),
    discoverSambaServers: () => invoke('samba_discover_servers'),
    scanFolder: async (folderPath) => {
      const res = await invoke('library_scan_folder', { folderPath });
      if (res && Array.isArray(res.tracks)) {
        res.tracks.forEach(normalizeShimTrack);
      }
      return res;
    },
    cancelScanFolder: () => invoke('library_cancel_scan'),
    onScanProgress: (callback) => listen('library:scanProgress', callback),
    loadSavedLibrary: async () => {
      const decodeRow = (r, pool) => {
        const s = (v) => (pool ? ((typeof v === 'number' && v > 0 && v < pool.length) ? pool[v] : '') : (v || ''));
        const p = r[1] || '';
        const c = s(r[14]);
        const f = s(r[13]) || 'PCM';
        const rawAdded = Number(r[15] || 0);
        const addedMs = (Number.isFinite(rawAdded) && rawAdded > 0)
          ? (rawAdded < 1e12 ? rawAdded * 1000 : rawAdded)
          : 0;
        const isTidal = !!r[16] || p.startsWith('tidal://');
        let tidalId = r[17] || null;
        if (isTidal && !tidalId && p.startsWith('tidal://track/')) {
          tidalId = p.slice('tidal://track/'.length);
        }
        const tidalAlbumId = r[18] || null;
        const aq = s(r[19]) || null;
        const rgs = s(r[24]) || null;
        const t = {
          id: r[0] || '',
          filePath: p,
          path: p,
          title: r[2] || 'Unknown',
          artist: s(r[3]) || 'Unknown',
          albumArtist: s(r[4]),
          album: s(r[5]) || 'Unknown',
          year: r[6] ?? null,
          genre: s(r[7]) || 'Unknown',
          trackNumber: r[8] ?? null,
          diskNumber: r[9] ?? null,
          duration: r[10] || 0,
          sampleRate: r[11] || 44100,
          bitsPerSample: r[12] || 16,
          formatName: f,
          format: f,
          cover: c,
          coverPath: c,
          addedAt: addedMs,
          dateAdded: addedMs,
          isTidal,
          tidalId,
          tidalAlbumId,
          audioQuality: aq,
          rgSource: rgs,
        };
        if (isTidal && tidalAlbumId) t.albumId = tidalAlbumId;
        const mergeId = s(r[25]);
        if (mergeId) t.mergeId = mergeId;
        const tg = r[20];
        const tp = r[21];
        const ag = r[22];
        const ap = r[23];
        if (tg !== null && tg !== undefined && Number.isFinite(Number(tg))) t.rgTrackGain = Number(tg);
        if (tp !== null && tp !== undefined && Number.isFinite(Number(tp)) && Number(tp) > 0) t.rgTrackPeak = Number(tp);
        if (ag !== null && ag !== undefined && Number.isFinite(Number(ag))) t.rgAlbumGain = Number(ag);
        if (ap !== null && ap !== undefined && Number.isFinite(Number(ap)) && Number(ap) > 0) t.rgAlbumPeak = Number(ap);
        return t;
      };
      const hydrateColumnarPayload = async (res) => {
        if (!res) return res;
        if ((res.tracksSchema === 'col_v2' || res.tracksSchema === 'col_v1') && Array.isArray(res.tracksCols)) {
          const isV2 = res.tracksSchema === 'col_v2';
          const total = Number(res.totalTracks) || res.tracksCols.length;
          const decoded = new Array(total);
          let cursor = 0;
          const firstPool = isV2 && Array.isArray(res.tracksStrPool) ? res.tracksStrPool : null;
          for (let i = 0; i < res.tracksCols.length; i++) {
            decoded[cursor++] = decodeRow(res.tracksCols[i], firstPool);
          }
          let hasMore = !!res.hasMoreTracks;
          while (hasMore && cursor < total) {
            await new Promise(r => setTimeout(r, 0));
            const chunk = await invoke('library_load_tracks_chunk', { offset: cursor, limit: 4000 });
            if (!chunk || !Array.isArray(chunk.tracksCols) || chunk.tracksCols.length === 0) break;
            const cPool = chunk.tracksSchema === 'col_v2' && Array.isArray(chunk.tracksStrPool) ? chunk.tracksStrPool : null;
            for (let i = 0; i < chunk.tracksCols.length && cursor < total; i++) {
              decoded[cursor++] = decodeRow(chunk.tracksCols[i], cPool);
            }
            hasMore = !!chunk.hasMoreTracks;
          }
          if (cursor < decoded.length) decoded.length = cursor;
          res.tracks = decoded;
          delete res.tracksCols;
          delete res.tracksStrPool;
        } else if (Array.isArray(res.tracks)) {
          res.tracks.forEach(normalizeShimTrack);
        }
        return res;
      };
      window.__rooHydrateColumnarPayload = hydrateColumnarPayload;
      const res = await invoke('library_load_saved');
      return hydrateColumnarPayload(res);
    },
    saveLibraryTracks: (tracks) => {
      if (Array.isArray(tracks)) {
        tracks.forEach(normalizeShimTrack);
      }
      return invoke('library_save_tracks', { tracks });
    },
    addLibraryTracks: (tracks) => {
      if (Array.isArray(tracks)) {
        tracks.forEach(normalizeShimTrack);
      }
      return invoke('library_add_tracks', { tracks });
    },
    updateLibraryTracksPartial: (patches) =>
      invoke('library_update_tracks_partial', { patches: Array.isArray(patches) ? patches : [] }),
    getLibraryCatalog: async () => {
      const res = await invoke('library_get_catalog');
      if (typeof window.__rooHydrateColumnarPayload === 'function') {
        return window.__rooHydrateColumnarPayload(res);
      }
      if (res && Array.isArray(res.tracks)) {
        res.tracks.forEach(normalizeShimTrack);
      }
      return res;
    },
    queryLibraryAlbumsNative: (genreFilter = null, activeFilter = 'all', sortBy = 'added') =>
      invoke('library_query_albums', { genreFilter, activeFilter, sortBy }),
    queryLibraryTracksNative: (sortBy = 'default') =>
      invoke('library_query_tracks', { sortBy }),
    searchLibraryAlbumsNative: (query = '') =>
      invoke('library_search_albums', { query: String(query || '') }),
    searchLibraryTracksNative: (query = '', limit = 200) =>
      invoke('library_search_tracks', { query: String(query || ''), limit }),
    recommendSimilarAlbumsNative: (albumId = '', title = null, artist = null, limit = 8, label = null, sameLabelIndices = [], day = 0) =>
      invoke('library_recommend_similar_albums', { albumId: String(albumId || ''), title, artist, limit, label, sameLabelIndices, day }),
    getUnderExploredPoolsNative: (signals) =>
      invoke('library_get_under_explored_pools', { signals }),
    generateDailyMixesNative: (signals) =>
      invoke('library_generate_daily_mixes', { signals }),
    generateRoopMixesNative: (signals) =>
      invoke('library_generate_roop_mixes', { signals }),
    generateDailyRecommendationsNative: (signals, limit = 5) =>
      invoke('library_generate_daily_recommendations', { signals, limit }),
    discoverArtistsNative: (signals, limit = 10) =>
      invoke('library_discover_artists', { signals, limit }),
    computeListeningAnalyticsNative: (ledger) =>
      invoke('library_compute_listening_analytics', { ledger }),
    recordListeningDeltasNative: (deltas) =>
      invoke('library_record_listening_deltas', { deltas: Array.isArray(deltas) ? deltas : [] }),
    getListeningLedgerNative: () =>
      invoke('library_get_listening_ledger'),
    computeAnalyticsFromDbNative: (todayYmd = null) =>
      invoke('library_compute_analytics_from_db', { todayYmd }),
    recordPlayCountNative: (trackKey, albumKey, tsSecs = null) =>
      invoke('library_record_play_count', { trackKey: String(trackKey || ''), albumKey: String(albumKey || ''), tsSecs }),
    getPlayStatsNative: () =>
      invoke('library_get_play_stats'),
    setPersonalAlbumRatingNative: (albumKey, rating, tsMs = null) =>
      invoke('library_set_personal_album_rating', { albumKey: String(albumKey || ''), rating: Number(rating) || 0, tsMs }),
    setExternalAlbumRatingNative: (albumKey, found, rating, votes = 0, source = '', tsMs = null) =>
      invoke('library_set_external_album_rating', {
        albumKey: String(albumKey || ''),
        found: !!found,
        rating: Number(rating) || 0,
        votes: Number(votes) || 0,
        source: String(source || ''),
        tsMs,
      }),
    getAlbumRatingsNative: () =>
      invoke('library_get_album_ratings'),
    purgeExternalRatingMissesNative: () =>
      invoke('library_purge_external_rating_misses'),
    kvCacheGetNative: (namespace, entryKey) =>
      invoke('library_kv_cache_get', { namespace: String(namespace || ''), entryKey: String(entryKey || '') }),
    kvCacheGetAllNative: (namespace) =>
      invoke('library_kv_cache_get_all', { namespace: String(namespace || '') }),
    kvCacheSetNative: (namespace, entryKey, valueJson, updatedAt = null) =>
      invoke('library_kv_cache_set', { namespace: String(namespace || ''), entryKey: String(entryKey || ''), valueJson: String(valueJson ?? ''), updatedAt }),
    kvCacheSetBatchNative: (namespace, entries) =>
      invoke('library_kv_cache_set_batch', { namespace: String(namespace || ''), entries: Array.isArray(entries) ? entries : [] }),
    migrateLegacyFrontendStateNative: (payload) =>
      invoke('library_migrate_legacy_frontend_state', { payload: payload || {} }),
    loadAppCachesNative: (keys = null) =>
      invoke('library_load_app_caches', { keys: Array.isArray(keys) ? keys : null }),
    setAppCacheNative: (key, payload) =>
      invoke('library_set_app_cache', { key: String(key || ''), payload: String(payload ?? '') }),
    setAppCachesBatchNative: (entries) =>
      invoke('library_set_app_caches_batch', { entries: Array.isArray(entries) ? entries : [] }),
    loadCoverAccentsNative: () =>
      invoke('library_load_cover_accents'),
    saveCoverAccentNative: (key, r, g, b) =>
      invoke('library_save_cover_accent', { key: String(key || ''), r: Number(r) | 0, g: Number(g) | 0, b: Number(b) | 0 }),
    computeGenreBucketsNative: () =>
      invoke('library_compute_genre_buckets'),
    computeUnderExploredNative: (limit = 120) =>
      invoke('library_compute_under_explored', { limit: Number(limit) || 120 }),
    buildVersionIndexNative: () =>
      invoke('library_build_version_index'),
    getAlbumVersionsNative: (title, artist = null) =>
      invoke('library_get_album_versions', { title: String(title || ''), artist: artist ? String(artist) : null }),
    queryTracksNative: (req) =>
      invoke('library_fast_query_tracks', { req: req || {} }),
    queryAlbumsNative: (req) =>
      invoke('library_fast_query_albums', { req: req || {} }),
    removeTidalAlbumFromDb: (tidalAlbumId) =>
      invoke('library_remove_tidal_album', { tidalAlbumId: String(tidalAlbumId || '') }),
    exportLibrary: (defaultFilename, extraData) => invoke('library_export', { defaultFilename, extraData }),
    importLibrary: async () => {
      const res = await invoke('library_import');
      if (res && res.data && Array.isArray(res.data.tracks)) {
        res.data.tracks.forEach(normalizeShimTrack);
      }
      return res;
    },
    readPlaylistFile: () => invoke('playlist_read_file'),
    writePlaylistFile: (suggestedName, text, ext) => invoke('playlist_write_file', { suggestedName, text, ext }),
    removeFolder: async (folderPath) => {
      const res = await invoke('library_remove_folder', { folderPath });
      if (res && Array.isArray(res.tracks)) {
        res.tracks.forEach(normalizeShimTrack);
      }
      return res;
    },
    removeMissingTracks: async () => {
      const res = await invoke('library_remove_missing');
      if (res && Array.isArray(res.tracks)) {
        res.tracks.forEach(normalizeShimTrack);
      }
      return res;
    },
    updateAlbumArtist: (albumTitle, artistName) => invoke('library_update_album_artist', { albumTitle, artistName }),
    pickCoverImage: () => invoke('library_pick_cover_image'),
    getMergeSuggestionsNative: () => invoke('album_merge_suggestions'),
    getDiscMarksNative: (titles) => invoke('album_merge_disc_marks', { titles }),
    dismissMergeNative: (key) => invoke('album_merge_dismiss', { key }),
    mergeAlbumsNative: (requests) => invoke('album_merge_apply', { requests }),
    splitAlbumNative: (id) => invoke('album_merge_split', { id }),
    restoreTidalOriginalNative: (trackIds) => invoke('library_restore_tidal_original', { trackIds }),
    earlierCoversNative: (trackIds) => invoke('library_earlier_covers', { trackIds }),
    updateAlbumMetadata: (payload) => invoke('library_update_album_metadata', { payload }),
    readTrackLyrics: (filePath) => invoke('library_read_track_lyrics', { filePath }),
    fetchLyrics: (req) => invoke('metadata_fetch_lyrics', { req }),
    fetchAlbumBioNative: (req) => invoke('metadata_fetch_album_bio', { req }),
    fetchArtistPortraitNative: (artistName) => invoke('metadata_fetch_artist_portrait', { artistName }),
    fetchArtistBioNative: (artistName, nameVariants) => invoke('metadata_fetch_artist_bio', { artistName, nameVariants }),
    fetchAlbumCreditsNative: (title, artist, trackTitles = null, albumKey = null) => invoke('metadata_fetch_album_credits', { title, artist, trackTitles, albumKey }),
    fetchWikiAlbumCreditsNative: (title, artist) => invoke('metadata_fetch_wiki_album_credits', { title, artist }),
    fetchCompilationTrackCreditsNative: (req) => invoke('metadata_fetch_compilation_track_credits', { req }),
    fetchAlbumRatingNative: (albumTitle, artistName, preferDiscogs = false, background = false) =>
      invoke('metadata_fetch_album_rating', { albumTitle, artistName, preferDiscogs: !!preferDiscogs, background: !!background }),
    fetchOnlineGenreNative: (albumTitle, artistName) => invoke('metadata_fetch_online_genre', { albumTitle, artistName }),
    findArtistByAlbumNative: (albumTitle) => invoke('metadata_find_artist_by_album', { albumTitle }),
    searchAlbumReleasesNative: (source, album, query = '') => invoke('album_edit_search', { source, album, query }),
    getAlbumReleaseNative: (source, id, country, album) => invoke('album_edit_release', { source, id, country, album }),
    compareCoversNative: (cover, urls) => invoke('cover_match_compare', { cover, urls }),
    identifyTrackSoundNative: (track) => invoke('sound_id_track', { track }),
    arrangeSoundAlbumsNative: (tracks) => invoke('sound_id_albums', { tracks }),
    soundAlbumCoverNative: (releaseId, groupId) => invoke('sound_id_cover', { releaseId, groupId }),
    connectAcoustIdNative: () => invoke('sound_id_connect'),
    acoustIdConnectionNative: () => invoke('sound_id_connection'),
    linkAlbumReleaseNative: (id, album, pairs) => invoke('album_edit_link', { id, album, pairs }),
    getDiscogsCredentialsNative: () => invoke('metadata_get_discogs_credentials'),
    setDiscogsCredentialsNative: (token = '') =>
      invoke('metadata_set_discogs_credentials', { token }),
    parseM3uNative: (text) => invoke('library_parse_m3u', { text }),
    resolveM3uNative: (text) => invoke('library_resolve_m3u', { text }),
    matchSongsNative: (queries) => invoke('library_match_songs', { queries }),
    getAlbumCreditsNative: (albumKey, trackIds = []) =>
      invoke('library_get_album_credits', { albumKey, trackIds }),
    getBatchAlbumCreditFlagsNative: (queries = []) =>
      invoke('library_get_batch_album_credit_flags', { queries: Array.isArray(queries) ? queries : [] }),
    saveCreditsNative: (credits, statuses = []) =>
      invoke('library_save_credits', { credits, statuses }),
    compareAlbumCreditsNative: (albumKey, trackIds = [], inlineCredits = null, roleFilter = null, limit = 24, title = null, artist = null) =>
      invoke('library_compare_album_credits', { albumKey, trackIds, inlineCredits, roleFilter, limit, title, artist }),
    queryPersonCreditsNative: (personName, roleFilter = null) =>
      invoke('library_query_person_credits', { personName, roleFilter }),
    listCreditPeopleNative: (roleFilter = null, query = null, limit = 200) =>
      invoke('library_list_credit_people', { roleFilter, query, limit }),
    getCreditStatsNative: () => invoke('library_get_credit_stats'),
    getUncheckedTidalAlbumsNative: (limit = 20) => invoke('library_get_unchecked_tidal_albums', { limit }),
    beginCreditsScanNative: () => invoke('library_credits_begin_scan'),
    cancelCreditsBackfillNative: () => invoke('library_credits_cancel_scan'),
    backfillLocalCreditsNative: (maxTracks = 400, includeUnc = false, specificTrackIds = null, scanGen = null) =>
      invoke('library_backfill_local_credits', { maxTracks, includeUnc, specificTrackIds, scanGen }),
    enrichAlbumCreditsNative: (req) =>
      invoke('library_enrich_album_credits', { req }),
    fetchAndSaveTidalCreditsNative: (opts) =>
      invoke('library_fetch_and_save_tidal_credits', {
        tidalAlbumId: String(opts?.tidalAlbumId || ''),
        albumKey: opts?.albumKey ?? null,
        title: opts?.title ?? null,
        artist: opts?.artist ?? null,
        year: opts?.year ?? null,
        coverPath: opts?.coverPath ?? null,
        skipAlbumLevel: !!opts?.skipAlbumLevel,
      }),
    startCreditsBackfillNative: (silent = false) =>
      invoke('library_start_credits_backfill', { silent: !!silent }),
    stopCreditsBackfillNative: () =>
      invoke('library_stop_credits_backfill'),
    startIdentifyNative: () => invoke('library_identify_start'),
    stopIdentifyNative: () => invoke('library_identify_stop'),
    getIdentifyStatusNative: () => invoke('library_identify_status'),
    getIdentifyReviewNative: () => invoke('library_identify_review'),
    getIdentifyAlbumNative: (albumKey) => invoke('library_identify_album_state', { albumKey }),
    chooseIdentifyNative: (albumKey, release) => invoke('library_identify_choose', { albumKey, release }),
    rejectIdentifyNative: (albumKey) => invoke('library_identify_reject', { albumKey }),
    getSongVersionsNative: (album) => invoke('library_song_versions', album),
    getAlbumRelationsNative: (request) => invoke('library_album_relations', request),
    getArtistRelationsNative: (request) => invoke('library_artist_relations', request),
    getArtistNamesNative: (artist) => invoke('library_artist_names', { artist }),
    findExploreArtistNative: (names) => invoke('library_explore_artist', { names }),
    getExploreChoicesNative: (names) => invoke('library_explore_choices', { names }),
    chooseExploreArtistNative: (name, artist) => invoke('library_explore_choose', { name, artist }),
    getExploreRelationsNative: (artistId) => invoke('library_explore_relations', { artistId }),
    getExploreReleasesNative: (artistId, names, pages) => invoke('library_explore_releases', { artistId, names, pages }),
    onIdentifyProgress: (callback) => listen('library:identifyProgress', callback),
    startGenreBackfillNative: () =>
      invoke('library_start_genre_backfill'),
    stopGenreBackfillNative: () =>
      invoke('library_stop_genre_backfill'),
    startArtistResolveBackfillNative: () =>
      invoke('library_start_artist_resolve_backfill'),
    startRatingsBackfillNative: () =>
      invoke('library_start_ratings_backfill'),
    stopRatingsBackfillNative: () =>
      invoke('library_stop_ratings_backfill'),
    onCreditsUpdated: (callback) => listen('library:creditsUpdated', callback),
    onCreditsScanProgress: (callback) => listen('library:creditsScanProgress', callback),
    onAlbumEnrichStage: (callback) => listen('library:albumEnrichStage', callback),
    getGenreClassesNative: () => invoke('library_genre_classes'),
    onGenresUpdated: (callback) => listen('library:genresUpdated', callback),
    onArtistsResolved: (callback) => listen('library:artistsResolved', callback),
    onRatingsUpdated: (callback) => listen('library:ratingsUpdated', callback),
    setReplayGainAutoScanNative: (enabled, startIfEnabled = true) =>
      invoke('library_replaygain_set_scan_enabled', { enabled, startIfEnabled }),
    setReplayGainPlaybackPausedNative: (paused) =>
      invoke('library_replaygain_set_playback_paused', { paused }),
    startReplayGainScanNative: () => invoke('library_replaygain_start_scan'),
    getReplayGainScanStatusNative: () => invoke('library_replaygain_scan_status'),
    onReplayGainScanState: (callback) => listen('library:replaygainScanState', callback),
    onReplayGainUpdated: (callback) => listen('library:replaygainUpdated', callback),
    loadPortraitCacheNative: () => invoke('portrait_cache_load_all'),
    savePortraitCacheNative: (artistName, url, skipDownload = false) =>
      invoke('portrait_cache_save', { artistName, url, skipDownload }),
    markPortraitMissNative: (artistName) =>
      invoke('portrait_cache_mark_miss', { artistName }),
    touchPortraitCacheManyNative: (keys, ensureLocal = false) =>
      invoke('portrait_cache_touch_many', { keys, ensureLocal }),
    migratePortraitCacheNative: (items, misses = []) =>
      invoke('portrait_cache_migrate_legacy', { items, misses }),
    onPortraitCached: (callback) => listen('portrait:cached', callback),
    kkboxApi: (endpoint, territory = 'TW') => invoke('kkbox_api', { endpoint, territory }),
    kkboxGetStreamUrl: (trackId, territory = 'TW') => invoke('kkbox_get_stream_url', { trackId, territory }),
    openExternal: (url) => invoke('shell_open_external', { url }),
    getDsdStreamUrl: (filePath, startSec = 0, peqJson = '', convJson = '', gainDb = null, dop = false, gapless = false, dsdNative = false, dspExtraJson = '') =>
      invoke('audio_get_dsd_stream_url', { filePath, startSec, peqJson, convJson, gainDb, dop: !!dop, gapless: !!gapless, dsdNative: !!dsdNative, dspExtraJson: dspExtraJson || null }),
    getSoxStreamUrl: (filePath, startSec = 0, sampleRate = 192000, dsdMode = '', dsdOrder = 5, filterPhase = 'linear', peqJson = '', convJson = '', dither = 'tpdf', gainDb = null, dop = false, dsd48k = false, bits = null, gapless = false, progressive = false, dspExtraJson = '') =>
      invoke('audio_get_sox_stream_url', { filePath, startSec, sampleRate, dsdMode, dsdOrder, filterPhase, peqJson, convJson, dither, gainDb, dop: !!dop, dsd48k: !!dsd48k, bits: bits || null, gapless: !!gapless, progressive: !!progressive, dspExtraJson: dspExtraJson || null }),
    changeLocalDsp: (settings) => invoke('audio_change_dsp', settings),
    pickIrFile: () => invoke('conv_pick_ir_file'),
    getIrInfo: (irPath) => invoke('conv_get_ir_info', { irPath }),
    roomCorrectionPickFiles: () => invoke('room_correction_pick_files'),
    roomCorrectionPickCal: () => invoke('room_correction_pick_cal'),
    roomCorrectionAnalyze: (req) => invoke('room_correction_analyze', { req }),
    roomCorrectionTreble: (req, slope) => invoke('room_correction_treble', { req, slope }),
    roomCorrectionSave: (req, stamp) => invoke('room_correction_save', { req, stamp }),
    roomCorrectionExportRoon: (req, stamp) => invoke('room_correction_export_roon', { req, stamp }),
    roomMeasureMics: () => invoke('room_measure_mics'),
    roomMeasureLevel: (micId, output) => invoke('room_measure_level', { micId, output }),
    roomMeasureSweep: (micId, output, step, stamp) => invoke('room_measure_sweep', { micId, output, step, stamp }),
    roomMeasureCancel: () => invoke('room_measure_cancel'),
    roomMeasureExport: (path) => invoke('room_measure_export', { path }),
    onRoomMeasureStatus: (callback) => listen('room-measure:status', callback),
    listFilterPlugins: () => invoke('dsp_list_filter_plugins'),
    listFilterSlots: () => invoke('filters_list_slots'),
    saveFilterSlot: (spec) => invoke('filters_save_slot', { spec }),
    deleteFilterSlot: (slotId) => invoke('filters_delete_slot', { slotId }),
    previewFilterSpec: (spec, srcRate, targetRate) => invoke('filters_preview', { spec, srcRate, targetRate }),
    getAudioDuration: (filePath) => invoke('audio_get_duration', { filePath }),
    translateToZhTw: (text) => invoke('util_translate_to_zh_tw', { text }),

    // TIDAL Streaming Subsystem
    tidalLoginWithWindow: () => invoke('tidal_login_with_window'),
    tidalSilentRefresh: () => invoke('tidal_silent_refresh'),
    tidalFocusLoginWindow: () => invoke('tidal_focus_login_window'),
    tidalProbeAuth: () => invoke('tidal_probe_auth'),
    tidalGetStoredAuth: () => invoke('tidal_get_stored_auth'),
    tidalSaveAuth: (data) => invoke('tidal_save_auth', { data }),
    tidalLogout: () => invoke('tidal_logout'),
    tidalApi: (options) => invoke('tidal_api', { options }),
    tidalGetAllFavoriteAlbumsNormalized: (maxCount = 500) =>
      invoke('tidal_get_all_favorite_albums_normalized', { maxCount }),
    tidalGetAllFavoriteTracksNormalized: (maxCount = 1000) =>
      invoke('tidal_get_all_favorite_tracks_normalized', { maxCount }),
    tidalGetAlbumNormalized: (albumId, preloadedAlbum = null, priority = false) =>
      invoke('tidal_get_album_normalized', { albumId: String(albumId || ''), preloadedAlbum, priority: !!priority }),
    tidalSearchNormalized: (query, limit = 20, types = null) =>
      invoke('tidal_search_normalized', { query: String(query || ''), limit, types }),
    onTidalFavAlbumsProgress: (callback) => listen('tidal:favAlbumsProgress', callback),
    onTidalFavTracksProgress: (callback) => listen('tidal:favTracksProgress', callback),
    tidalGetStreamUrl: (trackId, playbackInfo) => invoke('tidal_get_stream_url', { trackId, playbackInfo, protectIds: tidalProtectIds() }),
    tidalCacheTrack: (trackId, streamUrlOrInfo, optionalInfo) => invoke('tidal_cache_track', { trackId, streamUrlOrInfo, optionalInfo, protectIds: tidalProtectIds() }),
    tidalCacheLookup: (trackId, wantHires) => invoke('tidal_cache_lookup', { trackId, wantHires: !!wantHires, protectIds: tidalProtectIds() }),

    // Playback cache location & size limits (kind: 'tidal' | 'spotify')
    mediaCacheGet: () => invoke('media_cache_get'),
    mediaCachePickDir: (current) => invoke('media_cache_pick_dir', { current: current || null }),
    mediaCacheSetDir: (kind, dir) => invoke('media_cache_set_dir', { kind, dir: dir || null }),
    mediaCacheSetLimit: (kind, limitMb) => invoke('media_cache_set_limit', { kind, limitMb, protectIds: tidalProtectIds() }),
    onMediaCacheUpdated: (callback) => listen('media-cache:updated', callback),
    onTidalQueryState: (callback) => listen('tidal:queryState', callback),

    // DLNA / UPnP Subsystem
    getDlnaDevices: () => invoke('dlna_get_devices'),
    scanDlnaDevices: () => invoke('dlna_scan'),
    probeDlnaIp: (ip) => invoke('dlna_probe_ip', { ip }),
    getManualDlnaTargets: () => invoke('dlna_get_manual_targets'),
    removeManualDlnaTarget: (target) => invoke('dlna_remove_manual_target', { target }),
    getDlnaDiagnostics: () => invoke('dlna_get_diagnostics'),
    selectDlnaDevice: (deviceId) => invoke('dlna_select_device', { deviceId }),
    playDlnaTrack: (deviceId, track, startSec = 0, dspOptions = null) =>
      invoke('dlna_play_track', { deviceId, track, startSec, dspOptions }),
    dlnaPlayLiveUrl: (payload) => invoke('dlna_play_live_url', {
      ...(payload || {}),
      coverUrl: (payload && payload.coverUrl) ? payload.coverUrl : null,
    }),
    dlnaProbeDsdWire: (deviceId) => invoke('dlna_probe_dsd_wire', { deviceId }),
    dlnaSetDsdWire: (deviceId, mode) => invoke('dlna_set_dsd_wire', { deviceId, mode }),
    dlnaTestDsdWire: (deviceId, wire, dsdMode = null) =>
      invoke('dlna_test_dsd_wire', { deviceId, wire, dsdMode }),
    changeDlnaDsp: (deviceId, track, dspOptions = null) => invoke('dlna_change_dsp', { deviceId, track, dspOptions }),
    queueNextDlnaTrack: (deviceId, track, dspOptions = null) =>
      invoke('dlna_queue_next_track', { deviceId, track, dspOptions }),
    pauseDlna: (deviceId) => invoke('dlna_pause', { deviceId }),
    resumeDlna: (deviceId) => invoke('dlna_resume', { deviceId }),
    stopDlna: (deviceId) => invoke('dlna_stop', { deviceId }),
    seekDlna: (deviceId, seconds) => invoke('dlna_seek', { deviceId, seconds }),
    setDlnaVolume: (deviceId, volume) => invoke('dlna_set_volume', { deviceId, volume }),
    getDlnaVolume: (deviceId) => invoke('dlna_get_volume', { deviceId }),
    onDlnaDevicesChanged: (callback) => listen('dlna:devicesChanged', callback),
    onDlnaProgress: (callback) => listen('dlna:progress', callback),
    onDlnaTrackEnded: (callback) => listen('dlna:trackEnded', callback),
    onDlnaLiveProgress: (callback) => listen('dlna:liveProgress', callback),
    onDlnaLiveEnded: (callback) => listen('dlna:liveEnded', callback),
    onDlnaGaplessAdvanced: (callback) => listen('dlna:gaplessAdvanced', callback),
    onDlnaPrepareStatus: (callback) => listen('dlna:prepareStatus', callback),
    slimServerStart: () => invoke('slim_server_start'),
    slimServerStop: () => invoke('slim_server_stop'),
    slimPlayPodcast: (payload) => invoke('slim_play_podcast', payload),
    slimShowSong: (deviceId, song) => invoke('slim_show_song', { deviceId, song }),
    slimSetControls: (deviceId, actions) => invoke('slim_set_controls', { deviceId, actions }),
    slimSetBuffer: (deviceId, change) => invoke('slim_set_buffer', { deviceId, ...change }),
    onSlimLink: (callback) => listen('slim:link', callback),
    onSlimControl: (callback) => listen('slim:control', callback),
    onSlimStatus: (callback) => listen('slim:status', callback),
    onSlimPlaybackFailed: (callback) => listen('slim:playbackFailed', callback),
    hqpStart: () => invoke('hqp_start'),
    hqpStop: () => invoke('hqp_stop'),
    onHqpStatus: (callback) => listen('hqp:status', callback),
    onHqpPlayState: (callback) => listen('hqp:playState', callback),
    onHqpPlaybackFailed: (callback) => listen('hqp:playbackFailed', callback),
    getFakeDlnaRendererActions: () => invoke('dlna_fake_renderer_actions'),

    // WASAPI / ASIO 獨佔輸出
    exclusiveProbe: (force = false, deviceId = null) => invoke('exclusive_probe', { force: !!force, deviceId }),
    exclusiveStart: (options) => invoke('exclusive_start', { options }),
    exclusivePause: () => invoke('exclusive_pause'),
    exclusiveResume: () => invoke('exclusive_resume'),
    exclusiveSeek: (streamSeconds, url = null) => invoke('exclusive_seek', { streamSeconds, url }),
    exclusiveStop: () => invoke('exclusive_stop'),
    exclusiveQueueNext: (next) => invoke('exclusive_queue_next', { next }),
    exclusiveClearNext: (url = null) => invoke('exclusive_clear_next', { url }),
    exclusiveState: () => invoke('exclusive_state'),
    onExclusiveStatus: (callback) => listen('exclusive:status', callback),
    asioListDevices: () => invoke('asio_list_devices'),
    asioProbe: (deviceId) => invoke('asio_probe', { deviceId }),
    asioControlPanel: (deviceId) => invoke('asio_control_panel', { deviceId }),

    // AirPlay 1 (RAOP) Receiver
    airplayReceiverStart: (friendlyName, dspConfig) =>
      invoke('airplay_receiver_start', { friendlyName: friendlyName || null, dspConfig: dspConfig || null }),
    airplayReceiverStop: () => invoke('airplay_receiver_stop'),
    airplayReceiverStatus: () => invoke('airplay_receiver_status'),
    airplayReceiverUpdateDsp: (dspConfig) => invoke('airplay_receiver_update_dsp', { dspConfig }),
    airplayReceiverDisconnectClient: () => invoke('airplay_receiver_disconnect_client'),
    airplayReceiverSetVolumeBypass: (bypass) => invoke('airplay_receiver_set_volume_bypass', { bypass: !!bypass }),
    onAirplayRxState: (callback) => listen('airplay-rx:state', callback),
    onAirplayRxMetadata: (callback) => listen('airplay-rx:metadata', callback),
    onAirplayRxArtwork: (callback) => listen('airplay-rx:artwork', callback),
    onAirplayRxVolume: (callback) => listen('airplay-rx:volume', callback),

    // DLNA MediaRenderer Receiver
    dlnaReceiverStart: (friendlyName) =>
      invoke('dlna_receiver_start', { friendlyName: friendlyName || null }),
    dlnaReceiverStop: () => invoke('dlna_receiver_stop'),
    dlnaReceiverStatus: () => invoke('dlna_receiver_status'),
    dlnaReceiverDisconnectClient: () => invoke('dlna_receiver_disconnect_client'),
    dlnaReceiverUpdatePlaybackState: (positionSec, durationSec, transportState, volume) =>
      invoke('dlna_receiver_update_playback_state', {
        positionSec: Number(positionSec) || 0,
        durationSec: Number(durationSec) || 0,
        transportState: transportState || null,
        volume: volume !== undefined && volume !== null ? Number(volume) : null,
      }),
    dlnaReceiverCacheUri: (uri) => invoke('dlna_receiver_cache_uri', { uri }),
    onDlnaRxState: (callback) => listen('dlna-rx:state', callback),
    onDlnaRxLoad: (callback) => listen('dlna-rx:load', callback),
    onDlnaRxPlay: (callback) => listen('dlna-rx:play', callback),
    onDlnaRxPause: (callback) => listen('dlna-rx:pause', callback),
    onDlnaRxStop: (callback) => listen('dlna-rx:stop', callback),
    onDlnaRxSeek: (callback) => listen('dlna-rx:seek', callback),
    onDlnaRxVolume: (callback) => listen('dlna-rx:volume', callback),

    // External Audio Input Capture (VB-Cable / WASAPI Capture & Loopback)
    audioCaptureListDevices: () => invoke('audio_capture_list_devices'),
    audioCaptureStart: (deviceId, isLoopback, dspConfig) =>
      invoke('audio_capture_start', {
        deviceId: deviceId || '',
        isLoopback: !!isLoopback,
        dspConfig: dspConfig || null,
      }),
    audioCaptureStop: () => invoke('audio_capture_stop'),
    audioCaptureStatus: () => invoke('audio_capture_status'),
    audioCaptureUpdateDsp: (dspConfig) => invoke('audio_capture_update_dsp', { dspConfig }),
    audioCaptureRouteAirplay: (deviceId, title, artist) =>
      invoke('audio_capture_route_airplay', {
        deviceId,
        title: title || null,
        artist: artist || null,
      }),
    audioGetWinDeviceFormat: () => invoke('audio_get_win_device_format'),
    onDlnaRxMute: (callback) => listen('dlna-rx:mute', callback),

    // Internet Radio Streaming & Radio Browser Directory
    radioStart: (url, stationName, stationCover, stationCodec, stationBitrate, dspConfig) =>
      invoke('radio_start', {
        url: url || '',
        stationName: stationName || null,
        stationCover: stationCover || null,
        stationCodec: stationCodec || null,
        stationBitrate: Number.isFinite(Number(stationBitrate)) ? Number(stationBitrate) : null,
        dspConfig: dspConfig || null,
      }),
    radioStop: () => invoke('radio_stop'),
    radioStatus: () => invoke('radio_status'),
    radioUpdateDsp: (dspConfig) => invoke('radio_update_dsp', { dspConfig }),
    radioRouteAirplay: (deviceId, title, artist) =>
      invoke('radio_route_airplay', {
        deviceId,
        title: title || null,
        artist: artist || null,
      }),
    radioSearchStations: (params = {}) =>
      invoke('radio_search_stations', {
        query: params.query || null,
        country: params.country || null,
        tag: params.tag || null,
        codec: params.codec || null,
        limit: Number.isFinite(Number(params.limit)) ? Number(params.limit) : null,
        offset: Number.isFinite(Number(params.offset)) ? Number(params.offset) : null,
      }),
    radioTopStations: (category, limit) =>
      invoke('radio_top_stations', {
        category: category || 'featured',
        limit: Number.isFinite(Number(limit)) ? Number(limit) : null,
      }),
    onRadioStatus: (callback) => listen('radio:status', callback),
    onRadioMetadata: (callback) => listen('radio:metadata', callback),

    // Podcast Directory, RSS, OPML & Offline Downloads
    podcastSearch: (query, country, limit) =>
      invoke('podcast_search', {
        query: query || '',
        country: country || 'TW',
        limit: Number.isFinite(Number(limit)) ? Number(limit) : null,
      }),
    podcastTopCharts: (country, limit) =>
      invoke('podcast_top_charts', {
        country: country || 'tw',
        limit: Number.isFinite(Number(limit)) ? Number(limit) : null,
      }),
    podcastFetchFeed: (feedUrl) => invoke('podcast_fetch_feed', { feedUrl }),
    podcastImportOpml: () => invoke('podcast_import_opml'),
    podcastExportOpml: (entries) => invoke('podcast_export_opml', { entries: Array.isArray(entries) ? entries : [] }),
    podcastDownloadEpisode: (episodeKey, audioUrl, mimeType) =>
      invoke('podcast_download_episode', {
        episodeKey,
        audioUrl,
        mimeType: mimeType || null,
      }),
    podcastDeleteDownload: (episodeKey) => invoke('podcast_delete_download', { episodeKey }),
    podcastListDownloads: () => invoke('podcast_list_downloads'),
    onPodcastDownloadProgress: (callback) => listen('podcast:downloadProgress', callback),

    // Spotify Connect (Soloist + Windows Process Loopback)
    spotifyConnectGetConfig: () => invoke('spotify_connect_get_config'),
    spotifyConnectSetConfig: (soloistPath, apiKey, enabled) =>
      invoke('spotify_connect_set_config', {
        soloistPath: soloistPath || '',
        apiKey: apiKey || '',
        enabled: enabled === undefined ? null : !!enabled,
      }),
    spotifyConnectListOutputs: () => invoke('spotify_connect_list_outputs'),
    spotifyConnectSetOutput: (deviceId, deviceName) =>
      invoke('spotify_connect_set_output', { deviceId: deviceId || '', deviceName: deviceName || '' }),
    spotifyConnectPickBinary: (currentPath) =>
      invoke('spotify_connect_pick_binary', { currentPath: currentPath || null }),
    spotifyConnectStart: (soloistPath, apiKey, deviceName, initialVolume) =>
      invoke('spotify_connect_start', {
        soloistPath: soloistPath || '',
        apiKey: apiKey || '',
        deviceName: deviceName || null,
        initialVolume: initialVolume ?? null,
      }),
    spotifyConnectStop: (persistDisabled = true) =>
      invoke('spotify_connect_stop', { persistDisabled: persistDisabled !== false }),
    spotifyConnectBeginStream: (dspConfig) =>
      invoke('spotify_connect_begin_stream', { dspConfig: dspConfig || null }),
    spotifyConnectEndStream: (deactivate) =>
      invoke('spotify_connect_end_stream', { deactivate: deactivate !== false }),
    spotifyConnectStatus: () => invoke('spotify_connect_status'),
    spotifyConnectNowPlaying: () => invoke('spotify_connect_now_playing'),
    spotifyConnectResumeWhenReady: (positionMs, runInMs) => invoke('spotify_connect_resume_when_ready', { positionMs, runInMs }),
    spotifyConnectSetGain: (gain) => invoke('spotify_connect_set_gain', { gain }),
    onSpotifyConnectControls: (callback) => listen('spotify-connect:controls', callback),
    onSpotifyConnectPosition: (callback) => listen('spotify-connect:position', callback),
    onSpotifyConnectNowPlaying: (callback) => listen('spotify-connect:now-playing', callback),
    spotifyConnectCtl: (command, arg) => invoke('spotify_connect_ctl', {
      command,
      arg: arg !== undefined && arg !== null ? String(arg) : null,
    }),

    // OpenSubsonic / Subsonic Media Server
    subsonicGetStatus: () => invoke('subsonic_get_status'),
    subsonicSetConfig: (enabled, username, password, useDsp) =>
      invoke('subsonic_set_config', {
        enabled: !!enabled,
        username: username !== undefined && username !== null ? String(username) : null,
        password: password !== undefined && password !== null ? String(password) : null,
        useDsp: useDsp !== undefined && useDsp !== null ? !!useDsp : null,
      }),
    subsonicRegeneratePassword: () => invoke('subsonic_regenerate_password'),
    subsonicUpdateDspProfile: (profile) => invoke('subsonic_update_dsp_profile', { profile }),
    subsonicTailscaleStatus: () => invoke('subsonic_tailscale_status'),
    subsonicTailscaleSetEnabled: (enabled) => invoke('subsonic_tailscale_set_enabled', { enabled: !!enabled }),

    // Log
    readAppLog: (problemsOnly, limit) => invoke('app_log_read', { problemsOnly: !!problemsOnly, limit }),
    exportAppLog: (fileName, state) => invoke('app_log_export', { fileName, state }),
    openAppLogFolder: () => invoke('app_log_open_folder'),

    // App Metadata & Auto-Updater
    getAppVersion: () => '0.2.4',
    getBuildTime: () => invoke('app_build_time'),
    checkForUpdates: () => invoke('updater_check'),
    downloadAndInstallUpdate: (payload) => invoke('updater_download_and_install', payload),
    onUpdateProgress: (callback) => listen('updater:progress', callback),

    // Media file URL helper
    getMediaUrl: (absolutePath) => {
      if (!absolutePath) return '';
      return `http://127.0.0.1:39840/sox-stream?file_path=${encodeURIComponent(absolutePath)}&key=${streamKey}`;
    },
    getCoverUrl: (absolutePath, size = 360) => {
      if (!absolutePath) return '';
      return `http://127.0.0.1:39840/cover?path=${encodeURIComponent(absolutePath)}&size=${size}`;
    }
  };

  invoke('app_stream_key').then((key) => { streamKey = key; }).catch(() => {});

  console.log('[TauriShim] window.electronAPI successfully initialized.');
})();
