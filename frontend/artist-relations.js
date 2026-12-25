/* 藝術家頁的關聯圖分頁：誰和誰參與過同一首歌，以及誰也錄過同一首歌。比對與計分在 crates/roo-library 的 artist_relations.rs。 */
(function () {
  'use strict';

  const KINDS = [['write', '詞曲'], ['make', '製作與編曲'], ['perform', '同唱同奏'], ['member', '團員與團體'], ['cover', '錄過同一首歌']];
  const MEMBERS = {
    member: '成員', band: '所屬團體', subgroup: '子團體', collaboration: '合作計畫', orchestra: '指揮的樂團',
    conductor: '指揮', teacher: '老師', student: '學生', support: '協力樂手',
  };
  // 名單上的樂器與聲部
  const PARTS = [
    [/background|backing|choir|chorus|additional ?vocal|和聲/i, '和聲'], [/conductor/i, '指揮'], [/orchestra|ensemble/i, '樂團'],
    [/bass ?guitar|^bass$|electric bass/i, '貝斯'], [/guitar/i, '吉他'], [/drum/i, '鼓'], [/percussion/i, '打擊樂器'], [/piano/i, '鋼琴'],
    [/keyboard|synth|organ/i, '鍵盤'], [/violin/i, '小提琴'], [/viola/i, '中提琴'], [/cello/i, '大提琴'], [/string/i, '弦樂'],
    [/saxo/i, '薩克斯風'], [/trumpet/i, '小號'], [/trombone/i, '長號'], [/flute/i, '長笛'], [/harp/i, '豎琴'], [/program/i, '程式編寫'],
    [/soprano|tenor|alto|baritone|vocal/i, '人聲'],
  ];

  const el = (id) => document.getElementById(id);
  const api = () => window.electronAPI || {};

  let page = ''; // 目前藝術家頁的名字
  let center = ''; // 圖中央的人，可以不是這一頁的藝術家
  let graph = null;
  let selected = ''; // 'n3' 是中央周圍第 3 位，'f1' 是外圈第 1 位
  let seq = 0;
  let loaded = false; // 這一頁的圖已經載入
  let drawnWidth = 0;
  let size = '';
  const without = new Set();
  let showFar = true;
  let verifiedOnly = false;

  const colour = (kind) => `var(--tie-${kind})`;
  /** 西文名字和中文之間留空格 */
  const spaced = (name) => `${/^[\x00-\u024f]/.test(name) ? ' ' : ''}${name}${/[\x00-\u024f]$/.test(name) ? ' ' : ''}`;
  const countText = (songs, albums) => (songs ? `${songs} 首` : `${albums} 張`);

  /** 已經存下的頭像；沒有就不放，不用專輯封面代替。 */
  function portraitOf(person) {
    for (const name of [person.page, person.name, ...person.otherNames]) {
      const key = normArtistKey(name);
      const src = key && resolveArtistAvatarUrl(artistAvatarCache.get(key), 320);
      if (src) {
        touchArtistPortraitLru(key);
        return src;
      }
    }
    return '';
  }

  const portraitHtml = (person) => {
    const src = portraitOf(person);
    return src ? `<img src="${escapeXml(src)}" alt="">` : '';
  };

  /** 頭像讀不到時整個拿掉。 */
  function guardPortraits(root) {
    root.querySelectorAll('img').forEach((img) => { img.onerror = () => img.remove(); });
  }

  // ---------- 右側說明 ----------

  function sentence(r, me, them) {
    const [x, y] = [spaced(me), spaced(them)];
    const made = r.roles.length > 1 ? '製作和編曲' : r.roles[0] === 'arranger' ? '編曲' : '製作';
    return {
      performedTogether: '一起演唱或演奏',
      sangTheirSongs: `${x}錄過${y}寫的歌`,
      sangMySongs: `${y}錄過${x}寫的歌`,
      theyMade: `${y}為${x}${made}`,
      iMade: `${x}為${y}${made}`,
      theyPlayed: `${y}參與${x}的錄音`,
      iPlayed: `${x}參與${y}的錄音`,
      wroteTogether: '一起寫歌',
      madeTogether: '製作或編曲同一首歌',
      playedTogether: '在同一首歌演奏',
      recordedToo: '各自錄過同一首歌',
    }[r.how].trim();
  }

  function detailHtml(r) {
    const names = r.kind === 'write' && /^sang/.test(r.how)
      ? r.roles.map(getCreditRoleLabel)
      : [...new Set(r.parts.map((p) => (PARTS.find(([re]) => re.test(p)) || [])[1]).filter(Boolean))].slice(0, 3);
    return names.map((n) => `<span>${escapeXml(n)}</span>`).join('');
  }

  function reasonHtml(r, me, them) {
    const rows = r.examples.map((s) => {
      const text = `<span>${s.title ? `〈${escapeXml(s.title)}〉` : ''}<small>${escapeXml(s.album)}${s.year ? `・${s.year}` : ''}</small></span>`;
      return s.trackId
        ? `<li><button type="button" class="tie-song" data-play="${escapeXml(s.trackId)}">${text}
          <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15l12-7.5z"/></svg></button></li>`
        : `<li>${text}</li>`;
    }).join('');
    const left = r.songs + r.albums - r.examples.length;
    return `<li class="relation-reason" style="--c:${colour(r.kind)}"><b>${escapeXml(sentence(r, me, them))}</b>
      <p><span>${countText(r.songs, r.albums)}</span>${detailHtml(r)}${r.verified ? '' : '<span>只比對到歌名</span>'}</p>
      <ul class="tie-songs" data-i18n-skip>${rows}</ul>${left > 0 ? `<p><span>還有 ${left} 首</span></p>` : ''}</li>`;
  }

  function reasonsHtml(tie, me, them) {
    const m = tie.member;
    const member = m
      ? `<li class="relation-reason" style="--c:${colour('member')}"><b>${MEMBERS[m.group] || ''}</b>${m.years ? `<p><span data-i18n-skip>${escapeXml(m.years)}</span></p>` : ''}</li>` : '';
    return `<ul>${member}${tie.reasons.map((r) => reasonHtml(r, me, them)).join('')}</ul>`;
  }

  function headHtml(person) {
    return `<div class="relation-head tie-head">${portraitHtml(person)}<div><h4 data-i18n-skip>${escapeXml(person.name)}</h4>
      ${person.otherNames.length ? `<p data-i18n-skip>${person.otherNames.slice(0, 3).map(escapeXml).join('、')}</p>` : ''}
      ${person.albums ? `<p>${person.albums} 張專輯</p>` : ''}${person.uncertain ? '<p>可能是同名的另一個人</p>' : ''}</div></div>`;
  }

  const actionsHtml = `<div class="relation-actions"><button type="button" class="btn btn-primary btn-compact" data-open>開啟藝術家頁</button>
    <button type="button" class="btn btn-secondary btn-compact" data-center>以此人為中心</button></div>`;

  const picked = () => (selected ? graph[selected[0] === 'n' ? 'nodes' : 'far'][Number(selected.slice(1))] : null);

  function drawSide() {
    const side = el('artistMapSide');
    const one = picked();
    const me = graph.center.name;
    if (!one) {
      side.innerHTML = `${headHtml(graph.center)}<p class="relation-count">共 ${graph.total} 位有關聯</p>
        ${graph.nodes.map((n, i) => `${n.main === 'cover' && i > 0 && graph.nodes[i - 1].main !== 'cover' ? '<h5 class="tie-via">錄過同一首歌</h5>' : ''}<button type="button" class="relation-item tie-item" data-pick="n${i}">${portraitHtml(n) || '<u></u>'}
          <b data-i18n-skip>${escapeXml(n.name)}</b>
          <span class="tie-marks">${n.strands.map((s) => `<i style="background:${colour(s.kind)}"></i>`).join('')}
          ${n.songs + n.wholeAlbums ? `<span>${countText(n.songs, n.wholeAlbums)}</span>` : ''}</span></button>`).join('')}`;
    } else if (selected[0] === 'n') {
      side.innerHTML = headHtml(one) + actionsHtml + reasonsHtml(one, me, one.name);
    } else {
      side.innerHTML = headHtml(one) + actionsHtml
        + one.via.map((v) => `<h5 class="tie-via">經由 <span data-i18n-skip>${escapeXml(graph.nodes[v.node].name)}</span></h5>${reasonsHtml(v, graph.nodes[v.node].name, one.name)}`).join('');
    }
    side.scrollTop = 0;
    guardPortraits(side);
  }

  // ---------- 圖 ----------

  /** 淡化和選取無關的部分。 */
  function mark() {
    const stage = el('artistMapStage');
    let on = null;
    if (selected) {
      on = new Set([selected]);
      const at = Number(selected.slice(1));
      if (selected[0] === 'n') {
        graph.links.forEach(([a, b]) => { if (a === at) on.add(`n${b}`); if (b === at) on.add(`n${a}`); });
        graph.far.forEach((f, i) => { if (f.via.some((v) => v.node === at)) on.add(`f${i}`); });
      } else graph.far[at].via.forEach((v) => on.add(`n${v.node}`));
    }
    stage.querySelectorAll('[data-pick]').forEach((n) => {
      n.classList.toggle('is-dim', !!on && !on.has(n.dataset.pick));
      n.setAttribute('aria-pressed', String(n.dataset.pick === selected));
    });
    stage.querySelectorAll('line').forEach((l) => {
      const { a, b } = l.dataset;
      const touches = a === selected || b === selected;
      if (l.classList.contains('relation-pair')) l.classList.toggle('is-shown', touches);
      else l.classList.toggle('is-dim', !!on && !touches && !(selected[0] === 'f' && !b && on.has(a)));
    });
  }

  function drawStage() {
    const stage = el('artistMapStage');
    const W = stage.clientWidth;
    const H = stage.clientHeight;
    drawnWidth = W;
    if (!W || !graph || !graph.nodes.length) return;

    // 同類的人排在一起
    const order = graph.nodes.map((n, at) => ({ n, at })).sort((a, b) =>
      KINDS.findIndex(([k]) => k === a.n.main) - KINDS.findIndex(([k]) => k === b.n.main) || a.at - b.at);
    const about = (n) => (n.main === 'member' && !n.songs ? `<span>${MEMBERS[n.member.group] || ''}</span>` : `<span>${countText(n.songs, n.wholeAlbums)}</span>`)
      + (n.albums ? `<span>${n.albums} 張專輯</span>` : '');
    stage.innerHTML = `<svg aria-hidden="true"></svg>
      <div class="tie-node is-center">${portraitHtml(graph.center)}<b data-i18n-skip>${escapeXml(graph.center.name)}</b>
        <i>${graph.center.albums ? `<span>${graph.center.albums} 張專輯</span>` : ''}</i></div>
      ${order.map(({ n, at }) => `<button type="button" class="tie-node" data-pick="n${at}" style="--c:${colour(n.main)}">${portraitHtml(n)}
        <b data-i18n-skip>${escapeXml(n.name)}</b><i>${about(n)}</i></button>`).join('')}
      ${graph.far.map((f, i) => `<button type="button" class="tie-node is-far" data-pick="f${i}">${portraitHtml(f)}
        <b data-i18n-skip>${escapeXml(f.name)}</b><i><span>經由 ${f.via.length} 位</span></i></button>`).join('')}`;
    guardPortraits(stage);

    const boxes = {};
    stage.querySelectorAll('.tie-node').forEach((n) => { boxes[n.dataset.pick || 'mid'] = { n, w: n.offsetWidth + 10, h: n.offsetHeight + 9 }; });
    Object.assign(boxes.mid, { x: W / 2, y: H / 2, fixed: true });
    const angles = [];
    order.forEach(({ n, at }, i) => {
      const angle = -Math.PI / 2 + ((i + 0.5) / order.length) * Math.PI * 2;
      const away = 0.62 + 0.38 * (1 - n.strength / 100) + (i % 2) * 0.16;
      angles[at] = angle;
      Object.assign(boxes[`n${at}`], { x: W / 2 + Math.cos(angle) * W * 0.3 * away, y: H / 2 + Math.sin(angle) * H * 0.37 * away });
    });
    graph.far.forEach((f, i) => {
      const sum = (fn) => f.via.reduce((s, v) => s + fn(angles[v.node]), 0);
      const angle = Math.atan2(sum(Math.sin), sum(Math.cos));
      Object.assign(boxes[`f${i}`], { x: W / 2 + Math.cos(angle) * W * 0.46, y: H / 2 + Math.sin(angle) * H * 0.45 });
    });
    window.RooRelations.spread(Object.values(boxes), W, H);
    Object.values(boxes).forEach((b) => { b.n.style.left = `${b.x}px`; b.n.style.top = `${b.y}px`; });

    const line = (p, q, shift, cls, style, a, b) => {
      const [dx, dy] = [q.x - p.x, q.y - p.y];
      const long = Math.hypot(dx, dy) || 1;
      const [ox, oy] = [(-dy / long) * shift, (dx / long) * shift];
      const at = (v) => v.toFixed(1);
      return `<line x1="${at(p.x + ox)}" y1="${at(p.y + oy)}" x2="${at(q.x + ox)}" y2="${at(q.y + oy)}" class="${cls}" style="${style}" data-a="${a}"${b ? ` data-b="${b}"` : ''}/>`;
    };
    const lines = graph.links.map(([a, b]) => line(boxes[`n${a}`], boxes[`n${b}`], 0, 'relation-pair', '', `n${a}`, `n${b}`));
    graph.far.forEach((f, i) => f.via.forEach((v) => {
      lines.push(line(boxes[`n${v.node}`], boxes[`f${i}`], 0, 'is-far', `stroke:${colour(v.kind)};stroke-width:1.6`, `n${v.node}`, `f${i}`));
    }));
    graph.nodes.forEach((n, i) => {
      // 一類一條線，歌越多越粗
      const widths = n.strands.map((s) => (s.kind === 'member' ? 4 : Math.min(9, 1.8 + 1.7 * Math.log2(s.count))));
      let at = -(widths.reduce((a, b) => a + b, 0) + 2 * (widths.length - 1)) / 2;
      n.strands.forEach((s, k) => {
        lines.push(line(boxes.mid, boxes[`n${i}`], at + widths[k] / 2, n.uncertain || !s.verified ? 'is-doubt' : '', `stroke:${colour(s.kind)};stroke-width:${widths[k].toFixed(1)}`, `n${i}`));
        at += widths[k] + 2;
      });
    });
    stage.querySelector('svg').innerHTML = lines.join('');
    mark();
  }

  // ---------- 載入 ----------

  /** 放得下幾位。 */
  function sizeHere() {
    const width = el('artistMapStage').clientWidth || el('artistTabPanelRelations').clientWidth;
    return !width || width >= 860 ? 'large' : width >= 620 ? 'medium' : 'small';
  }

  const ask = (name) => api().getArtistRelationsNative({
    name,
    options: {
      without: [...without],
      verifiedOnly,
      limit: { large: 14, medium: 12, small: 8 }[size],
      far: showFar ? (size === 'small' ? 4 : 7) : 0,
    },
  }).catch(() => null);

  function draw() {
    const some = !!graph && graph.nodes.length > 0;
    el('artistMapLoading').hidden = true;
    el('artistMapHome').hidden = center === page;
    el('artistMapBody').hidden = !some;
    el('artistMapEmpty').hidden = some;
    if (!some) return;
    drawSide();
    drawStage();
  }

  async function load() {
    const mine = ++seq;
    selected = '';
    size = sizeHere();
    // 很快就好，超過一下子才顯示載入中
    const slow = setTimeout(() => {
      if (mine !== seq) return;
      el('artistMapLoading').hidden = false;
      el('artistMapBody').hidden = true;
      el('artistMapEmpty').hidden = true;
    }, 250);
    const found = await ask(center);
    clearTimeout(slow);
    if (mine !== seq) return;
    loaded = true;
    graph = found;
    draw();
  }

  /** 開啟藝術家頁時先看有沒有關聯的人，有才有這個分頁。 */
  async function open(name) {
    page = name;
    center = name;
    graph = null;
    loaded = false;
    selected = '';
    ++seq;
    if (!api().getArtistRelationsNative) return;
    const found = await api().getArtistRelationsNative({ name, options: { limit: 1, far: 0 } }).catch(() => null);
    if (page !== name || state.currentArtistDetail !== name) return;
    showArtistRelationsTab(!!found && found.nodes.length > 0);
  }

  function select(what) {
    selected = selected === what ? '' : what;
    mark();
    drawSide();
  }

  /** 播放列出的那個版本，接著播同一個原因列出的其他歌。 */
  function playSong(button) {
    const ids = [...button.closest('ul').querySelectorAll('[data-play]')].map((b) => b.dataset.play);
    const byId = new Map((state.tracks || []).filter((t) => ids.includes(String(t.id))).map((t) => [String(t.id), t]));
    const tracks = ids.map((id) => byId.get(id)).filter(Boolean);
    const at = tracks.indexOf(byId.get(button.dataset.play));
    if (at >= 0) playTrackList(tracks, at);
    else showToast('曲庫中找不到這首歌');
  }

  function init() {
    const panel = el('artistTabPanelRelations');
    if (!panel) return;
    const tools = el('artistMapTools');
    tools.insertAdjacentHTML('afterbegin', KINDS.map(([key, name]) =>
      `<button type="button" class="relation-toggle" data-kind="${key}" aria-pressed="true" style="--c:${colour(key)}">${name}</button>`).join('')
      + '<button type="button" class="relation-toggle" data-far aria-pressed="true" style="--c:var(--text-sub)">透過他們連到的歌手</button>');
    panel.addEventListener('click', (e) => {
      const hit = e.target.closest('button');
      if (!hit) {
        if (selected && e.target.closest('#artistMapStage')) select(selected);
        return;
      }
      if (hit.dataset.play) playSong(hit);
      else if (hit.dataset.kind) {
        if (!without.delete(hit.dataset.kind)) without.add(hit.dataset.kind);
        hit.setAttribute('aria-pressed', String(!without.has(hit.dataset.kind)));
        load();
      } else if ('far' in hit.dataset) {
        showFar = !showFar;
        hit.setAttribute('aria-pressed', String(showFar));
        load();
      } else if (hit.id === 'artistMapVerified') {
        verifiedOnly = !verifiedOnly;
        hit.setAttribute('aria-pressed', String(verifiedOnly));
        load();
      } else if (hit.id === 'artistMapHome') {
        center = page;
        load();
      } else if (hit.dataset.pick) select(hit.dataset.pick);
      else if ('open' in hit.dataset) {
        const person = picked();
        openArtistDetail(person.page, { initialTab: person.albums ? 'auto' : 'credits' });
      } else if ('center' in hit.dataset) {
        center = picked().name;
        load();
      }
    });
    panel.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || !selected) return;
      e.stopPropagation();
      select(selected);
    });
    new ResizeObserver(() => {
      const width = el('artistMapStage').clientWidth;
      if (!width || width === drawnWidth) return;
      if (sizeHere() !== size) load();
      else drawStage();
    }).observe(el('artistMapStage'));
  }

  window.RooArtistMap = { open, onTab: () => { if (!loaded) load(); } };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
