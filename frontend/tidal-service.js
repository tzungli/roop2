// ==========================================================
// rooPlayer - TIDAL High-Resolution Streaming Subsystem
// Audiophile-Grade Master / Hi-Res Lossless FLAC Engine
// ==========================================================

class TidalService {
  constructor() {
    this.auth = null;
    this.isLoggedIn = false;
    this.user = null;
    this.countryCode = 'TW';
    this.cachedFavorites = null;
    this.cachedPlaylists = [];
    // Auth-expiry notification hook (set by the UI layer to prompt re-login)
    this.onAuthExpired = null;
    this._authExpiredNotified = false;
    this.onQueryStateChange = null;
    this._browserQueryCount = 0;
    // True once a 401 has proven the stored token expired; the TIDAL page uses this
    // to prompt re-login directly. Never checked at app startup.
    this.authExpired = false;
    this._refreshPromise = null;
    // Client-side concurrency limiter & global 429 cooldown for native Chromium fetch
    this._inFlight = 0;
    this._maxConcurrent = 3;
    this._queue = [];
    this._cooldownUntil = 0;
    // Background enrichment priority gate: paused while any zone is actively streaming TIDAL audio,
    // automatically resumed when stopped/paused or playing local tracks.
    this._backgroundPaused = false;
    this._bgResumeWaiters = [];
    this._bgChain = Promise.resolve();
    // Persistent artistName -> { id, name, picture, missUntil } index to avoid redundant searchArtist calls
    this._artistIndex = new Map();
    this._artistIndexSaveTimer = null;
    // L1 in-memory response cache, singleflight in-flight GET map, and real-network counter
    this._l1Cache = new Map();
    this._inFlightGets = new Map();
    this._networkRequestCount = 0;
    try {
      const rawIdx = typeof localStorage !== 'undefined' && localStorage.getItem('roo_cache_tidal_artist_index_v1');
      if (rawIdx) {
        const entries = JSON.parse(rawIdx);
        if (Array.isArray(entries)) {
          for (const pair of entries) {
            if (Array.isArray(pair) && pair.length === 2 && pair[0]) {
              this._artistIndex.set(pair[0], pair[1]);
            }
          }
        }
      }
    } catch (_) {}
  }

  _saveArtistIndexDebounced() {
    if (typeof localStorage === 'undefined' || this._artistIndexSaveTimer) return;
    this._artistIndexSaveTimer = setTimeout(() => {
      this._artistIndexSaveTimer = null;
      try {
        while (this._artistIndex.size > 1200) {
          const oldest = this._artistIndex.keys().next().value;
          if (oldest === undefined) break;
          this._artistIndex.delete(oldest);
        }
        localStorage.setItem('roo_cache_tidal_artist_index_v1', JSON.stringify(Array.from(this._artistIndex.entries())));
      } catch (_) {}
    }, 500);
  }

  _rememberArtistEntry(artistObj) {
    if (!artistObj || !artistObj.name || !artistObj.id) return;
    const key = String(artistObj.name).toLowerCase().trim();
    if (!key) return;
    const prev = this._artistIndex.get(key);
    const pic = artistObj.picture || (prev && prev.picture) || null;
    this._artistIndex.set(key, {
      id: artistObj.id,
      name: artistObj.name,
      picture: pic,
      ts: Date.now()
    });
    this._saveArtistIndexDebounced();
  }

  isBackgroundPaused() {
    return !!this._backgroundPaused;
  }

  setBackgroundPaused(paused) {
    const next = !!paused;
    if (this._backgroundPaused === next) return;
    this._backgroundPaused = next;
    if (!next && this._bgResumeWaiters.length > 0) {
      const waiters = this._bgResumeWaiters.splice(0);
      for (const resolve of waiters) {
        try { resolve(); } catch (_) {}
      }
    }
  }

  async waitIfBackgroundPaused() {
    while (this._backgroundPaused) {
      await new Promise(resolve => this._bgResumeWaiters.push(resolve));
    }
  }

  _getCacheTtlMs(endpoint) {
    if (!endpoint || endpoint.startsWith('/sessions') || endpoint.includes('playbackinfo')) {
      return 0;
    }
    if (endpoint.startsWith('/albums/') || endpoint.startsWith('/artists/')) {
      return 14 * 86400 * 1000;
    }
    if (endpoint.includes('/favorites/') || endpoint.includes('/users/') || endpoint.includes('/playlists/')) {
      return 30 * 60 * 1000;
    }
    return 24 * 3600 * 1000;
  }

  _getL1Cached(key, ttlMs) {
    if (!ttlMs) return undefined;
    const entry = this._l1Cache.get(key);
    if (!entry) return undefined;
    if (Date.now() - entry.ts <= ttlMs) {
      this._l1Cache.delete(key);
      this._l1Cache.set(key, entry);
      return entry.data;
    }
    this._l1Cache.delete(key);
    return undefined;
  }

  _putL1Cached(key, data, ttlMs) {
    if (!ttlMs || data === undefined) return;
    if (this._l1Cache.has(key)) this._l1Cache.delete(key);
    this._l1Cache.set(key, { ts: Date.now(), data });
    while (this._l1Cache.size > 500) {
      const oldest = this._l1Cache.keys().next().value;
      if (oldest === undefined) break;
      this._l1Cache.delete(oldest);
    }
  }

  _invalidateUserL1Cache() {
    for (const key of this._l1Cache.keys()) {
      if (key.includes('/users/') || key.includes('/favorites/') || key.includes('/playlists/')) {
        this._l1Cache.delete(key);
      }
    }
  }

  /**
   * Schedule a background enrichment task:
   * - Automatically pauses while TIDAL audio is playing so streaming gets 100% bandwidth & quota.
   * - Skips the 260ms pacing sleep when all reads resolved from local cache (L1 or Rust disk cache).
   */
  runBackground(taskFn) {
    const run = async () => {
      await this.waitIfBackgroundPaused();
      const beforeNet = this._networkRequestCount;
      try {
        return await taskFn();
      } finally {
        if (this._networkRequestCount > beforeNet) {
          await new Promise(r => setTimeout(r, 260));
        }
      }
    };
    const p = this._bgChain.then(run, run);
    this._bgChain = p.catch(() => {});
    return p;
  }

  async _acquireSlot() {
    if (this._inFlight < this._maxConcurrent) {
      this._inFlight++;
      return;
    }
    await new Promise(resolve => this._queue.push(resolve));
    this._inFlight++;
  }

  _releaseSlot() {
    this._inFlight = Math.max(0, this._inFlight - 1);
    const next = this._queue.shift();
    if (next) next();
  }

  /**
   * Initialize Tidal service from stored credentials
   */
  async init() {
    try {
      if (window.electronAPI && window.electronAPI.tidalGetStoredAuth) {
        const stored = await window.electronAPI.tidalGetStoredAuth();
        if (stored && stored.accessToken) {
          this.auth = stored;
          this.countryCode = stored.countryCode || 'TW';
          this.isLoggedIn = true;
          // No network verification at startup: token validity is only checked when
          // TIDAL data is actually requested (e.g. opening the TIDAL page).
          return true;
        }
      }
    } catch (e) {
      console.warn('[TIDAL] Failed to initialize stored auth:', e);
    }
    return false;
  }

