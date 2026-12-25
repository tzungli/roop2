/*
 * 上一頁／下一頁
 *
 * 每一筆記錄是一個畫面：頁面、頁面上的內容（哪一張專輯、哪一個關鍵字），以及離開時的捲動位置與分頁。
 * 打開新內容會多一筆；切換分頁、排序與篩選不算一步，但回來時會還原。
 *
 * 會換掉畫面內容的函式：先呼叫 leave()（內容換掉之前），再呼叫 navigateTo() 或 enterInPage()。
 */
window.RooNav = (() => {
  const MAX_ENTRIES = 100;
  const SCROLL_SETTLE_MS = 10000;

  const entries = [{ view: 'overview', key: 'overview', data: {}, top: 0, search: '' }];
  let index = 0;
  let moves = 0;
  let captured = false; // 這次切換已經記下離開的畫面
  let restoring = false;
  let playerJustClosed = false;
  let pendingTop = null; // 內容還沒載入完，尚未捲到的位置
  let stopSettling = null;

  const el = (id) => document.getElementById(id);
  const shown = (id) => !!el(id) && el(id).style.display !== 'none';
  const setValue = (id, value) => { if (el(id)) el(id).value = value; };
  const activeData = (selector, attr) => document.querySelector(selector)?.getAttribute(attr) || '';
  const clickIfInactive = (selector) => {
    const btn = document.querySelector(selector);
    if (btn && !btn.classList.contains('active')) btn.click();
  };

  const albumKey = (album) => (album ? `${album.id || ''}|${canonicalAlbumKeyForJs(album)}` : '');

  // 重新掃描或編輯後專輯物件會換新，回來時改用目前曲庫裡的那一張
  function currentAlbum(album) {
    if (album.isTidal || state.albums.includes(album)) return album;
    const path = album.tracks && album.tracks[0] && album.tracks[0].filePath;
    return state.albums.find((a) => a && album.id && a.id === album.id)
      || (path && state.albums.find((a) => a && (a.tracks || []).some((t) => t && t.filePath === path)))
      || album;
  }

  // key：頁面上的內容；save／load：離開與回來時的狀態；home：從選單進入時回到該區的首頁
  const places = {
    albums: {
      key: () => (currentSearchQuery
        ? `q:${currentSearchQuery}`
        : [state.activeGenreFilter, state.activeSubGenreFilter, state.activeYearFilter].map((v) => v || '').join('|')),
      save: () => ({
        query: currentSearchQuery,
        searchTab: activeData('#searchFilterPills .pill.active', 'data-search-tab'),
        genre: state.activeGenreFilter,
        subGenre: state.activeSubGenreFilter,
        year: state.activeYearFilter,
        filter: state.activeFilter,
        sort: state.sortBy
      }),
      load: (d) => {
        if (d.filter !== state.activeFilter || d.sort !== state.sortBy || d.genre !== state.activeGenreFilter
          || d.subGenre !== state.activeSubGenreFilter || d.year !== state.activeYearFilter) viewDirtyState.albums = true;
        if (!d.query && currentSearchQuery) showAlbumList();
        else if (d.query !== currentSearchQuery) handleSearch(d.query);
        state.activeGenreFilter = d.genre;
        state.activeSubGenreFilter = d.subGenre;
        state.activeYearFilter = d.year;
        state.activeFilter = d.filter;
        state.sortBy = d.sort;
        setValue('albumSortSelect', d.sort);
        document.querySelectorAll('#albumFilters .pill').forEach((p) => {
          p.classList.toggle('active', p.getAttribute('data-filter') === d.filter);
        });
        if (d.query && d.searchTab) clickIfInactive(`#searchFilterPills .pill[data-search-tab="${d.searchTab}"]`);
      },
      home: () => {
        if (state.activeGenreFilter || state.activeYearFilter) {
          clearAlbumFilters();
          viewDirtyState.albums = true;
        }
        if (currentSearchQuery) {
          setSearchBox('');
          showAlbumList();
        }
      }
    },
    albumMerge: {
      load: () => window.RooAlbumMerge.load()
    },
    tracks: {
      save: () => ({ sort: state.trackSortBy }),
      load: (d) => {
        if (d.sort === state.trackSortBy) return;
        state.trackSortBy = d.sort;
        setValue('trackSortSelect', d.sort);
        viewDirtyState.tracks = true;
      }
    },
    genres: {
      save: () => ({ sort: state.genreSortBy }),
      load: (d) => {
        if (d.sort === state.genreSortBy) return;
        state.genreSortBy = d.sort;
        viewDirtyState.genres = true;
      }
    },
    albumDetail: {
      key: () => albumKey(state.activeAlbumDetail),
      save: () => ({
        album: state.activeAlbumDetail,
        tab: (document.querySelector('#albumDetailTablist [role="tab"][aria-selected="true"]') || {}).id
      }),
      load: (d, same) => {
        if (!same) openAlbumDetail(currentAlbum(d.album));
        if (d.tab && el(d.tab).getAttribute('aria-selected') !== 'true') el(d.tab).click();
      }
    },
    artistDetail: {
      key: () => `${state.currentArtistDetail}|${state.artistDetailSource.tidalId || ''}`,
      save: () => ({
        name: state.currentArtistDetail,
        tidalId: state.artistDetailSource.tidalId,
        fromCredits: state.artistDetailSource.fromCredits,
        tab: artistDetailTabState.activeTab,
        role: activeData('#creditPersonRoleTabs [aria-selected="true"]', 'data-person-role')
      }),
      load: (d, same) => {
        if (!same) {
          openArtistDetail(d.name, {
            initialTab: d.fromCredits ? 'credits' : 'auto',
            initialRole: d.role || 'all',
            tidalArtistId: d.tidalId || null
          });
        } else if (d.role) {
          const role = document.querySelector(`#creditPersonRoleTabs [data-person-role="${d.role}"]`);
          if (role && role.onclick && role.getAttribute('aria-selected') !== 'true') role.click();
        }
        setArtistDetailTab(d.tab, true);
      }
    },
    labelDetail: {
      key: () => state.currentLabelDetail,
      save: () => ({ label: state.currentLabelDetail }),
      load: (d, same) => { if (!same) openLabelDetail(d.label); }
    },
    genreDetail: {
      key: () => `${genreDetailState.genre}|${genreDetailState.subGenre}`,
      save: () => ({
        genre: genreDetailState.genre,
        subGenre: genreDetailState.subGenre,
        pages: Object.entries(_rgdPager).map(([name, p]) => [name, p.start, p.rows]),
        bioOpen: !el('rgdBioText').classList.contains('is-clamped')
      }),
      load: (d, same) => {
        if (!same) openGenreDetail(d.genre, d.subGenre);
        else applyView('genreDetail'); // 先顯示頁面才量得到欄數
        d.pages.forEach(([name, start, rows]) => Object.assign(_rgdPager[name], { start, rows }));
        el('rgdBioText').classList.toggle('is-clamped', !d.bioOpen);
        refreshGenreDetailLocalizedUI();
      }
    },
    playlists: {
      key: () => activePlaylistId || '',
      save: () => ({ id: activePlaylistId }),
      load: (d, same) => {
        activePlaylistId = d.id;
        if (!same) viewDirtyState.playlists = true;
      },
      home: () => {
        if (!activePlaylistId) return;
        activePlaylistId = null;
        viewDirtyState.playlists = true;
      }
    },
    tidal: {
      key: () => {
        if (shown('tidalPlaylistDetailView')) return `list:${currentTidalPlaylistDetail.uuid}`;
        return currentTidalTab === 'search' ? `q:${currentTidalQuery}` : '';
      },
      save: () => ({
        playlist: shown('tidalPlaylistDetailView') ? currentTidalPlaylistDetail : null,
        tab: currentTidalTab,
        query: currentTidalQuery,
        featured: activeData('#tidalFeaturedFilterChips .active', 'data-curated'),
        official: activeData('#tidalOfficialPlaylistChips .active', 'data-playlist-cat'),
        collection: ['btnTidalSubFavAlbums', 'btnTidalSubFavTracks', 'btnTidalSubPlaylists']
          .find((id) => el(id) && el(id).classList.contains('active'))
      }),
      load: (d, same) => {
        if (d.playlist) {
          if (!same) openTidalPlaylistDetail(d.playlist);
          return;
        }
        if (d.tab !== currentTidalTab) switchTidalTab(d.tab);
        else showTidalExplorer();
        if (d.tab === 'search') {
          setValue('tidalSearchInput', d.query);
          if (d.query !== currentTidalQuery) loadTidalSearch(d.query);
        }
        if (d.tab === 'featured') clickIfInactive(`#tidalFeaturedFilterChips [data-curated="${d.featured}"]`);
        if (d.tab === 'officialPlaylists') clickIfInactive(`#tidalOfficialPlaylistChips [data-playlist-cat="${d.official}"]`);
        if (d.tab === 'collection' && d.collection) clickIfInactive(`#${d.collection}`);
      },
      home: () => {
        if (currentTidalTab === 'search') switchTidalTab('featured');
        else showTidalExplorer();
      }
    },
    kkbox: {
      key: () => {
        if (kkboxNav.detail) return `list:${kkboxNav.detail.type}:${kkboxNav.detail.pl.id}`;
        return kkboxNav.tab === 'search' ? `q:${kkboxNav.query}` : '';
      },
      save: () => ({ detail: kkboxNav.detail, tab: kkboxNav.tab, query: kkboxNav.query }),
      load: (d, same) => {
        if (d.detail) {
          if (!same) kkboxNav.openDetail(d.detail.pl, d.detail.type);
          return;
        }
        if (d.tab !== kkboxNav.tab) kkboxNav.switchTab(d.tab);
        else if (kkboxNav.detail) kkboxNav.showExplorer();
        if (d.tab === 'search') {
          setValue('kkboxSearchInput', d.query);
          if (d.query !== kkboxNav.query) kkboxNav.search(d.query);
        }
      },
      home: () => {
        if (kkboxNav.tab === 'search') kkboxNav.switchTab('charts');
        else if (kkboxNav.detail) kkboxNav.showExplorer();
      }
    },
    radio: {
      key: () => (_radioCurrentCategory === 'search' ? `q:${_radioQuery}` : ''),
      save: () => ({ tab: _radioCurrentCategory, query: _radioQuery }),
      load: (d) => {
        if (d.tab !== 'search') {
          if (d.tab !== _radioCurrentCategory) loadRadioCategory(d.tab);
          return;
        }
        setValue('radioSearchInput', d.query);
        if (_radioCurrentCategory !== 'search' || d.query !== _radioQuery) runRadioSearch();
      },
      home: () => { if (_radioCurrentCategory === 'search') loadRadioCategory('featured'); }
    },
    podcast: {
      key: () => {
        if (shown('podcastDetailWrap')) return `show:${_podcastActiveShow.feedUrl}`;
        return _podcastCurrentTab === 'search' ? `q:${_podcastQuery}` : '';
      },
      save: () => ({
        show: shown('podcastDetailWrap') ? _podcastActiveShow : null,
        tab: _podcastCurrentTab,
        query: _podcastQuery
      }),
      load: (d, same) => {
        if (d.show) {
          if (!same) openPodcastShowDetail(d.show);
          return;
        }
        if (d.tab === 'search') {
          setValue('podcastSearchInput', d.query);
          if (_podcastCurrentTab === 'search' && d.query === _podcastQuery) showPodcastBrowse();
          else runPodcastSearch();
        } else if (d.tab !== _podcastCurrentTab) loadPodcastTab(d.tab);
        else showPodcastBrowse();
      },
      home: () => {
        if (_podcastCurrentTab === 'search') loadPodcastTab('tw');
        else showPodcastBrowse();
      }
    },
    settings: {
      save: () => ({ tab: activeData('.roo-settings-tab.active', 'data-settings-tab') }),
      load: (d) => {
        if (d.tab && d.tab !== activeData('.roo-settings-tab.active', 'data-settings-tab')) switchSettingsTab(d.tab);
      }
    },
    dsp: {
      save: () => ({ tab: activeData('.muse-sidebar .muse-chain-card.active', 'data-tab') }),
      load: (d) => {
        applyView('dsp'); // 等化器曲線要在頁面顯示後才畫得出來
        if (d.tab) switchMuseTab(d.tab);
      }
    }
  };

  function keyOf(view) {
    const place = places[view];
    const key = place && place.key ? place.key() : '';
    return key ? `${view}|${key}` : view;
  }

  // ---------- 捲動位置 ----------
  function refreshRows() {
    refreshVirtualRows(state.currentView);
  }

  function setTop(top) {
    const main = el('mainContent');
    if (!main) return;
    if (Math.abs(main.scrollTop - top) > 1) main.scrollTop = top;
    refreshRows();
  }

  // 回到原本的位置。內容陸續載入時高度會變，所以在使用者自己捲動之前持續對齊
  function settleAt(top) {
    if (stopSettling) stopSettling();
    setTop(top);
    if (!top) return;
    const view = document.querySelector('.content-view.active');
    const main = el('mainContent');
    if (!view || !main || typeof ResizeObserver !== 'function') return;
    pendingTop = top;
    const align = () => { if (Math.abs(main.scrollTop - top) > 1) setTop(top); };
    const observer = new ResizeObserver(align);
    observer.observe(view);
    requestAnimationFrame(() => { if (pendingTop === top) align(); });
    const onInput = (e) => {
      if (e.type === 'keydown' && (e.altKey || e.metaKey || e.ctrlKey)) return;
      if (e.type === 'pointerdown' && (e.button > 2 || !main.contains(e.target) || e.target.closest('.content-history-nav'))) return;
      stop();
    };
    const inputs = ['wheel', 'touchstart', 'pointerdown', 'keydown'];
    const timer = setTimeout(() => stop(), SCROLL_SETTLE_MS);
    function stop() {
      observer.disconnect();
      clearTimeout(timer);
      inputs.forEach((type) => window.removeEventListener(type, onInput, true));
      pendingTop = null;
      stopSettling = null;
    }
    inputs.forEach((type) => window.addEventListener(type, onInput, { capture: true, passive: true }));
    stopSettling = stop;
  }

  // ---------- 記錄 ----------
  function capture() {
    const entry = entries[index];
    const place = places[entry.view];
    entry.key = keyOf(entry.view);
    entry.data = place && place.save ? place.save() : {};
    entry.top = pendingTop !== null ? pendingTop : (el('mainContent') ? el('mainContent').scrollTop : 0);
    entry.nav = activeData('.nav-item.active', 'data-view');
    entry.player = playerJustClosed || isNowPlayingModalVisible();
  }

  // 在內容換掉之前記下目前的畫面。同一次操作中重複呼叫只算第一次
  function leave() {
    if (restoring || captured) return;
    cancelPendingSearch();
    capture();
    captured = true;
    setTimeout(() => { captured = false; }, 0);
  }

  // 內容已換好：不同的畫面多記一筆，並清掉「下一頁」。傳回是否為新的一筆
  function enter(view, replace = false) {
    if (restoring) return false;
    leave();
    captured = false;
    const key = keyOf(view);
    const entry = entries[index];
    const search = el('globalSearch') ? el('globalSearch').value.trim() : '';
    if (replace || key === entry.key) {
      Object.assign(entry, { view, key, search });
      return false;
    }
    moves++;
    entries.length = index + 1;
    entries.push({ view, key, data: {}, top: 0, search });
    if (entries.length > MAX_ENTRIES) entries.shift();
    index = entries.length - 1;
    updateButtons();
    return true;
  }

  function toTop() {
    if (restoring) return;
    settleAt(0);
  }

  // 同一頁內打開清單、節目或搜尋結果
  function enterInPage(view, replace = false) {
    if (state.currentView !== view) return;
    if (enter(view, replace)) toTop();
  }

  function restore(entry) {
    moves++;
    restoring = true;
    try {
      const place = places[entry.view];
      if (place && place.load) place.load(entry.data, keyOf(entry.view) === entry.key);
      applyView(entry.view);
      if (!document.querySelector(`.nav-item[data-view="${entry.view}"]`)) setActiveNavItem(entry.nav);
      setSearchBox(entry.search);
    } catch (e) {
      console.warn('[Nav] restore failed:', e);
      applyView(entry.view);
    } finally {
      restoring = false;
      captured = false;
    }
    entry.key = keyOf(entry.view);
    settleAt(entry.top);
    updateButtons();
    if (entry.player) {
      entry.player = false;
      if (getActiveNowPlayingTrack()) openNowPlayingModal();
    }
  }

  function step(delta) {
    const playerOpen = isNowPlayingModalVisible();
    if (delta < 0 && playerOpen) {
      closeNowPlayingModal();
      return true;
    }
    const target = entries[index + delta];
    if (!target) return false;
    leave();
    if (playerOpen) closeNowPlayingModal();
    playerJustClosed = false;
    index += delta;
    restore(target);
    return true;
  }

  // 頁面上的「返回」：剛從該區首頁進來就是上一頁，否則另外打開首頁
  function up(view) {
    const prev = entries[index - 1];
    if (prev && prev.view === view && prev.key === view) step(-1);
    else navigateTo(view);
  }

  // 清除搜尋：回到搜尋前的專輯清單，搜尋本身不留記錄
  function dropSearch() {
    const prev = entries[index - 1];
    if (restoring || !prev || prev.view !== 'albums' || prev.data.query) return false;
    captured = false;
    entries.length = index;
    index--;
    restore(prev);
    return true;
  }

  // 內容已刪除：拿掉它的記錄，並合併因此相鄰的相同畫面
  function forget(view, key) {
    const current = entries[index];
    current.key = keyOf(current.view);
    const kept = [];
    entries.forEach((entry) => {
      if (entry !== current && entry.key === `${view}|${key}`) return;
      const last = kept[kept.length - 1];
      if (last && last.key === entry.key) {
        if (entry === current) kept[kept.length - 1] = entry;
        return;
      }
      kept.push(entry);
    });
    entries.splice(0, entries.length, ...kept);
    index = entries.indexOf(current);
    updateButtons();
  }

  function updateButtons() {
    if (el('btnNavBack')) el('btnNavBack').disabled = index <= 0;
    if (el('btnNavForward')) el('btnNavForward').disabled = index >= entries.length - 1;
  }

  // 等待資料期間使用者若已到別的畫面，就不要再把他拉走
  function watch() {
    const from = moves;
    return () => moves !== from;
  }

  function playerClosed() {
    playerJustClosed = true;
    setTimeout(() => { playerJustClosed = false; }, 0);
  }

  function bind() {
    const go = (e, delta) => {
      e.preventDefault();
      if (!isDialogBlocking()) step(delta);
    };
    if (el('btnNavBack')) el('btnNavBack').addEventListener('click', () => step(-1));
    if (el('btnNavForward')) el('btnNavForward').addEventListener('click', () => step(1));
    window.addEventListener('mouseup', (e) => {
      if (e.button === 3) go(e, -1);
      else if (e.button === 4) go(e, 1);
    });
    window.addEventListener('keydown', (e) => {
      const plain = !e.ctrlKey && !e.shiftKey;
      const alt = plain && e.altKey && !e.metaKey && !window.rooIsMac;
      const cmd = plain && e.metaKey && !e.altKey && window.rooIsMac;
      if (e.key === 'BrowserBack' || (alt && e.key === 'ArrowLeft') || (cmd && e.key === '[')) go(e, -1);
      else if (e.key === 'BrowserForward' || (alt && e.key === 'ArrowRight') || (cmd && e.key === ']')) go(e, 1);
    });
    updateButtons();
  }

  return {
    bind, leave, enter, enterInPage, toTop, up, dropSearch, forget, watch, playerClosed,
    back: () => step(-1),
    goHome: (view) => { if (!restoring && places[view] && places[view].home) places[view].home(); },
    isRestoring: () => restoring
  };
})();
