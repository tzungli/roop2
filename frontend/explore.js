/* 探索曲庫以外的音樂：藝人頁的人物關係、相近藝人與作品年表（預設關閉）。 */
(function () {
  'use strict';

  const ARTISTS_KEY = 'rooplayer_explore_artists';
  const SIMILAR_KEY = 'rooplayer_explore_similar';
  const AUTO_PAGES = 3;
  const ROWS_SHOWN = 60;
  const api = () => window.electronAPI || {};
  const el = (id) => document.getElementById(id);

  const GROUP_LABELS = {
    alias: '其他名義', member: '成員', band: '所屬團體', subgroup: '子團體', collaboration: '合作計畫',
    orchestra: '指揮的樂團', conductor: '指揮', teacher: '老師', student: '學生', support: '協力樂手',
  };
  const KIND_LABELS = { album: '專輯', ep: 'EP', live: '現場', compilation: '合輯', other: '其他' };

  let seq = 0;
  let page = null; // { seq, name, names, artist, pages, list, kind, all, tidal, missingOnly }
  // 從人物關係點進來時已經知道是哪一位，不必再用名字辨認
  const exactArtists = new Map();

  function isOn(key) {
    try { return localStorage.getItem(key) === '1'; } catch (_) { return false; }
  }

  const isCurrent = (p) => p.seq === seq && state.currentArtistDetail === p.name;

  function show(id, visible) {
    const node = el(id);
    if (node) node.style.display = visible ? '' : 'none';
  }

  function button(className, text, onClick) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = className;
    b.textContent = text;
    b.addEventListener('click', onClick);
    return b;
  }

  function hint(text, retry) {
    const box = document.createElement('div');
    box.className = 'empty-hint explore-hint';
    const label = document.createElement('span');
    label.textContent = text;
    box.appendChild(label);
    if (retry) box.appendChild(button('btn btn-secondary btn-compact', '重試', retry));
    return box;
  }

  function loading() {
    const box = document.createElement('div');
    box.className = 'bio-loading';
    box.innerHTML = '<span class="spinner"></span>';
    return box;
  }

  function openExternal(url) {
    if (api().openExternal) api().openExternal(url);
    else window.open(url, '_blank', 'noopener');
  }

  const localAlbumCount = (name) => getArtistDetailLocalItems(name).localAlbums.length;

  function personChip(name, details, onClick) {
    const chip = document.createElement('button');
    chip.type = 'button';
    chip.className = 'credit-person-chip';
    const label = document.createElement('span');
    label.setAttribute('data-i18n-skip', '');
    label.textContent = name;
    chip.appendChild(label);
    details.filter(Boolean).forEach((text) => {
      const detail = document.createElement('span');
      detail.className = 'credit-role-detail';
      detail.textContent = text;
      chip.appendChild(detail);
    });
    chip.addEventListener('click', onClick);
    return chip;
  }

  // ---------- 這是哪一位 ----------
  async function pick(p, artist) {
    exactArtists.delete(p.name.toLowerCase());
    try {
      await api().chooseExploreArtistNative(p.names[0], artist);
    } catch (_) {
      showToast('無法儲存，請稍後再試');
      return;
    }
    if (isCurrent(p)) startArtist(p);
  }

  function renderChoices(p, choices) {
    show('exploreRelationsSection', false);
    show('exploreReleasesSection', true);
    show('btnExploreCorrect', false);
    show('exploreReleaseKinds', false);
    show('exploreReleasesMore', false);
    show('artistMissingAlbumsSection', true);
    el('exploreReleasesCount').textContent = '';
    el('exploreArtistNote').textContent = '';
    const box = el('exploreReleasesList');
    box.className = 'credit-chip-wrap';
    box.innerHTML = '';
    const question = document.createElement('span');
    question.className = 'explore-question';
    question.textContent = '這是哪一位？';
    box.appendChild(question);
    choices.forEach((c) => box.appendChild(personChip(c.name, [c.disambiguation], () => pick(p, c))));
    box.appendChild(button('credit-person-chip', '都不是', () => pick(p, null)));
  }

  async function correct() {
    const p = page;
    if (!p) return;
    let choices;
    try {
      choices = await api().getExploreChoicesNative(p.names);
    } catch (_) {
      showToast('MusicBrainz 忙碌中，請稍後再試');
      return;
    }
    if (isCurrent(p)) renderChoices(p, choices);
  }

  // ---------- 人物關係 ----------
  async function loadRelations(p) {
    let relations;
    try {
      relations = await api().getExploreRelationsNative(p.artist.artistId);
    } catch (_) {
      return;
    }
    if (!isCurrent(p)) return;
    const box = el('exploreRelationsList');
    box.innerHTML = '';
    const groups = new Map();
    relations.forEach((r) => groups.set(r.group, [...(groups.get(r.group) || []), r]));
    groups.forEach((people, group) => {
      const row = document.createElement('div');
      row.className = 'album-credit-role-row';
      const label = document.createElement('div');
      label.className = 'album-credit-role-label';
      label.textContent = GROUP_LABELS[group] || group;
      const chips = document.createElement('div');
      chips.className = 'credit-chip-wrap';
      people.forEach((r) => {
        const count = localAlbumCount(r.name);
        chips.appendChild(personChip(r.name, [r.years, count ? `曲庫 ${count} 張` : ''], () => {
          exactArtists.set(r.name.toLowerCase(), { artistId: r.artistId, name: r.name, kind: '', disambiguation: r.disambiguation });
          openArtistDetail(r.name);
        }));
      });
      row.append(label, chips);
      box.appendChild(row);
    });
    show('exploreRelationsSection', relations.length > 0);
  }

  // ---------- 作品年表 ----------
  // 年表與 TIDAL 尚未收藏的專輯合成一份：同一張只出現一次，年表沒有的接在後面
  function mergedReleases(p) {
    const byTitle = new Map();
    p.tidal.forEach((a) => byTitle.set(normalizeAlbumMatch(a.title), a));
    const matched = new Set();
    const rows = p.list.releases.map((r) => {
      const title = normalizeAlbumMatch(r.title);
      const tidal = byTitle.get(title);
      if (!tidal) return r;
      matched.add(title);
      return r.ownedAlbum ? r : { ...r, tidal };
    });
    p.tidal.forEach((a) => {
      if (matched.has(normalizeAlbumMatch(a.title))) return;
      const type = String(a.type || '').toUpperCase();
      const kind = type === 'EP' ? 'ep' : type === 'SINGLE' ? 'other' : type === 'COMPILATION' ? 'compilation' : 'album';
      rows.push({ title: a.title, artist: a.artist, date: String(a.releaseDate || a.year || ''), kind, tidal: a });
    });
    return rows.sort((a, b) => String(b.date).localeCompare(String(a.date)));
  }

  async function openRelease(p, release, row) {
    if (release.tidal) {
      openAlbumDetail(release.tidal);
      return;
    }
    if (release.ownedAlbum) {
      const album = resolveLibraryOrVirtualAlbum(release.ownedAlbum);
      if (album) {
        openAlbumDetail(album);
        return;
      }
    }
    if (!window.tidalService || !window.tidalService.isLoggedIn) {
      openExternal(`https://musicbrainz.org/release-group/${encodeURIComponent(release.groupId)}`);
      return;
    }
    row.disabled = true;
    try {
      const title = normalizeAlbumMatch(release.title);
      const albums = (await window.tidalService.searchAlbumVersions(release.title, p.name)) || [];
      const hits = albums.filter((a) => a && normalizeAlbumMatch(a.title) === title
        && artistNameMatches(a.artist, p.name, release.artist));
      const year = Number(String(release.date).slice(0, 4)) || 0;
      const gap = (a) => (year && Number(a.year) ? Math.abs(Number(a.year) - year) : 99);
      const hit = hits.sort((a, b) => gap(a) - gap(b))[0];
      if (!isCurrent(p) || state.currentView !== 'artistDetail') return;
      if (hit) openAlbumDetail(hit);
      else showToast('TIDAL 找不到這張專輯');
    } catch (_) {
      showToast('無法連線 TIDAL，請稍後再試');
    } finally {
      row.disabled = false;
    }
  }

  function releaseRow(p, release) {
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'work-recording-row';
    const fallback = createSvgCover(release.title, release.artist, '#27272a', '#09090b');
    const own = release.ownedAlbum;
    const cover = (own && formatCoverSrc(own.coverPath, 128))
      || (release.tidal && formatCoverSrc(release.tidal.cover, 128))
      || `https://coverartarchive.org/release-group/${encodeURIComponent(release.groupId)}/front-250`;
    row.innerHTML = `
      <img src="${escapeXml(cover)}" alt="" loading="lazy" decoding="async">
      <span class="work-recording-main">
        <span class="work-recording-who" data-i18n-skip title="${escapeXml(release.title)}">${escapeXml(release.title)}</span>
        <span class="work-recording-year">${escapeXml(String(release.date).slice(0, 4))}</span>
      </span>
      ${own ? '<span class="explore-owned">已在曲庫</span>' : ''}
      ${release.tidal ? '<span class="platform-tag tidal">TIDAL</span>' : ''}`;
    const img = row.querySelector('img');
    img.addEventListener('error', () => { img.src = fallback; }, { once: true });
    row.addEventListener('click', () => openRelease(p, release, row));
    return row;
  }

  function renderKinds(p, releases, canFilter) {
    const box = el('exploreReleaseKinds');
    const counts = {};
    releases.forEach((r) => { counts[r.kind] = (counts[r.kind] || 0) + 1; });
    const kinds = Object.keys(KIND_LABELS).filter((k) => counts[k]);
    if (!kinds.includes(p.kind)) p.kind = kinds[0] || 'album';
    box.innerHTML = '';
    kinds.forEach((kind) => {
      const tab = button('credit-role-tab', `${KIND_LABELS[kind]} ${counts[kind]}`, () => {
        p.kind = kind;
        p.all = false;
        renderReleases(p);
      });
      tab.setAttribute('role', 'tab');
      tab.setAttribute('aria-selected', kind === p.kind ? 'true' : 'false');
      box.appendChild(tab);
    });
    if (canFilter) {
      const filter = button('btn btn-secondary btn-compact explore-missing-only', '只看未收藏', () => {
        p.missingOnly = !p.missingOnly;
        p.all = false;
        renderReleases(p);
      });
      filter.setAttribute('aria-pressed', p.missingOnly ? 'true' : 'false');
      box.appendChild(filter);
    }
    show('exploreReleaseKinds', kinds.length > 1 || canFilter);
  }

  function renderReleases(p, note = null) {
    const { loaded, total } = p.list;
    const merged = mergedReleases(p);
    const owned = merged.filter((r) => r.ownedAlbum).length;
    const releases = p.missingOnly ? merged.filter((r) => !r.ownedAlbum) : merged;
    renderKinds(p, releases, owned > 0 && owned < merged.length);
    show('artistMissingAlbumsSection', false);
    const all = total + merged.length - p.list.releases.length;
    el('exploreReleasesCount').textContent = owned ? `共 ${all} 張・曲庫有 ${owned} 張` : `共 ${all} 張`;
    const box = el('exploreReleasesList');
    box.className = 'work-recordings';
    box.innerHTML = '';
    const shown = releases.filter((r) => r.kind === p.kind);
    const frag = document.createDocumentFragment();
    (p.all ? shown : shown.slice(0, ROWS_SHOWN)).forEach((r) => frag.appendChild(releaseRow(p, r)));
    box.appendChild(frag);
    const more = el('exploreReleasesMore');
    more.innerHTML = '';
    if (!p.all && shown.length > ROWS_SHOWN) {
      more.appendChild(button('btn btn-secondary btn-compact', '顯示全部', () => { p.all = true; renderReleases(p); }));
    }
    if (note) more.appendChild(note);
    else if (loaded < total) {
      more.appendChild(button('btn btn-secondary btn-compact', `繼續載入（${loaded} / ${total}）`, () => loadReleases(p, p.pages + AUTO_PAGES)));
    }
    show('exploreReleasesMore', more.childElementCount > 0);
  }

  async function loadReleases(p, upTo) {
    while (p.pages < upTo) {
      if (p.list) renderReleases(p, loading());
      let list;
      try {
        list = await api().getExploreReleasesNative(p.artist.artistId, p.names, p.pages + 1);
      } catch (_) {
        if (!isCurrent(p)) return;
        const busy = hint('MusicBrainz 忙碌中', () => loadReleases(p, upTo));
        if (p.list) renderReleases(p, busy);
        else el('exploreReleasesList').replaceChildren(busy);
        return;
      }
      if (!isCurrent(p)) return;
      p.list = list;
      p.pages += 1;
      if (list.loaded >= list.total) break;
    }
    if (p.list.total) renderReleases(p);
    else {
      show('exploreReleasesSection', false);
      show('artistMissingAlbumsSection', true);
    }
  }

  async function startArtist(p) {
    p.artist = null;
    p.list = null;
    p.pages = 0;
    show('exploreRelationsSection', false);
    show('artistMissingAlbumsSection', true);
    show('exploreReleasesSection', true);
    show('exploreReleaseKinds', false);
    show('exploreReleasesMore', false);
    show('btnExploreCorrect', false);
    el('exploreReleasesCount').textContent = '';
    el('exploreArtistNote').textContent = '';
    const box = el('exploreReleasesList');
    box.className = 'work-recordings';
    box.replaceChildren(loading());

    const exact = exactArtists.get(p.name.toLowerCase());
    let answer;
    try {
      answer = exact ? { status: 'found', artist: exact } : await api().findExploreArtistNative(p.names);
    } catch (_) {
      if (isCurrent(p)) box.replaceChildren(hint('MusicBrainz 忙碌中', () => startArtist(p)));
      return;
    }
    if (!isCurrent(p)) return;
    if (answer.status === 'choose') {
      renderChoices(p, answer.choices);
      return;
    }
    if (answer.status === 'none') {
      show('exploreReleasesSection', false);
      return;
    }
    show('btnExploreCorrect', true);
    if (answer.status !== 'found') {
      box.replaceChildren();
      return;
    }
    p.artist = answer.artist;
    el('exploreArtistNote').textContent = answer.artist.disambiguation || '';
    loadRelations(p);
    loadReleases(p, AUTO_PAGES);
  }

  // ---------- 相近藝人 ----------
  async function loadSimilar(p, localAlbums) {
    const tidal = window.tidalService;
    if (!tidal || !tidal.isLoggedIn) return;
    let similar = [];
    try {
      let id = (localAlbums.find((a) => a && a.artistId) || {}).artistId || null;
      for (const name of p.names) {
        if (id) break;
        const hit = await tidal.searchArtist(name);
        if (!isCurrent(p)) return;
        if (hit && hit.id && artistKeysMatch(hit.name, name)) id = hit.id;
      }
      if (id) similar = await tidal.getSimilarArtists(id, 20);
    } catch (_) {}
    if (!isCurrent(p)) return;
    const box = el('exploreSimilarList');
    box.innerHTML = '';
    similar.filter((a) => a && a.name).forEach((a) => {
      const count = localAlbumCount(a.name);
      box.appendChild(personChip(a.name, [count ? `曲庫 ${count} 張` : ''], () => openArtistDetail(a.name)));
    });
    show('exploreSimilarSection', box.childElementCount > 0);
  }

  function renderArtist(name, localAlbums, missingAlbums) {
    seq += 1;
    show('artistMissingAlbumsSection', true);
    ['exploreRelationsSection', 'exploreSimilarSection', 'exploreReleasesSection'].forEach((id) => show(id, false));
    if (!name || isUnknownArtist(name) || !el('exploreReleasesSection')) return;
    page = { seq, name, names: extractArtistNameVariants(name), kind: 'album', all: false, tidal: [], missingOnly: false };
    const p = page;
    Promise.resolve(missingAlbums).then((albums) => {
      if (!isCurrent(p) || !albums || !albums.length) return;
      p.tidal = albums;
      if (p.list && p.list.total) renderReleases(p);
    });
    if (isOn(ARTISTS_KEY) && api().findExploreArtistNative) startArtist(page);
    if (isOn(SIMILAR_KEY)) loadSimilar(page, localAlbums || []);
  }

  // ---------- 設定 ----------
  function bindToggle(id, key) {
    const box = el(id);
    const label = el(`${id}Label`);
    if (!box) return;
    const sync = () => {
      box.checked = isOn(key);
      if (label) label.textContent = box.checked ? '是' : '否';
    };
    box.addEventListener('change', () => {
      try { localStorage.setItem(key, box.checked ? '1' : '0'); } catch (_) {}
      sync();
      if (state.currentArtistDetail) {
        const { localAlbums } = getArtistDetailLocalItems(state.currentArtistDetail);
        renderArtist(state.currentArtistDetail, localAlbums, page && page.name === state.currentArtistDetail ? page.tidal : []);
      }
    });
    sync();
  }

  function init() {
    bindToggle('toggleExploreArtists', ARTISTS_KEY);
    bindToggle('toggleExploreSimilar', SIMILAR_KEY);
    if (el('btnExploreCorrect')) el('btnExploreCorrect').addEventListener('click', correct);
  }

  window.RooExplore = { renderArtist };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