  /**
   * Verify if current accessToken is valid and retrieve user session
   */
  async verifySession() {
    if (!this.auth || !this.auth.accessToken) {
      this.isLoggedIn = false;
      return false;
    }
    try {
      const res = await this.api('/sessions');
      if (res && (res.userId || res.sessionId)) {
        this.user = res;
        this.countryCode = res.countryCode || this.countryCode;
        this.isLoggedIn = true;
        return true;
      }
    } catch (err) {
      console.warn('[TIDAL] Session check failed:', err);
    }
    return false;
  }

  /**
   * Open native Electron window to log into TIDAL officially
   */
  async loginWithWindow() {
    if (!window.electronAPI || !window.electronAPI.tidalLoginWithWindow) {
      throw new Error('Electron API 不可用');
    }
    const res = await window.electronAPI.tidalLoginWithWindow();
    if (res && res.success && res.auth) {
      this.auth = res.auth;
      this.countryCode = res.auth.countryCode || 'TW';
      this.isLoggedIn = true;
      this._authExpiredNotified = false;
      this.authExpired = false;
      await this.verifySession();
      return { success: true, user: this.user, auth: this.auth };
    }
    throw new Error(res ? res.error : '登入已取消');
  }

  /**
   * Save custom/manual Access Token
   */
  async saveManualToken(token, userId = '', countryCode = 'TW') {
    if (!token || !token.trim()) throw new Error('Token 不能為空');
    const authData = {
      accessToken: token.trim(),
      userId: (userId || '').trim(),
      countryCode: (countryCode || 'TW').trim().toUpperCase(),
      updatedAt: new Date().toISOString()
    };
    if (window.electronAPI && window.electronAPI.tidalSaveAuth) {
      await window.electronAPI.tidalSaveAuth(authData);
    }
    this.auth = authData;
    this.countryCode = authData.countryCode;
    this.isLoggedIn = true;
    this._authExpiredNotified = false;
    this.authExpired = false;
    this._l1Cache.clear();
    this._inFlightGets.clear();
    await this.verifySession();
    return true;
  }

  /**
   * Logout and clear credentials
   */
  async logout() {
    this.auth = null;
    this.isLoggedIn = false;
    this.user = null;
    this.authExpired = false;
    this._authExpiredNotified = false;
    this.cachedFavorites = null;
    this.cachedPlaylists = [];
    this._l1Cache.clear();
    this._inFlightGets.clear();
    if (window.electronAPI && window.electronAPI.tidalLogout) {
      await window.electronAPI.tidalLogout();
    }
  }

  /**
   * Central handling of an expired/invalid access token (HTTP 401).
   * Notified once per expiry episode so the UI can open the re-login dialog a single time.
   */
  _handleAuthExpired() {
    if (this._authExpiredNotified) return;
    this._authExpiredNotified = true;
    this.isLoggedIn = false;
    this.authExpired = true;
    this.cachedFavorites = null;
    console.warn('[TIDAL] Access token expired (HTTP 401). Re-authentication required.');
    if (typeof this.onAuthExpired === 'function') {
      try { this.onAuthExpired(); } catch (e) {}
    }
  }

  /**
   * Probe /sessions with the current token to tell apart a genuinely expired token
   * from a resource-specific 401 (e.g. an unlicensed item). Returns true if the
   * token itself is still accepted.
   */
  _beginBrowserQuery() {
    this._browserQueryCount++;
    if (this._browserQueryCount === 1 && typeof this.onQueryStateChange === 'function') {
      try { this.onQueryStateChange(true); } catch (_) {}
    }
  }

  _endBrowserQuery() {
    this._browserQueryCount = Math.max(0, this._browserQueryCount - 1);
    if (this._browserQueryCount === 0 && typeof this.onQueryStateChange === 'function') {
      try { this.onQueryStateChange(false); } catch (_) {}
    }
  }

