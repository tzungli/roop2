/* 專輯頁：同一首歌的其他版本，以及關聯圖分頁。比對與計分在 crates/roo-library 的 relations.rs。 */
(function () {
  'use strict';

  const SONGS_SHOWN = 6;
  const VERSIONS_SHOWN = 6;
  const GROUPS = [['people', '人員'], ['song', '同一首歌'], ['engineer', '錄音工程'], ['label', '發行公司']];

  const el = (id) => document.getElementById(id);
  const api = () => window.electronAPI || {};
  const target = (album) => ({ albumId: String(album.id || ''), title: album.title || '', artist: album.artist || '' });

  function coverHtml(album, size) {
    const blank = createSvgCover(album.albumTitle, album.albumArtist, '#27272a', '#09090b');
    return `<img src="${escapeXml(formatCoverSrc(album.coverPath, size > 64 ? 256 : 128) || blank)}" alt="" loading="lazy" style="width:${size}px;height:${size}px">`;
  }

  /** 封面讀不到時改用內建封面。 */
  function guardCovers(root) {
    root.querySelectorAll('img').forEach((img) => {
      img.onerror = () => { img.onerror = null; img.src = createSvgCover('', '', '#27272a', '#09090b'); };
    });
  }

  // ---------- 同一首歌的其他版本 ----------
  let versionsSeq = 0;

  function playVersion(version) {
    const album = resolveLibraryOrVirtualAlbum(version);
    const at = album && Array.isArray(album.tracks) ? album.tracks.findIndex((t) => version.trackIds.includes(String(t.id))) : -1;
    if (at >= 0) playTrackList(album.tracks, at);
  }

  /** 小標籤：封面、演出者、年份與播放。同一位演出者有好幾個版本時才列出專輯名稱。 */
  function versionChip(version, repeated) {
    const chip = document.createElement('div');
    chip.className = 'song-version';
    const who = version.performer || version.albumArtist;
    chip.innerHTML = `
      <button type="button" class="song-version-open" data-i18n-skip title="${escapeXml(`${who}\n${version.albumTitle}`)}">
        ${coverHtml(version, 28)}
        <span class="song-version-who">${escapeXml(who)}</span>
        ${repeated ? `<span class="song-version-album">${escapeXml(version.albumTitle)}</span>` : ''}
        ${version.year ? `<span class="song-version-year">${version.year}</span>` : ''}
      </button>
      ${version.verified ? '' : '<span class="song-version-doubt" title="只比對到歌名，詞曲作者尚未確認">?</span>'}
      <button type="button" class="song-version-play" title="播放這個版本" aria-label="播放這個版本">
        <svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15l12-7.5z"/></svg>
      </button>`;
    guardCovers(chip);
    const [open, play] = chip.querySelectorAll('button');
    open.addEventListener('click', () => {
      const album = resolveLibraryOrVirtualAlbum(version);
      if (album) openAlbumDetail(album);
    });
    play.addEventListener('click', () => playVersion(version));
    return chip;
  }

  function songRow(song) {
    const row = document.createElement('div');
    row.className = 'song-versions';
    const title = song.composer ? `${song.composer}：${song.title}` : song.title;
    row.innerHTML = `<div class="song-versions-title" data-i18n-skip title="${escapeXml(title)}">${escapeXml(title)}</div><div class="song-versions-list"></div>`;
    const count = {};
    song.versions.forEach((v) => { count[v.performer] = (count[v.performer] || 0) + 1; });
    const chips = song.versions.map((v) => versionChip(v, count[v.performer] > 1));
    const list = row.lastElementChild;
    // 只差一個時直接列出，不必多一個按鈕
    const shown = chips.length > VERSIONS_SHOWN + 1 ? VERSIONS_SHOWN : chips.length;
    list.append(...chips.slice(0, shown));
    if (shown < chips.length) {
      const more = document.createElement('button');
      more.type = 'button';
      more.className = 'song-versions-more';
      more.title = '顯示全部';
      more.textContent = `+${chips.length - shown}`;
      more.addEventListener('click', () => {
        more.replaceWith(...chips.slice(shown));
        chips[shown].querySelector('button').focus();
      });
      list.appendChild(more);
    }
    return row;
  }

  function drawVersions(songs, all) {
    el('albumWorksList').replaceChildren(...(all ? songs : songs.slice(0, SONGS_SHOWN)).map(songRow));
    const more = el('btnAlbumWorksAll');
    more.style.display = !all && songs.length > SONGS_SHOWN ? '' : 'none';
    more.onclick = () => drawVersions(songs, true);
  }

  async function renderVersions(album) {
    const section = el('albumWorksSection');
    if (!section || !api().getSongVersionsNative) return;
    const seq = ++versionsSeq;
    if (section._album !== album) section.style.display = 'none';
    section._album = album;
    const songs = await api().getSongVersionsNative(target(album)).catch(() => []);
    if (seq !== versionsSeq || state.activeAlbumDetail !== album) return;
    section.style.display = songs.length ? '' : 'none';
    drawVersions(songs, false);
  }

  // ---------- 關聯圖 ----------
  let creditsPending = null; // 正在載入曲目或製作人員的專輯

  /** 不在曲庫的 TIDAL 專輯要附上曲目，後端才比對得到。 */
  function outsideTracks(album) {
    const tidalId = String(album.tidalId || album.tidalAlbumId || '').replace(/^tidal_(?:album_)?/, '');
    if (!album.isTidal || !tidalId || (state.albums || []).some((a) => a === album || a.id === album.id)) return null;
    return (album.tracks || []).map((t) => ({
      id: t.id, tidalId: t.tidalId, isTidal: true, tidalAlbumId: tidalId, title: t.title, artist: t.artist || album.artist,
      album: album.title, albumArtist: album.artist, genre: album.genre, year: album.year, cover: album.cover, duration: t.duration,
    }));
  }

  let page = null; // 目前專輯頁的專輯
  let center = null; // 圖中央的專輯，可以不是專輯頁的那一張
  let graph = null;
  let selected = null; // 專輯的序號，或原因的代號
  let graphSeq = 0;
  let drawnWidth = 0;
  let limit = 0;
  let without = new Set();
  let verifiedOnly = false;

  const colour = (reason) => `var(--relation-${reason.group})`;
  const quoted = (reason) => (reason.kind === 'song' || reason.kind === 'recording' ? `〈${reason.name}〉` : reason.name);
  const roles = (names) => names.map((r) => `<span>${escapeXml(getCreditRoleLabel(r))}</span>`).join('');
  const isPick = (n) => typeof selected === 'number' && n === selected;

  function reasonHtml(r) {
    const line = (label, list) => (list.length
      ? `<p class="relation-songs"><span>${label}</span><span data-i18n-skip>${list.map((s) => `〈${escapeXml(s)}〉`).join('')}</span></p>` : '');
    let what;
    if (r.kind === 'song') what = `<p><span>${r.verified ? '不同演出者，詞曲作者相符' : '不同演出者，只比對到歌名'}</span></p>`;
    else if (r.kind === 'recording') what = '<p><span>同一位演出者的同一首歌</span></p>';
    else if (r.kind === 'label') what = '<p><span>發行公司相同</span></p>';
    else if (r.kind === 'guest') what = `<p><span>${r.isOwnArtist ? '中央專輯的歌手，也在這張演出' : '這張的歌手，也在中央專輯演出'}</span></p>`;
    else if (r.kind === 'crossover') {
      what = r.isOwnArtist
        ? `<p><span>中央專輯的歌手，在這張擔任</span>${roles(r.rolesThere)}</p>`
        : `<p><span>這張的歌手，在中央專輯擔任</span>${roles(r.rolesHere)}</p>`;
    } else if (r.rolesHere.join() === r.rolesThere.join()) what = `<p>${roles(r.rolesHere)}</p>`;
    else what = `<p><span>這張</span>${roles(r.rolesThere)}</p><p><span>中央</span>${roles(r.rolesHere)}</p>`;
    // 歌手本人的那一邊是整張專輯，不必列曲目
    const ofArtist = r.kind === 'guest' || r.kind === 'crossover';
    const doubt = !r.verified && r.kind !== 'song' ? '<p><span>可能是同名的另一個人</span></p>' : '';
    return `<li class="relation-reason" style="--c:${colour(r)}"><b data-i18n-skip>${escapeXml(quoted(r))}</b>${what}${doubt}
      ${ofArtist && !r.isOwnArtist ? '' : line('這張', r.songsThere)}${ofArtist && r.isOwnArtist ? '' : line('中央', r.songsHere)}</li>`;
  }

  function headHtml(album) {
    return `<div class="relation-head">${coverHtml(album, 72)}<div data-i18n-skip><h4>${escapeXml(album.albumTitle)}</h4>
      <p>${escapeXml(album.albumArtist)}</p><p>${album.year || ''}</p></div></div>`;
  }

  function drawSide() {
    const side = el('relationSide');
    const one = typeof selected === 'number' ? graph.nodes[selected] : null;
    if (one) {
      side.innerHTML = `${headHtml(one)}
        <div class="relation-actions"><button type="button" class="btn btn-primary btn-compact" data-open>開啟專輯</button>
        <button type="button" class="btn btn-secondary btn-compact" data-center>以這張為中心</button></div>
        <ul>${one.reasons.map(reasonHtml).join('')}</ul>
        ${one.reasonCount > one.reasons.length ? `<p class="relation-count">還有 ${one.reasonCount - one.reasons.length} 個原因</p>` : ''}`;
    } else {
      const shown = graph.nodes.map((n, i) => [n, i]).filter(([n]) => selected === null || n.reasons.some((r) => r.id === selected));
      side.innerHTML = `${headHtml(graph.center)}
        <p class="relation-count">共 ${graph.total} 張關聯專輯</p>
        ${shown.map(([n, i]) => `<button type="button" class="relation-item" data-node="${i}">${coverHtml(n, 40)}
          <span data-i18n-skip><b>${escapeXml(n.albumTitle)}</b><small>${escapeXml(n.albumArtist)}</small></span>
          <span class="relation-strength" title="關聯強度">${n.strength}</span></button>`).join('')}`;
    }
    side.scrollTop = 0;
    guardCovers(side);
  }

  /** 淡化和選取無關的部分。 */
  function mark() {
    const stage = el('relationStage');
    let on = null;
    if (typeof selected === 'number') {
      on = new Set([selected]);
      graph.links.forEach(([a, b]) => { if (a === selected) on.add(b); else if (b === selected) on.add(a); });
    } else if (selected !== null) {
      on = new Set(graph.nodes.map((_, i) => i).filter((i) => graph.nodes[i].reasons.some((r) => r.id === selected)));
    }
    stage.querySelectorAll('.relation-node[data-node]').forEach((n) => {
      const at = Number(n.dataset.node);
      n.classList.toggle('is-dim', !!on && !on.has(at));
      n.setAttribute('aria-pressed', String(isPick(at)));
    });
    stage.querySelectorAll('.relation-hub').forEach((h) => {
      const linked = typeof selected === 'number' ? graph.nodes[selected].reasons.some((r) => r.id === h.dataset.hub) : h.dataset.hub === selected;
      h.classList.toggle('is-dim', !!on && !linked);
      h.setAttribute('aria-pressed', String(h.dataset.hub === selected));
    });
    stage.querySelectorAll('line[data-to]').forEach((l) => {
      const to = l.dataset.to.split(' ').map(Number);
      l.classList.toggle('is-dim', !!on && !to.some((t) => (typeof selected === 'number' ? t === selected : on.has(t))));
    });
    stage.querySelectorAll('line[data-pair]').forEach((l) => l.classList.toggle('is-shown', l.dataset.pair.split(' ').map(Number).some(isPick)));
  }

  /** 把重疊的項目推開。 */
  function spread(items, W, H) {
    for (let round = 0; round < 1600; round++) {
      let moved = false;
      for (let i = 0; i < items.length; i++) {
        for (let j = i + 1; j < items.length; j++) {
          const a = items[i];
          const b = items[j];
          const ox = (a.w + b.w) / 2 - Math.abs(a.x - b.x);
          const oy = (a.h + b.h) / 2 - Math.abs(a.y - b.y);
          if (ox <= 0 || oy <= 0) continue;
          moved = true;
          const part = !a.fixed && !b.fixed ? 0.4 : 0.8;
          const axis = ox < oy ? 'x' : 'y';
          const d = (b[axis] >= a[axis] ? 1 : -1) * Math.min(ox, oy) * part;
          if (!a.fixed) a[axis] -= d;
          if (!b.fixed) b[axis] += d;
        }
      }
      items.forEach((m) => {
        if (m.fixed) return;
        m.x = Math.max(m.w / 2 + 4, Math.min(W - m.w / 2 - 4, m.x));
        m.y = Math.max(m.h / 2 + 4, Math.min(H - m.h / 2 - 4, m.y));
      });
      if (!moved) return;
    }
  }

  function drawStage() {
    const stage = el('relationStage');
    const W = stage.clientWidth;
    const H = stage.clientHeight;
    drawnWidth = W;
    if (!W || !graph || !graph.nodes.length) return;
    const small = W < 620;
    const nodeW = small ? 88 : 124;
    const cx = W / 2;
    const cy = H / 2;
    const nodes = graph.nodes.map((n, at) => ({ n, at, near: Math.sqrt(n.strength / 100) }));

    // 主要原因選最多專輯共用的那一個，讓同一原因的專輯聚在一起
    const strong = (n) => n.reasons.filter((r) => r.points >= 0.65 * n.reasons[0].points);
    const shared = {};
    nodes.forEach(({ n }) => strong(n).forEach((r) => { shared[r.id] = (shared[r.id] || 0) + 1; }));
    const hubs = new Map();
    nodes.forEach((m) => {
      m.main = strong(m.n).reduce((a, b) => (shared[b.id] > shared[a.id] ? b : a));
      if (!hubs.has(m.main.id)) hubs.set(m.main.id, { reason: m.main, members: [] });
      hubs.get(m.main.id).members.push(m);
    });
    const order = [];
    [...hubs.values()].sort((a, b) => b.members.length - a.members.length).forEach((h, i) => (i % 2 ? order.unshift(h) : order.push(h)));

    const middle = { x: cx, y: cy, w: small ? 112 : 146, h: small ? 132 : 180, fixed: true };
    const items = [middle];
    const slots = nodes.length + order.length * 0.35;
    let turn = -Math.PI / 2;
    order.forEach((h) => {
      const start = turn;
      h.members.forEach((m) => {
        turn += (Math.PI * 2) / slots;
        const angle = turn - Math.PI / slots;
        const far = Math.min(1, (small ? 0.62 : 0.56) + 0.5 * (1 - m.near));
        m.size = Math.round((small ? 34 : 44) + (small ? 18 : 32) * m.near);
        const wide = m.n.albumTitle.length * (/[\u3000-\u9fff]/.test(m.n.albumTitle) ? 12.5 : 7) > nodeW - 8;
        m.box = { x: cx + Math.cos(angle) * (W / 2 - nodeW / 2) * Math.min(1, far * 1.3), y: cy + Math.sin(angle) * (H / 2 - 60) * far, w: nodeW + 6, h: m.size + (wide ? 60 : 44) };
        items.push(m.box);
      });
      turn += (0.35 * Math.PI * 2) / slots;
      if (h.members.length > 1) {
        const angle = (start + turn) / 2;
        const name = quoted(h.reason);
        const wide = [...name].reduce((n, c) => n + (c > '\u2e80' ? 14 : 8), 24);
        h.box = { x: cx + Math.cos(angle) * W * (small ? 0.24 : 0.2), y: cy + Math.sin(angle) * H * 0.25, w: Math.min(small ? 120 : 170, wide), h: 32 };
        items.push(h.box);
      }
    });
    spread(items, W, H);

    const line = (a, b, reason, width, to, faint) => `<line x1="${a.x | 0}" y1="${a.y | 0}" x2="${b.x | 0}" y2="${b.y | 0}" data-to="${to}"
      class="${reason.verified ? '' : 'is-doubt'}${faint ? ' is-faint' : ''}" style="stroke:${colour(reason)};stroke-width:${width}"/>`;
    const lines = graph.links.map(([a, b]) => {
      const [p, q] = [nodes[a].box, nodes[b].box];
      return `<line x1="${p.x | 0}" y1="${p.y | 0}" x2="${q.x | 0}" y2="${q.y | 0}" class="relation-pair" data-pair="${a} ${b}"/>`;
    });
    order.forEach((h) => {
      if (h.box) lines.push(line(middle, h.box, h.reason, 2 + Math.min(6, h.members.length), h.members.map((m) => m.at).join(' ')));
      h.members.forEach((m) => {
        lines.push(line(h.box || middle, m.box, m.main, (1.5 + 5 * m.near).toFixed(1), m.at));
        m.n.reasons.forEach((r) => {
          const other = r.id !== m.main.id && hubs.get(r.id);
          if (other && other.box) lines.push(line(other.box, m.box, r, 1, m.at, true));
        });
      });
    });

    stage.innerHTML = `<svg aria-hidden="true">${lines.join('')}</svg>
      ${order.filter((h) => h.box).map((h) => `<button type="button" class="relation-hub" data-hub="${h.reason.id}" data-i18n-skip
        style="left:${h.box.x}px;top:${h.box.y}px;--c:${colour(h.reason)}">${escapeXml(quoted(h.reason))}</button>`).join('')}
      <div class="relation-node is-center" data-i18n-skip style="left:${cx}px;top:${cy}px">${coverHtml(graph.center, small ? 76 : 108)}
        <b>${escapeXml(graph.center.albumTitle)}</b><i>${escapeXml(graph.center.albumArtist)}</i></div>
      ${nodes.map((m) => `<button type="button" class="relation-node" data-node="${m.at}" data-i18n-skip
        title="${escapeXml(`${m.n.albumTitle}\n${m.n.albumArtist}`)}" style="left:${m.box.x}px;top:${m.box.y}px;--c:${colour(m.main)}">
        ${coverHtml(m.n, m.size)}<b>${escapeXml(m.n.albumTitle)}</b><i>${escapeXml(quoted(m.main))}</i></button>`).join('')}`;
    guardCovers(stage);
    mark();
  }

  function draw() {
    const filtered = without.size > 0 || verifiedOnly;
    const some = !!graph && graph.nodes.length > 0;
    const waiting = !some && creditsPending === center;
    el('relationLoading').hidden = !waiting;
    el('relationTools').hidden = !some && !filtered;
    el('relationHome').hidden = center === page;
    el('relationBody').hidden = !some;
    el('relationEmpty').hidden = some || waiting;
    if (!some) return;
    drawSide();
    drawStage();
  }

  /** 放得下幾張。 */
  function limitHere() {
    const width = el('panelAlbumRelations').clientWidth;
    return width < 620 ? 10 : width < 1120 ? 14 : 18;
  }

  /** 製作人員開始載入，或已經載入完成：完成後補上新找到的關聯。 */
  function creditsLoading(album, loading) {
    if (loading) creditsPending = album;
    else if (creditsPending === album) creditsPending = null;
    if (!loading && center === album && page === state.activeAlbumDetail && !el('panelAlbumRelations').hidden) load(true);
  }

  async function load(quiet = false) {
    const seq = ++graphSeq;
    if (!quiet) selected = null;
    // 很快就好，超過一下子才顯示載入中
    const slow = setTimeout(() => {
      if (seq !== graphSeq || (quiet && graph && graph.nodes.length)) return;
      el('relationLoading').hidden = false;
      el('relationBody').hidden = true;
      el('relationEmpty').hidden = true;
    }, 250);
    limit = limitHere();
    const found = await api().getAlbumRelationsNative({ ...target(center), tracks: outsideTracks(center), options: { without: [...without], verifiedOnly, limit } }).catch(() => null);
    clearTimeout(slow);
    if (seq !== graphSeq) return;
    if (quiet && graph && graph.nodes.length && JSON.stringify(found) === JSON.stringify(graph)) return;
    selected = null;
    graph = found;
    draw();
  }

  function onTab(album) {
    if (!api().getAlbumRelationsNative) return;
    if (page !== album) {
      page = album;
      center = album;
      graph = null;
      el('relationBody').hidden = true;
      el('relationEmpty').hidden = true;
    }
    load();
  }

  function select(what) {
    selected = selected === what ? null : what;
    mark();
    drawSide();
  }

  function init() {
    const panel = el('panelAlbumRelations');
    if (!panel) return;
    el('relationTools').insertAdjacentHTML('afterbegin', GROUPS.map(([key, name]) =>
      `<button type="button" class="relation-toggle" data-group="${key}" aria-pressed="true" style="--c:var(--relation-${key})">${name}</button>`).join(''));
    panel.addEventListener('click', (e) => {
      const hit = e.target.closest('button');
      if (!hit) {
        if (selected !== null && e.target.closest('#relationStage')) select(selected);
      } else if (hit.dataset.group) {
        if (!without.delete(hit.dataset.group)) without.add(hit.dataset.group);
        hit.setAttribute('aria-pressed', String(!without.has(hit.dataset.group)));
        load();
      } else if (hit.id === 'relationVerified') {
        verifiedOnly = !verifiedOnly;
        hit.setAttribute('aria-pressed', String(verifiedOnly));
        load();
      } else if (hit.id === 'relationHome') {
        center = page;
        load();
      } else if (hit.dataset.hub) select(hit.dataset.hub);
      else if (hit.dataset.node) select(Number(hit.dataset.node));
      else if ('open' in hit.dataset || 'center' in hit.dataset) {
        const node = graph.nodes[selected];
        if ('center' in hit.dataset) {
          center = { id: node.albumId, title: node.albumTitle, artist: node.albumArtist };
          load();
        } else {
          const album = resolveLibraryOrVirtualAlbum(node);
          if (album) openAlbumDetail(album);
        }
      }
    });
    panel.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || selected === null) return;
      e.stopPropagation();
      select(selected);
    });
    new ResizeObserver(() => {
      const width = el('relationStage').clientWidth;
      if (!width || width === drawnWidth) return;
      if (limitHere() !== limit) load();
      else drawStage();
    }).observe(el('relationStage'));
  }

  window.RooRelations = { renderVersions, onTab, creditsLoading, spread };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