  async _probeSessionValid() {
    const token = this.auth && this.auth.accessToken;
    if (!token) return false;
    this._beginBrowserQuery();
    try {
      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), 5000);
      try {
        const r = await fetch('https://api.tidal.com/v1/sessions', {
          headers: { 'Authorization': `Bearer ${token}`, 'Accept': 'application/json' },
          signal: ctrl.signal
        });
        return r.ok;
      } finally {
        clearTimeout(timer);
      }
    } catch (e) {
      return false;
    } finally {
      this._endBrowserQuery();
    }
  }

  /**
   * Silently refresh an expired access token via hidden WebView2 window using persisted cookies.
   * Concurrent callers share the same in-flight promise so only one refresh runs at a time.
   */
  async silentRefresh() {
    if (!window.electronAPI || typeof window.electronAPI.tidalSilentRefresh !== 'function') {
      return false;
    }
    if (this._refreshPromise) return this._refreshPromise;
    this._refreshPromise = (async () => {
      try {
        console.info('[TIDAL] Access token expired — attempting silent background refresh...');
        const res = await window.electronAPI.tidalSilentRefresh();
        if (res && res.success && res.auth && res.auth.accessToken) {
          this.auth = res.auth;
          this.countryCode = res.auth.countryCode || this.countryCode;
          this.isLoggedIn = true;
          this.authExpired = false;
          this._authExpiredNotified = false;
          console.info('[TIDAL] Silent token refresh succeeded.');
          return true;
        }
      } catch (e) {
        console.warn('[TIDAL] Silent token refresh failed:', e);
      }
      return false;
    })().finally(() => {
      this._refreshPromise = null;
    });
    return this._refreshPromise;
  }

  /**
   * Universal API call helper (with L1 cache, in-flight singleflight coalescing,
   * automatic silent token refresh & retry on HTTP 401)
   */
  async api(endpoint, params = {}, method = 'GET', body = null, _retried = false, extraOptions = null) {
    if (!this.auth || !this.auth.accessToken) {
      throw new Error('TIDAL 尚未登入');
    }

    const methodUpper = String(method || 'GET').toUpperCase();
    const isGet = methodUpper === 'GET';
    const isGetOrHead = isGet || methodUpper === 'HEAD';

    if (!isGetOrHead) {
      this._invalidateUserL1Cache();
    }

    const queryParams = new URLSearchParams();
    if (this.countryCode && !endpoint.includes('countryCode=')) {
      queryParams.set('countryCode', this.countryCode);
    }
    for (const k of Object.keys(params || {}).sort()) {
      const v = params[k];
      if (v !== undefined && v !== null) queryParams.set(k, String(v));
    }

    const qs = queryParams.toString();
    const finalEndpoint = endpoint.includes('?')
      ? `${endpoint}${qs ? '&' + qs : ''}`
      : (qs ? `${endpoint}?${qs}` : endpoint);

    const ttlMs = isGet ? this._getCacheTtlMs(finalEndpoint) : 0;
    if (isGet && !_retried && ttlMs > 0) {
      const l1Hit = this._getL1Cached(finalEndpoint, ttlMs);
      if (l1Hit !== undefined) {
        return l1Hit;
      }
      const inFlight = this._inFlightGets.get(finalEndpoint);
      if (inFlight) {
        return inFlight;
      }
    }

    const handle401 = async () => {
      // First try silent background refresh (using persisted WebView2 cookies) before failing
      if (!_retried && await this.silentRefresh()) {
        return 'RETRY';
      }
      // A 401 on /sessions itself, or a failed /sessions probe, means the token is expired.
      if (finalEndpoint.startsWith('/sessions') || !(await this._probeSessionValid())) {
        this._handleAuthExpired();
        return new Error('TIDAL 登入已過期（HTTP 401）：請重新連線串流帳號');
      }
      return null; // token still valid: resource-specific 401, keep original error
    };

    const executeRequest = async () => {
      // Prefer Rust IPC (`tidal_api`) first because it can set `Origin: https://listen.tidal.com`
      // and `Referer: https://listen.tidal.com/` (WebView2 `fetch()` forces `Origin: http://tauri.localhost`,
      // which TIDAL's WAF rejects with HTTP 429 on authenticated requests).
      if (window.electronAPI && window.electronAPI.tidalApi) {
        try {
          const rawRes = await window.electronAPI.tidalApi({
            endpoint: finalEndpoint,
            method: methodUpper,
            body: isGetOrHead ? null : body,
            token: this.auth.accessToken,
            includeMeta: true,
            priority: !!(extraOptions && extraOptions.priority)
          });
          const isWrapped = rawRes && typeof rawRes === 'object' && rawRes.__tidalMeta === true;
          const data = isWrapped ? rawRes.data : rawRes;
          const fromCache = isWrapped ? !!rawRes.fromCache : false;
          if (!fromCache) {
            this._networkRequestCount++;
          }
          if (isGet && ttlMs > 0 && data !== undefined) {
            this._putL1Cached(finalEndpoint, data, ttlMs);
          }
          return data;
        } catch (err) {
          this._networkRequestCount++;
          const errMsg = (err && typeof err === 'object' && err.message) ? err.message : String(err || '');
          if (/\b401\b/.test(errMsg) || /token.*expired|unauthorized/i.test(errMsg)) {
            const res401 = await handle401();
            if (res401 === 'RETRY') {
              return this.api(endpoint, params, method, body, true, extraOptions);
            }
            if (res401 instanceof Error) throw res401;
          }
          throw (err instanceof Error) ? err : new Error(errMsg || 'TIDAL API 呼叫失敗');
        }
      }

      // Browser-only fallback (when running outside Tauri)
      const url = finalEndpoint.startsWith('http')
        ? finalEndpoint
        : (finalEndpoint === '/search' || finalEndpoint.startsWith('/search?'))
          ? `https://api.tidal.com/v2${finalEndpoint}`
          : `https://api.tidal.com/v1${finalEndpoint}`;

      const headers = {
        'Authorization': `Bearer ${this.auth.accessToken}`,
        'Accept': 'application/json, text/plain, */*'
      };
      if (!isGetOrHead && body) {
        headers['Content-Type'] = 'application/json';
      }

      const ctrl = new AbortController();
      const timeoutId = setTimeout(() => ctrl.abort(), 10000);
      let res;
      this._networkRequestCount++;
      this._beginBrowserQuery();
      try {
        res = await fetch(url, {
          method: methodUpper,
          headers,
          body: (!isGetOrHead && body) ? JSON.stringify(body) : undefined,
          signal: ctrl.signal
        });
      } finally {
        clearTimeout(timeoutId);
        this._endBrowserQuery();
      }

      if (res.status === 401) {
        const res401 = await handle401();
        if (res401 === 'RETRY') {
          return this.api(endpoint, params, method, body, true);
        }
        if (res401 instanceof Error) throw res401;
        throw new Error(`TIDAL API HTTP 401: ${res.statusText}`);
      }
      if (!res.ok) {
        const errText = await res.text().catch(() => res.statusText);
        throw new Error(`TIDAL API HTTP ${res.status}: ${errText || res.statusText}`);
      }
      const data = await res.json();
      if (isGet && ttlMs > 0 && data !== undefined) {
        this._putL1Cached(finalEndpoint, data, ttlMs);
      }
      return data;
    };

    if (isGet && !_retried && ttlMs > 0) {
      const reqPromise = executeRequest().finally(() => {
        if (this._inFlightGets.get(finalEndpoint) === reqPromise) {
          this._inFlightGets.delete(finalEndpoint);
        }
      });
      this._inFlightGets.set(finalEndpoint, reqPromise);
      return reqPromise;
    }

    return executeRequest();
  }

  // ==========================================================
  // Catalog Discovery & Search
  // ==========================================================

  _hydrateNormalizedAlbumSideEffects(alb) {
    if (!alb || typeof alb !== 'object') return alb;
    if (Array.isArray(alb._artistsMeta)) {
      for (const ar of alb._artistsMeta) {
        if (ar && ar.id && ar.name) {
          this._rememberArtistEntry({ id: ar.id, name: ar.name, picture: ar.pictureUrl || null });
        }
        if (ar && ar.name && ar.pictureUrl && typeof window !== 'undefined' && typeof window.seedArtistPortraitCache === 'function') {
          window.seedArtistPortraitCache(ar.name, ar.pictureUrl);
        }
      }
      delete alb._artistsMeta;
    }
    if (alb.cover && alb.title && typeof window !== 'undefined' && typeof window.seedAlbumCoverCache === 'function') {
      window.seedAlbumCoverCache(alb.title, alb.artist || '', alb.cover);
    }
    return alb;
  }

  /** 記住搜尋到的藝術家照片；同名的有好幾位而分不出來時不記。 */
  _seedPortraits(artists) {
    if (typeof window === 'undefined' || typeof window.seedArtistPortraitCache !== 'function') return;
    for (const { name } of (artists || []).filter(a => a && a.name)) {
      const picture = window.RooTidalArtist.pictureOf(name, artists);
      if (picture) window.seedArtistPortraitCache(name, this.getCoverUrl(picture, 750));
    }
  }

  /** What a person typed: Chinese is searched in Simplified and in Traditional. */
  async searchTyped(query, limit = 20, types = null) {
    return window.RooZhHant.searchBothForms(query, (form) => this.search(form, limit, types), {
      albums: { idOf: a => String(a.tidalId || a.id || ''), likeOf: a => `${a.title}\n${a.artist}\n${a.trackCount || a.numberOfTracks || ''}` },
      tracks: { idOf: t => String(t.tidalId || t.id || ''), likeOf: t => `${t.title}\n${t.artist}\n${t.album}` },
    });
  }

  async search(query, limit = 20, types = null) {
    if (!query || !query.trim()) return { albums: [], tracks: [], artists: [], playlists: [] };
    if (window.electronAPI && typeof window.electronAPI.tidalSearchNormalized === 'function' && this.auth?.accessToken) {
      try {
        const res = await window.electronAPI.tidalSearchNormalized(query.trim(), limit, types);
        if (res && Array.isArray(res.albums)) {
          res.albums.forEach(a => this._hydrateNormalizedAlbumSideEffects(a));
          for (const ar of (res.artists || [])) {
            if (ar && ar.name) {
              this._rememberArtistEntry(ar);
            }
          }
          this._seedPortraits(res.artists);
          return {
            albums: res.albums || [],
            tracks: res.tracks || [],
            artists: res.artists || [],
            playlists: res.playlists || [],
          };
        }
      } catch (e) {
        if (/\b401\b|token.*expired|unauthorized/i.test(String(e?.message || e || ''))) {
          if (await this.silentRefresh()) {
            return this.search(query, limit, types);
          }
        }
      }
    }
    // Normalize small limits (e.g. 5, 6, 8) to 10 so different UI widgets share the exact same Rust cache key
    const normalizedLimit = limit <= 10 ? 10 : (limit <= 20 ? 20 : limit);
    const params = { query: query.trim(), limit: normalizedLimit };
    if (types && typeof types === 'string' && types.trim()) {
      params.types = types.trim().toUpperCase();
    }
    const res = await this.api('/search', params);
    const artists = (res.artists && res.artists.items) ? res.artists.items : [];
    // Harvest artist IDs & portraits into persistent local caches so artist pages never need extra TIDAL searches
    for (const ar of artists) {
      if (ar && ar.name) {
        this._rememberArtistEntry(ar);
      }
    }
    this._seedPortraits(artists);
    const albums = (res.albums && res.albums.items) ? res.albums.items.map(a => this.normalizeAlbum(a)) : [];
    const tracks = (res.tracks && res.tracks.items) ? res.tracks.items.map(t => this.normalizeTrack(t)) : [];
    const playlists = (res.playlists && res.playlists.items) ? res.playlists.items : [];
    return {
      albums: albums.slice(0, limit),
      tracks: tracks.slice(0, limit),
      artists: artists.slice(0, limit),
      playlists: playlists.slice(0, limit)
    };
  }

  async getAlbum(albumId, options = null) {
    if (window.electronAPI && typeof window.electronAPI.tidalGetAlbumNormalized === 'function' && this.auth?.accessToken) {
      try {
        const res = await window.electronAPI.tidalGetAlbumNormalized(String(albumId), null, !!(options && options.priority));
        if (res && res.album) {
          this._hydrateNormalizedAlbumSideEffects(res.album);
          return { album: res.album, tracks: res.tracks || [] };
        }
      } catch (e) {
        if (/\b401\b|token.*expired|unauthorized/i.test(String(e?.message || e || ''))) {
          if (await this.silentRefresh()) {
            return this.getAlbum(albumId, options);
          }
        }
      }
    }
    const apiOpts = (options && options.priority) ? { priority: true } : null;
    const [album, firstPage] = await Promise.all([
      this.api(`/albums/${albumId}`, {}, 'GET', null, false, apiOpts),
      this.api(`/albums/${albumId}/items`, { limit: 100, offset: 0 }, 'GET', null, false, apiOpts)
    ]);
    const allItems = (firstPage && Array.isArray(firstPage.items)) ? firstPage.items.slice() : [];
    const total = Number(firstPage && firstPage.totalNumberOfItems) || allItems.length;
    let offset = allItems.length;
    while (offset > 0 && offset < total && offset < 500 && allItems.length >= offset) {
      const nextPage = await this.api(`/albums/${albumId}/items`, { limit: 100, offset }, 'GET', null, false, apiOpts);
      const batch = (nextPage && Array.isArray(nextPage.items)) ? nextPage.items : [];
      if (!batch.length) break;
      allItems.push(...batch);
      offset += batch.length;
      if (batch.length < 100) break;
    }
    const tracks = allItems.map(item => this.normalizeTrack(item.item || item, album)).filter(Boolean);
    return {
      album: this.normalizeAlbum(album),
      tracks
    };
  }

  /**
   * Fast path when album metadata is already known (e.g. from a TIDAL album card):
   * skips GET /albums/{id} and fetches only /albums/{id}/items.
   */
  async getAlbumItemsOnly(albumId, preloadedAlbum = null, options = null) {
    if (!preloadedAlbum || !preloadedAlbum.title) {
      return this.getAlbum(albumId, options);
    }
    if (window.electronAPI && typeof window.electronAPI.tidalGetAlbumNormalized === 'function' && this.auth?.accessToken) {
      try {
        const res = await window.electronAPI.tidalGetAlbumNormalized(String(albumId), preloadedAlbum, !!(options && options.priority));
        if (res && Array.isArray(res.tracks)) {
          return { album: preloadedAlbum, tracks: res.tracks };
        }
      } catch (e) {
        if (/\b401\b|token.*expired|unauthorized/i.test(String(e?.message || e || ''))) {
          if (await this.silentRefresh()) {
            return this.getAlbumItemsOnly(albumId, preloadedAlbum, options);
          }
        }
      }
    }
    const apiOpts = (options && options.priority) ? { priority: true } : null;
    const firstPage = await this.api(`/albums/${albumId}/items`, { limit: 100, offset: 0 }, 'GET', null, false, apiOpts);
    const allItems = (firstPage && Array.isArray(firstPage.items)) ? firstPage.items.slice() : [];
    const total = Number(firstPage && firstPage.totalNumberOfItems) || allItems.length;
    let offset = allItems.length;
    while (offset > 0 && offset < total && offset < 500 && allItems.length >= offset) {
      const nextPage = await this.api(`/albums/${albumId}/items`, { limit: 100, offset }, 'GET', null, false, apiOpts);
      const batch = (nextPage && Array.isArray(nextPage.items)) ? nextPage.items : [];
      if (!batch.length) break;
      allItems.push(...batch);
      offset += batch.length;
      if (batch.length < 100) break;
    }
    const tracks = allItems.map(item => this.normalizeTrack(item.item || item, preloadedAlbum)).filter(Boolean);
    return {
      album: preloadedAlbum,
      tracks
    };
  }

  normalizeTidalCreditRoles(rawRole) {
    const lower = String(rawRole || '').trim().toLowerCase();
    if (!lower) return [];

    // Exclude non-musical packaging, visual, styling, and administrative roles
    if (
      lower.includes('publish')
      || lower.includes('hair')
      || lower.includes('make-up')
      || lower.includes('makeup')
      || lower.includes('wardrobe')
      || lower.includes('stylist')
      || lower.includes('photograph')
      || lower.includes('art direction')
      || lower.includes('artwork')
      || lower.includes('cover design')
      || lower === 'design'
      || lower.includes('graphic design')
      || lower.includes('distributor')
      || lower.includes('record label')
      || lower === 'label'
      || lower.includes('release coordinator')
      || lower.includes('production coordination')
      || lower.includes('contractor')
      || lower.includes('management')
      || lower.includes('publicist')
      || lower.includes('liner notes')
      || lower.includes('copyright')
    ) {
      return [];
    }

    const roles = [];
    const add = (r) => { if (!roles.includes(r)) roles.push(r); };

    if (lower.includes('lyric') || lower.includes('words') || lower.includes('text') || lower.includes('作詞')) {
      add('lyricist');
    }
    if (lower.includes('compos') || lower.includes('songwriter') || lower.includes('作曲') || lower === 'music') {
      add('composer');
    }
    if (lower.includes('arrang') || lower.includes('orchestrat') || lower.includes('編曲')) {
      add('arranger');
    }
    if ((lower.includes('produc') && !lower.includes('coordination')) || lower.includes('製作') || lower === 'a&r') {
      add('producer');
    }
    if ((lower.includes('writer') || lower.includes('author')) && !roles.includes('lyricist') && !roles.includes('composer')) {
      add('composer');
    }
    if (lower.includes('artist') || lower.includes('lead vocal') || lower === 'vocal' || lower === 'vocals' || lower === 'singer' || lower.includes('featuring')) {
      add('artist');
    }
    if (
      lower.includes('engineer')
      || lower.includes('mixer')
      || lower.includes('mixing')
      || lower.includes('surround mix')
      || lower.includes('mastering')
      || lower.includes('stereo master')
      || lower.includes('recorded')
      || lower.includes('studio personnel')
    ) {
      add('engineer');
    }
    if (roles.length > 0) return roles;
    return ['musician'];
  }

  _extractCreditsList(creditGroups, trackId, albumKey, out, seen) {
    if (!Array.isArray(creditGroups)) return;
    for (const grp of creditGroups) {
      if (!grp || typeof grp !== 'object') continue;
      // Shape A: { type: "Producer", contributors: [{ name: "..." }] }
      if (Array.isArray(grp.contributors)) {
        const rawRole = String(grp.type || grp.role || 'Contributor').trim();
        const roles = this.normalizeTidalCreditRoles(rawRole);
        if (!roles.length) continue;
        for (const c of grp.contributors) {
          const name = String((c && (c.name || c.title)) || '').trim();
          if (!name) continue;
          for (const role of roles) {
            const key = `${trackId}||${name.toLowerCase()}||${role}`;
            if (seen.has(key)) continue;
            seen.add(key);
            out.push({ trackId, albumKey, personName: name, role, roleRaw: rawRole, source: 'tidal' });
          }
        }
        continue;
      }
      // Shape B: { name: "...", role: "Producer" }
      const flatName = String(grp.name || '').trim();
      const flatRole = String(grp.role || grp.type || '').trim();
      if (flatName) {
        const roles = this.normalizeTidalCreditRoles(flatRole || 'Contributor');
        if (!roles.length) continue;
        for (const role of roles) {
          const key = `${trackId}||${flatName.toLowerCase()}||${role}`;
          if (seen.has(key)) continue;
          seen.add(key);
          out.push({ trackId, albumKey, personName: flatName, role, roleRaw: flatRole || 'Contributor', source: 'tidal' });
        }
      }
    }
  }

  async getAlbumCredits(albumId, albumMeta = null) {
    const cleanId = String(albumId || '').replace(/^tidal_(?:album_)?/, '').trim();
    if (!cleanId) return null;
    const albumKey = `tidal:${cleanId}`;
    const credits = [];
    const seen = new Set();

    const processItems = (items) => {
      if (!Array.isArray(items)) return;
      for (const entry of items) {
        if (!entry || typeof entry !== 'object') continue;
        const tr = entry.item || entry;
        const tidRaw = tr && tr.id ? String(tr.id).replace(/^tidal_/, '') : '';
        const trackId = tidRaw ? `tidal_${tidRaw}` : '';

        if (tr && Array.isArray(tr.artists)) {
          for (const ar of tr.artists) {
            const arName = String((ar && ar.name) || '').trim();
            if (!arName) continue;
            const arRole = String((ar && ar.type) || 'Artist').trim();
            const key = `${trackId}||${arName.toLowerCase()}||artist`;
            if (!seen.has(key)) {
              seen.add(key);
              credits.push({ trackId, albumKey, personName: arName, role: 'artist', roleRaw: arRole, source: 'tidal' });
            }
          }
        }

        if (Array.isArray(entry.credits)) {
          this._extractCreditsList(entry.credits, trackId, albumKey, credits, seen);
        }
        if (tr && Array.isArray(tr.credits)) {
          this._extractCreditsList(tr.credits, trackId, albumKey, credits, seen);
        }
        if (tr && Array.isArray(tr.contributors)) {
          this._extractCreditsList(tr.contributors, trackId, albumKey, credits, seen);
        }
      }
    };

    try {
      const res = await this.api(`/albums/${cleanId}/items/credits`, {
        limit: 100,
        offset: 0,
        replace: true,
        includeContributors: true
      });
      if (res && Array.isArray(res.items)) {
        processItems(res.items);
        if ((res.totalNumberOfItems || 0) > res.items.length && res.items.length >= 100) {
          try {
            const page2 = await this.api(`/albums/${cleanId}/items/credits`, {
              limit: 100,
              offset: 100,
              replace: true,
              includeContributors: true
            });
            if (page2 && Array.isArray(page2.items)) processItems(page2.items);
          } catch (_) {}
        }
      }
      // Also merge album-level credits (e.g. Conductor, Orchestra, Piano, Vocal) not always repeated on every track
      if (!albumMeta || !albumMeta._skipAlbumLevelCredits) {
        try {
          const albCredits = await this.api(`/albums/${cleanId}/credits`, { includeContributors: true });
          if (Array.isArray(albCredits)) {
            this._extractCreditsList(albCredits, '', albumKey, credits, seen);
          } else if (albCredits && Array.isArray(albCredits.credits)) {
            this._extractCreditsList(albCredits.credits, '', albumKey, credits, seen);
          }
        } catch (_) {}
      }
    } catch (err) {
      // Fallback: try album-level credits endpoint if items/credits isn't exposed for this token/release
      try {
        const fallback = await this.api(`/albums/${cleanId}/credits`, { includeContributors: true });
        if (Array.isArray(fallback)) {
          this._extractCreditsList(fallback, '', albumKey, credits, seen);
        } else if (fallback && Array.isArray(fallback.credits)) {
          this._extractCreditsList(fallback.credits, '', albumKey, credits, seen);
        } else if (fallback && Array.isArray(fallback.items)) {
          processItems(fallback.items);
        }
      } catch (_) {}
    }

    // Ensure album artists from metadata are also preserved when credits list only returned partial tracks
    if (albumMeta && albumMeta.artist) {
      for (const rawName of String(albumMeta.artist).split(/[、;,\/]+/)) {
        const name = rawName.trim();
        if (!name) continue;
        const key = `||${name.toLowerCase()}||artist`;
        if (!seen.has(key)) {
          seen.add(key);
          credits.push({ trackId: '', albumKey, personName: name, role: 'artist', roleRaw: 'Album Artist', source: 'tidal' });
        }
      }
    }

    return {
      albumKey,
      tidalAlbumId: cleanId,
      credits
    };
  }

  async getTrackCredits(trackId, albumKey = '') {
    const cleanId = String(trackId || '').replace(/^tidal_/, '').trim();
    if (!cleanId) return [];
    const out = [];
    const seen = new Set();
    try {
      const res = await this.api(`/tracks/${cleanId}/credits`, { includeContributors: true });
      const list = Array.isArray(res) ? res : (res && (res.credits || res.items || []));
      this._extractCreditsList(list, `tidal_${cleanId}`, albumKey || `tidal_track_${cleanId}`, out, seen);
    } catch (_) {}
    return out;
  }

  async getAlbumReview(albumId) {
    const cleanId = String(albumId || '').replace(/^tidal_(?:album_)?/, '').trim();
    if (!cleanId) return null;
    try {
      const res = await this.api(`/albums/${cleanId}/review`);
      if (!res || (!res.text && !res.summary)) return null;
      const cleanMarkup = (raw) => String(raw || '')
        .replace(/\[wimpLink[^\]]*\]/gi, '')
        .replace(/\[\/wimpLink\]/gi, '')
        .replace(/<br\s*\/?>/gi, '\n')
        .replace(/<[^>]+>/g, '')
        .replace(/\n{3,}/g, '\n\n')
        .trim();
      const text = cleanMarkup(res.text || res.summary || '');
      if (text.length < 40) return null;
      return {
        text,
        summary: cleanMarkup(res.summary || ''),
        source: res.source || 'TiVo / TIDAL'
      };
    } catch (e) {
      return null;
    }
  }

  async getTrackLyrics(trackId) {
    const cleanId = String(trackId || '').replace(/^tidal_/, '').trim();
    if (!cleanId) return null;
    try {
      const res = await this.api(`/tracks/${cleanId}/lyrics`);
      if (!res || (!res.subtitles && !res.lyrics)) return null;
      const subtitles = String(res.subtitles || '').trim();
      const plain = String(res.lyrics || '').trim();
      if (!subtitles && !plain) return null;
      return {
        synced: subtitles || null,
        plain: plain || subtitles || null,
        source: 'TIDAL 官方歌詞',
      };
    } catch (e) {
      return null;
    }
  }

  async getArtist(artistId) {
    const artist = await this.api(`/artists/${artistId}`);
    const albums = await this.getArtistAlbums(artistId, 50);
    return {
      artist,
      albums
    };
  }

  async getArtistAlbums(artistId, limit = 50) {
    // Normalize small limits (e.g. 4, 25, 30, 50) to 50 so Artist/Album/Label views share one cache key
    const fetchLimit = limit <= 50 ? 50 : limit;
    const albumsRes = await this.api(`/artists/${artistId}/albums`, { limit: fetchLimit });
    const items = (albumsRes && albumsRes.items) ? albumsRes.items.map(a => this.normalizeAlbum(a.item || a)) : [];
    return items.slice(0, limit);
  }

  async searchArtist(artistName) {
    if (!artistName || !artistName.trim()) return null;
    const key = artistName.trim().toLowerCase();
    const cached = this._artistIndex.get(key);
    if (cached) {
      if (cached.id) return { id: cached.id, name: cached.name, picture: cached.picture };
      if (cached.missUntil && Date.now() < cached.missUntil) return null;
    }
    const res = await this.search(artistName.trim(), 10, 'ARTISTS');
    if (res && res.artists && res.artists.length > 0) {
      const hit = res.artists.find(a => a && a.name && a.name.toLowerCase().trim() === key) || res.artists[0];
      if (hit && hit.id) {
        this._artistIndex.set(key, { id: hit.id, name: hit.name, picture: hit.picture || null, ts: Date.now() });
        this._saveArtistIndexDebounced();
        return hit;
      }
    }
    // Negative cache: remember miss for 7 days so unknown artists don't re-query TIDAL
    this._artistIndex.set(key, { id: null, missUntil: Date.now() + 7 * 86400 * 1000 });
    this._saveArtistIndexDebounced();
    return null;
  }

  async searchAlbumVersions(albumTitle, artistName = '') {
    if (!albumTitle || !albumTitle.trim()) return [];
    const query = `${albumTitle.trim()} ${artistName ? artistName.trim() : ''}`.trim();
    const res = await this.search(query, 10, 'ALBUMS');
    return res.albums || [];
  }

  async getSimilarArtists(artistId, limit = 10) {
    if (!artistId) return [];
    try {
      const fetchLimit = limit <= 10 ? 10 : limit;
      const res = await this.api(`/artists/${artistId}/similar`, { limit: fetchLimit });
      const items = (res && res.items) ? res.items : [];
      return items.slice(0, limit);
    } catch (e) {
      return [];
    }
  }

  // ==========================================================
  // User Collection (Favorites & Playlists)
  // ==========================================================

  async getFavoriteAlbums(limit = 100, offset = 0) {
    const userId = this.auth?.userId || (this.user?.userId);
    if (!userId) throw new Error('缺少使用者 ID');
    const res = await this.api(`/users/${userId}/favorites/albums`, { limit, offset, order: 'DATE', orderDirection: 'DESC' });
    return (res && res.items) ? res.items.map(item => this.normalizeAlbum(item.item || item.album || item)) : [];
  }

  /**
   * Fetch all favorite albums across all pages
   */
  async getAllFavoriteAlbums(maxCount = 500, onProgress = null) {
    const userId = this.auth?.userId || (this.user?.userId);
    if (!userId) throw new Error('缺少使用者 ID');
    if (window.electronAPI && typeof window.electronAPI.tidalGetAllFavoriteAlbumsNormalized === 'function' && this.auth?.accessToken) {
      let unlisten = null;
      if (typeof onProgress === 'function' && typeof window.electronAPI.onTidalFavAlbumsProgress === 'function') {
        unlisten = window.electronAPI.onTidalFavAlbumsProgress((p) => {
          if (p) onProgress(p.loaded || 0, p.total || 0);
        });
      }
      try {
        const albums = await window.electronAPI.tidalGetAllFavoriteAlbumsNormalized(maxCount);
        if (Array.isArray(albums)) {
          albums.forEach(a => this._hydrateNormalizedAlbumSideEffects(a));
          return albums;
        }
      } catch (e) {
        if (/\b401\b|token.*expired|unauthorized/i.test(String(e?.message || e || ''))) {
          if (await this.silentRefresh()) {
            return this.getAllFavoriteAlbums(maxCount, onProgress);
          }
        }
      } finally {
        if (typeof unlisten === 'function') {
          try { unlisten(); } catch (_) {}
        }
      }
    }
    let allAlbums = [];
    let offset = 0;
    const pageSize = 100;
    while (allAlbums.length < maxCount) {
      const res = await this.api(`/users/${userId}/favorites/albums`, {
        limit: pageSize,
        offset,
        order: 'DATE',
        orderDirection: 'DESC'
      });
      if (!res || !res.items || res.items.length === 0) break;
      const normalized = res.items.map(item => this.normalizeAlbum(item.item || item.album || item));
      allAlbums = allAlbums.concat(normalized);
      const total = res.totalNumberOfItems || allAlbums.length;
      if (typeof onProgress === 'function') {
        onProgress(allAlbums.length, total);
      }
      if (allAlbums.length >= total || res.items.length < pageSize) {
        break;
      }
      offset += res.items.length;
    }
    return allAlbums;
  }

  async getFavoriteTracks(limit = 100, offset = 0) {
    const userId = this.auth?.userId || (this.user?.userId);
    if (!userId) throw new Error('缺少使用者 ID');
    const res = await this.api(`/users/${userId}/favorites/tracks`, { limit, offset, order: 'DATE', orderDirection: 'DESC' });
    return (res && res.items) ? res.items.map(item => this.normalizeTrack(item.item || item.track || item)) : [];
  }

  /**
   * Fetch all favorite tracks across all pages
   */
  async getAllFavoriteTracks(maxCount = 1000, onProgress = null) {
    const userId = this.auth?.userId || (this.user?.userId);
    if (!userId) throw new Error('缺少使用者 ID');
    if (window.electronAPI && typeof window.electronAPI.tidalGetAllFavoriteTracksNormalized === 'function' && this.auth?.accessToken) {
      let unlisten = null;
      if (typeof onProgress === 'function' && typeof window.electronAPI.onTidalFavTracksProgress === 'function') {
        unlisten = window.electronAPI.onTidalFavTracksProgress((p) => {
          if (p) onProgress(p.loaded || 0, p.total || 0);
        });
      }
      try {
        const tracks = await window.electronAPI.tidalGetAllFavoriteTracksNormalized(maxCount);
        if (Array.isArray(tracks)) {
          return tracks;
        }
      } catch (e) {
        if (/\b401\b|token.*expired|unauthorized/i.test(String(e?.message || e || ''))) {
          if (await this.silentRefresh()) {
            return this.getAllFavoriteTracks(maxCount, onProgress);
          }
        }
      } finally {
        if (typeof unlisten === 'function') {
          try { unlisten(); } catch (_) {}
        }
      }
    }
    let allTracks = [];
    let offset = 0;
    const pageSize = 100;
    while (allTracks.length < maxCount) {
      const res = await this.api(`/users/${userId}/favorites/tracks`, {
        limit: pageSize,
        offset,
        order: 'DATE',
        orderDirection: 'DESC'
      });
      if (!res || !res.items || res.items.length === 0) break;
      const normalized = res.items.map(item => this.normalizeTrack(item.item || item.track || item));
      allTracks = allTracks.concat(normalized);
      const total = res.totalNumberOfItems || allTracks.length;
      if (typeof onProgress === 'function') {
        onProgress(allTracks.length, total);
      }
      if (allTracks.length >= total || res.items.length < pageSize) {
        break;
      }
      offset += res.items.length;
    }
    return allTracks;
  }

  async getFavoriteArtists(limit = 50, offset = 0) {
    const userId = this.auth?.userId || (this.user?.userId);
    if (!userId) throw new Error('缺少使用者 ID');
    const res = await this.api(`/users/${userId}/favorites/artists`, { limit, offset });
    return (res && res.items) ? res.items.map(item => item.item || item.artist || item) : [];
  }

  async getUserPlaylists() {
    const userId = this.auth?.userId || (this.user?.userId);
    if (!userId) throw new Error('缺少使用者 ID');
    const res = await this.api(`/users/${userId}/playlists`, { limit: 50 });
    return (res && res.items) ? res.items : [];
  }

  async getPlaylistTracks(playlistUuid) {
    const res = await this.api(`/playlists/${playlistUuid}/items`, { limit: 100 });
    return (res && res.items) ? res.items.map(item => this.normalizeTrack(item.item || item)) : [];
  }

  // ==========================================================
  // Audio Playback & Stream Manifest Resolution
  // ==========================================================

  _extractReplayGain(info, extra = null) {
    const pickNum = (val) => {
      if (val === null || val === undefined || val === '') return null;
      const n = Number(val);
      return Number.isFinite(n) ? n : null;
    };
    const src = info || {};
    const alt = extra || {};
    const out = {};
    const tg = pickNum(src.trackReplayGain ?? src.replayGain ?? alt.rgTrackGain);
    const tp = pickNum(src.trackPeakAmplitude ?? src.peak ?? alt.rgTrackPeak);
    const ag = pickNum(src.albumReplayGain ?? alt.rgAlbumGain);
    const ap = pickNum(src.albumPeakAmplitude ?? alt.rgAlbumPeak);
    if (tg !== null) out.rgTrackGain = tg;
    if (tp !== null && tp > 0) out.rgTrackPeak = tp;
    if (ag !== null) out.rgAlbumGain = ag;
    if (ap !== null && ap > 0) out.rgAlbumPeak = ap;
    if (tg !== null || ag !== null) out.rgSource = 'tag';
    return out;
  }

  async getTrackStreamUrl(trackId, preferredQuality = 'LOSSLESS') {
    const endpoint = `/tracks/${trackId}/playbackinfopostpaywall`;
    const params = {
      audioquality: preferredQuality,
      playbackmode: 'STREAM',
      assetpresentation: 'FULL'
    };

    try {
      const info = await this.api(endpoint, params);
      if (!info) throw new Error('無法取得串流播放資訊');
      info.requestedQuality = preferredQuality;

      // 1. DASH / BTS Manifest via Native Stream Resolver & Demuxer
      if ((info.manifestMimeType === 'application/dash+xml' || info.manifestMimeType === 'application/vnd.tidal.bts' || info.manifest) && info.manifest) {
        if (typeof window !== 'undefined' && window.electronAPI && window.electronAPI.tidalGetStreamUrl) {
          try {
            const res = await window.electronAPI.tidalGetStreamUrl(trackId, info);
            if (res && res.streamUrl) {
              return {
                url: res.streamUrl,
                filePath: res.filePath || null,
                mimeType: 'audio/flac',
                codecs: 'flac',
                bitDepth: res.bitDepth || info.bitDepth || 16,
                sampleRate: res.sampleRate || info.sampleRate || 44100,
                audioQuality: info.audioQuality || res.audioQuality || preferredQuality,
                manifest: info.manifest,
                manifestMimeType: info.manifestMimeType,
                ...this._extractReplayGain(info, res)
              };
            }
          } catch (e) {
            console.warn('[TIDAL] tidalGetStreamUrl failed, falling back:', e);
          }
        }
      }

      // 2. Direct BTS manifest fallback (Lossless / Hi-Res FLAC)
      if (info.manifestMimeType === 'application/vnd.tidal.bts' && info.manifest) {
        try {
          const btsJson = JSON.parse(atob(info.manifest));
          if (btsJson.urls && btsJson.urls.length > 0) {
            return {
              url: btsJson.urls[0],
              filePath: null,
              mimeType: btsJson.mimeType || 'audio/flac',
              codecs: btsJson.codecs || 'flac',
              bitDepth: info.bitDepth || 16,
              sampleRate: info.sampleRate || 44100,
              audioQuality: info.audioQuality || preferredQuality,
              manifest: info.manifest,
              manifestMimeType: info.manifestMimeType,
              ...this._extractReplayGain(info)
            };
          }
        } catch (e) {
          console.warn('[TIDAL] Failed to decode BTS manifest:', e);
        }
      }

      // 3. Direct URL fallback
      if (info.urls && info.urls[0]) {
        return {
          url: info.urls[0],
          mimeType: 'audio/flac',
          audioQuality: info.audioQuality || preferredQuality,
          ...this._extractReplayGain(info)
        };
      }

      // 4. Fallback: try LOSSLESS if HI_RES_LOSSLESS was unavailable
      if (preferredQuality === 'HI_RES_LOSSLESS') {
        return await this.getTrackStreamUrl(trackId, 'LOSSLESS');
      }

      throw new Error(info.error || '未找到合適的音訊串流連結');
    } catch (err) {
      console.error('[TIDAL] Get stream error for track', trackId, err);
      throw err;
    }
  }

  // ==========================================================
  // Catalog Discovery & Curated Collections
  // ==========================================================

  async getHomeModules(deviceType = 'TABLET') {
    return await this.api('/pages/home', { deviceType });
  }

  async getNewReleases(limit = 30) {
    try {
      const home = await this.getHomeModules('TABLET');
      if (home && home.rows) {
        const albMod = home.rows.flatMap(r => r.modules || []).find(m => m.type === 'ALBUM_LIST');
        if (albMod && albMod.pagedList && albMod.pagedList.items) {
          return albMod.pagedList.items.slice(0, limit).map(a => this.normalizeAlbum(a));
        }
      }
    } catch (e) {
      console.warn('[TIDAL] getHomeModules failed, falling back to search:', e);
    }
    const searchRes = await this.search('2026', limit, 'ALBUMS');
    return searchRes.albums || [];
  }

  async getHiResPicks(curatedTag = 'audiophile', limit = 30) {
    const queries = {
      audiophile: 'Audiophile Hi-Res Master',
      vocal: 'Vocal Audiophile',
      classical: 'Deutsche Grammophon Classical',
      jazz: 'Blue Note Jazz',
      pop: 'Master Hits'
    };
    const q = queries[curatedTag] || queries.audiophile;
    const res = await this.search(q, limit, 'ALBUMS');
    return res.albums || [];
  }

  async getOfficialPlaylists(category = 'audiophile', limit = 30) {
    const queries = {
      audiophile: 'Audiophile Hi-Res Master',
      masters: 'TIDAL Masters',
      relax: 'Relax Acoustic Chill',
      vocal: 'Audiophile Vocal',
      jazz: 'Blue Note Jazz Masters',
      classical: 'Classical Masterpieces',
      top: 'TIDAL Hits'
    };
    const q = queries[category] || queries.audiophile;
    const res = await this.search(q, limit, 'PLAYLISTS');
    return res.playlists || [];
  }

  async getPlaylist(playlistUuid) {
    const playlist = await this.api(`/playlists/${playlistUuid}`);
    const tracks = await this.getPlaylistTracks(playlistUuid);
    return {
      playlist,
      tracks
    };
  }

  // Cover image helper
  getCoverUrl(coverId, size = 640) {
    if (!coverId) return '';
    const str = String(coverId);
    if (/^https?:\/\//i.test(str)) return str;
    const cleanId = str.replace(/-/g, '/');
    return `https://resources.tidal.com/images/${cleanId}/${size}x${size}.jpg`;
  }

  // Playlist cover helper: editorial playlists' masonry `image` ids are frequently NOT hosted
  // on the image CDN (HTTP 403), while `squareImage` is reliably hosted and fits square cards.
  // Prefer squareImage first, then image; returns '' when neither exists.
  getPlaylistCoverUrl(playlist, size = 640) {
    if (!playlist) return '';
    const candidates = [playlist.squareImage, playlist.image];
    for (const id of candidates) {
      if (id) return this.getCoverUrl(id, size);
    }
    return '';
  }

  // Data Normalization to rooPlayer unified Track / Album format
  normalizeTrack(t, parentAlbum = null) {
    if (!t) return null;
    const artists = (t.artists && Array.isArray(t.artists)) 
      ? t.artists.map(a => a.name).join(', ') 
      : (t.artist ? t.artist.name : 'Unknown Artist');

    const albumTitle = parentAlbum ? parentAlbum.title : (t.album ? t.album.title : 'TIDAL Album');
    const coverId = parentAlbum ? (parentAlbum.cover || parentAlbum.coverId) : (t.album ? t.album.cover : null);
    const coverUrl = this.getCoverUrl(coverId, 640);

    const hasHiresTag = (t.mediaMetadata && t.mediaMetadata.tags && t.mediaMetadata.tags.includes('HIRES_LOSSLESS')) ||
                        (parentAlbum?.mediaMetadata?.tags && parentAlbum.mediaMetadata.tags.includes('HIRES_LOSSLESS'));
    const quality = (hasHiresTag || t.audioQuality === 'HI_RES_LOSSLESS' || t.audioQuality === 'HIRES' || (t.audioModes && t.audioModes.includes('HIRES_LOSSLESS'))) 
      ? 'HI_RES_LOSSLESS' 
      : (t.audioQuality || 'LOSSLESS');
    const qualityLabel = (quality === 'HI_RES_LOSSLESS' || quality === 'HIRES') ? 'Hi-Res FLAC' : 'Lossless FLAC';

    return {
      id: `tidal_${t.id}`,
      tidalId: t.id,
      isTidal: true,
      title: t.title || 'Unknown Title',
      artist: artists,
      album: albumTitle,
      duration: t.duration || 0,
      trackNumber: t.trackNumber || 1,
      discNumber: t.volumeNumber || 1,
      cover: coverUrl,
      year: t.streamStartDate ? new Date(t.streamStartDate).getFullYear() : (t.album?.releaseDate ? new Date(t.album.releaseDate).getFullYear() : ''),
      formatName: 'FLAC',
      audioQuality: quality,
      qualityLabel: qualityLabel,
      sampleRate: (quality === 'HI_RES_LOSSLESS' || quality === 'HIRES') ? 96000 : 44100,
      bitsPerSample: (quality === 'HI_RES_LOSSLESS' || quality === 'HIRES') ? 24 : 16,
      channels: 2,
      ...this._extractReplayGain(t)
    };
  }

  normalizeAlbum(a) {
    if (!a) return null;
    const rawArtists = (a.artists && Array.isArray(a.artists) && a.artists.length > 0)
      ? a.artists
      : (a.artist ? [a.artist] : []);
    const artists = rawArtists.length > 0
      ? rawArtists.map(ar => ar && ar.name).filter(Boolean).join(', ') || 'Unknown Artist'
      : 'Unknown Artist';
    const primaryArtistId = (rawArtists[0] && rawArtists[0].id) ? rawArtists[0].id : null;

    for (const ar of rawArtists) {
      if (ar && ar.id && ar.name) {
        this._rememberArtistEntry(ar);
      }
    }

    const coverUrl = this.getCoverUrl(a.cover, 640);
    if (typeof window !== 'undefined') {
      if (coverUrl && a.title && typeof window.seedAlbumCoverCache === 'function') {
        window.seedAlbumCoverCache(a.title, artists, coverUrl);
      }
      if (rawArtists.length > 0 && typeof window.seedArtistPortraitCache === 'function') {
        for (const ar of rawArtists) {
          if (ar && ar.name && ar.picture) {
            const picUrl = this.getCoverUrl(ar.picture, 750);
            if (picUrl) window.seedArtistPortraitCache(ar.name, picUrl);
          }
        }
      }
    }
    const hasHiresTag = (a.mediaMetadata && a.mediaMetadata.tags && a.mediaMetadata.tags.includes('HIRES_LOSSLESS'));
    const quality = (hasHiresTag || a.audioQuality === 'HI_RES_LOSSLESS' || a.audioQuality === 'HIRES' || (a.audioModes && a.audioModes.includes('HIRES_LOSSLESS'))) 
      ? 'HI_RES_LOSSLESS' 
      : (a.audioQuality || 'LOSSLESS');
    const qualityLabel = (quality === 'HI_RES_LOSSLESS' || quality === 'HIRES') ? 'Hi-Res 24-bit' : 'Lossless 16-bit';

    return {
      id: `tidal_album_${a.id}`,
      tidalId: a.id,
      isTidal: true,
      title: a.title || 'Unknown Album',
      artist: artists,
      artistId: primaryArtistId,
      cover: coverUrl,
      coverId: a.cover,
      year: a.releaseDate ? new Date(a.releaseDate).getFullYear() : '',
      releaseDate: a.releaseDate || '',
      numberOfTracks: a.numberOfTracks || 0,
      duration: a.duration || 0,
      audioQuality: quality,
      qualityLabel: qualityLabel,
      type: a.type || 'ALBUM',
      mediaMetadata: a.mediaMetadata,
      copyright: a.copyright || '',
      label: a.copyright ? a.copyright.replace(/^[℗©pPcC0-9\s,\.\-]+/, '').replace(/(under exclusive license to|licensed to|a division of).*$/i, '').trim() : ''
    };
  }
}

if (typeof window !== 'undefined') {
  window.TidalService = TidalService;
}
if (typeof module !== 'undefined' && module.exports) {
  module.exports = TidalService;
}
