// 播放佇列編輯、曲目／專輯右鍵選單、播放中標示與鍵盤移動
// 載入順序在 app.js 之前：此檔最上層只能定義函式與事件，不可直接存取 app.js 的變數。
'use strict';

// ----------------- 目前曲目判斷 -----------------
function isNonQueueSourceActive() {
  return !!(
    (typeof isSpotifyConnectActive === 'function' && isSpotifyConnectActive())
    || (typeof onlineBarMode === 'function' && onlineBarMode())
    || (typeof hasActiveExternalSource === 'function' && hasActiveExternalSource())
  );
}

function isSameTrack(a, b) {
  if (!a || !b) return false;
  if (a === b) return true;
  const tid = (t) => (t.tidalId ? String(t.tidalId).replace(/^tidal_/, '') : '');
  if (tid(a) || tid(b)) return tid(a) === tid(b);
  if (a.kkboxId || b.kkboxId) return a.kkboxId === b.kkboxId;
  if (a.filePath && b.filePath) return a.filePath.toLowerCase() === b.filePath.toLowerCase();
  return !!(a.id && b.id && String(a.id) === String(b.id));
}

function currentQueueTrack() {
  if (isNonQueueSourceActive()) return null;
  return state.queue[state.currentTrackIndex] || null;
}

function markMissingRow(row) {
  const missing = isMissingTrack(row._track);
  row.classList.toggle('missing-file', missing);
  if (missing) row.title = '找不到檔案';
}

function syncPlayingRow(row, current = currentQueueTrack()) {
  markMissingRow(row);
  const on = isSameTrack(row._track || row._kkboxTrack, current);
  row.classList.toggle('playing-row', on);
  if (on) row.setAttribute('aria-current', 'true');
  else row.removeAttribute('aria-current');
}

let _markedPlayingTrack = null;
function markPlayingRows() {
  const current = currentQueueTrack();
  if (current === _markedPlayingTrack) return;
  _markedPlayingTrack = current;
  document.querySelectorAll('.tracklist-table tbody tr, .tidal-track-row, .kkbox-track-row, .search-track-row').forEach((row) => {
    if (row._track || row._kkboxTrack) syncPlayingRow(row, current);
  });
}

// ----------------- 佇列編輯 -----------------
const QUEUE_UNDO_LIMIT = 20;
let _queueUndoStack = [];
let _queueCurated = false; // 使用者手動編排過：被整批取代時才主動提示可復原

function pushQueueUndo(entry) {
  _queueUndoStack.push({ ...entry, zoneId: state.activeAudioZone || 'local' });
  if (_queueUndoStack.length > QUEUE_UNDO_LIMIT) _queueUndoStack.shift();
  syncQueueUndoButton();
}

function clearQueueUndo() {
  if (_queueUndoStack.length) dismissToastAction();
  _queueUndoStack = [];
  syncQueueUndoButton();
}

function syncQueueUndoButton() {
  const btn = document.getElementById('btnUndoQueue');
  if (!btn) return;
  const last = _queueUndoStack[_queueUndoStack.length - 1];
  btn.style.display = last && last.zoneId === (state.activeAudioZone || 'local') ? '' : 'none';
}

// 整批取代或清空前記下目前的佇列與播放位置
function captureQueueSession(reason) {
  const queue = state.queue;
  if (!Array.isArray(queue) || !queue.length) return;
  const external = isNonQueueSourceActive();
  pushQueueUndo({
    kind: 'session',
    queue: queue.slice(),
    index: state.currentTrackIndex,
    shuffleOrder: state.isShuffle ? state.shuffleOrder.slice() : null,
    playing: !!state.isPlaying && !external,
    sec: external ? 0 : (Number(getCurrentPlaybackTime()) || 0),
  });
  if (reason === 'replace' && _queueCurated) {
    showToast('已取代原本的播放佇列', { label: '復原佇列', run: undoQueueEdit });
  }
  _queueCurated = false;
}

function stopQueuePlayback() {
  stopDemoSynth();
  stopVirtualProgress();
  exclusiveStopStream();
  if (nativeAudio.getAttribute('src')) {
    nativeAudio.pause();
    nativeAudio.removeAttribute('src');
    nativeAudio.load();
  }
  isCurrentDsd = false;
  isCurrentSox = false;
  currentDsdOffset = 0;
  currentSoxOffset = 0;
  virtualCurrentSec = 0;
  if (state.activeAudioZone !== 'local' && state.activeDlnaDevice && window.electronAPI && window.electronAPI.stopDlna) {
    window.electronAPI.stopDlna(state.activeDlnaDevice.id).catch(() => {});
    dlnaResetPosClock(0);
    clearDlnaPrepareUi();
  }
  state.isPlaying = false;
}

// 把某首設為目前曲目但不播放；按下播放時才走完整播放流程
function primeQueueTrack(index, resumeAtSec = 0) {
  const track = state.queue[index];
  if (!track) return;
  state.currentTrackIndex = index;
  state.queue[index] = Object.assign({}, track, { _restoredSession: true });
  if (resumeAtSec > 0) state.queue[index]._resumeAtSec = resumeAtSec;
  if (isNonQueueSourceActive()) return;
  stopQueuePlayback();
  syncPlayerBarForActiveZone();
}

function seekWhenPlaying(track, sec) {
  if (!(sec > 2)) return;
  const deadline = Date.now() + 12000;
  const tick = () => {
    if (state.queue[state.currentTrackIndex] !== track || Date.now() > deadline) return;
    if (state.isPlaying && Number(getCurrentPlaybackTime()) > 0.05) {
      seekPlaybackTo(sec);
      return;
    }
    setTimeout(tick, 150);
  };
  setTimeout(tick, 150);
}

function reconcileGaplessAfterEdit(oldToNew) {
  _queueEditEpoch++;
  const next = computeNextQueueIndexForGapless();
  if (exclusiveGaplessNextIdx >= 0 && oldToNew[exclusiveGaplessNextIdx] === next) {
    exclusiveGaplessNextIdx = next;
    exclusiveGaplessQueuedFor = state.currentTrackIndex;
  } else {
    if (exclusiveGaplessNextIdx >= 0) {
      window.electronAPI.exclusiveClearNext().catch(() => {});
    }
    exclusiveGaplessQueuedFor = -1;
    exclusiveGaplessNextIdx = -1;
    exclusiveGaplessNextTrack = null;
  }
  const entry = dlnaGaplessQueuedByZone.get(state.activeAudioZone);
  if (entry && !entry.stale) {
    if (oldToNew[entry.nextIdx] === next && next >= 0) {
      entry.nextIdx = next;
      entry.fromIdx = state.currentTrackIndex;
    } else {
      entry.stale = true;
    }
  }
}

function renderEditedQueue() {
  renderQueue(!!(queueDrawer && queueDrawer.classList.contains('open')));
  updateQueueActiveItem();
}

// oldToNew[舊索引] = 新索引（移除為 -1）
function commitQueueEdit(newQueue, oldToNew, { addedNext = false } = {}) {
  const prevLen = state.queue.length;
  const prevCur = state.currentTrackIndex;
  state.queue = newQueue;
  state.currentTrackIndex = (prevCur >= 0 && prevCur < prevLen) ? oldToNew[prevCur] : -1;
  if (state.isShuffle) {
    if (prevLen && state.shuffleOrder.length === prevLen) {
      const order = [];
      let pointer = -1;
      state.shuffleOrder.forEach((oldIdx, pos) => {
        if (oldToNew[oldIdx] >= 0) order.push(oldToNew[oldIdx]);
        if (pos === state.shufflePointer) pointer = order.length - 1;
      });
      const known = new Set(order);
      const added = newQueue.map((_, i) => i).filter((i) => !known.has(i));
      order.splice(addedNext ? pointer + 1 : order.length, 0, ...added);
      state.shuffleOrder = order;
      state.shufflePointer = pointer;
    } else {
      generateShuffleOrder(state.currentTrackIndex);
    }
  }
  reconcileGaplessAfterEdit(oldToNew);
  _queueCurated = true;
}

function addToQueue(trackOrTracks, { next = false } = {}) {
  const items = (Array.isArray(trackOrTracks) ? trackOrTracks : [trackOrTracks]).filter(Boolean);
  if (!items.length) return 0;
  const wasEmpty = !state.queue.length;
  const len = state.queue.length;
  const at = next && state.currentTrackIndex >= 0 ? Math.min(len, state.currentTrackIndex + 1) : len;
  const queue = state.queue.slice();
  queue.splice(at, 0, ...items);
  const map = state.queue.map((_, i) => (i < at ? i : i + items.length));
  clearQueueUndo();
  commitQueueEdit(queue, map, { addedNext: next });
  if (wasEmpty) {
    primeQueueTrack(0);
    if (state.isShuffle) generateShuffleOrder(0);
  }
  renderEditedQueue();
  return items.length;
}

function moveQueueItem(from, to) {
  const len = state.queue.length;
  if (from === to || from < 0 || to < 0 || from >= len || to >= len) return;
  const order = state.queue.map((_, i) => i);
  order.splice(to, 0, order.splice(from, 1)[0]);
  const map = [];
  order.forEach((oldIdx, newIdx) => { map[oldIdx] = newIdx; });
  const queue = order.map((i) => state.queue[i]);
  clearQueueUndo();
  commitQueueEdit(queue, map);
  renderEditedQueue();
}

function playQueueItemNext(index) {
  const cur = state.currentTrackIndex;
  if (index === cur || index < 0) return;
  if (state.isShuffle && state.shuffleOrder.length === state.queue.length) {
    const curInOrder = state.shuffleOrder[state.shufflePointer];
    const order = state.shuffleOrder.filter((i) => i !== index);
    const pointer = order.indexOf(curInOrder);
    order.splice(pointer + 1, 0, index);
    state.shuffleOrder = order;
    state.shufflePointer = pointer;
    reconcileGaplessAfterEdit(state.queue.map((_, i) => i));
    _queueCurated = true;
    return;
  }
  moveQueueItem(index, index < cur ? cur : cur + 1);
}

function removeFromQueue(index) {
  const removed = state.queue[index];
  if (!removed) return;
  if (state.queue.length === 1) {
    btnClearQueue.click();
    return;
  }
  const len = state.queue.length;
  const removingCurrent = index === state.currentTrackIndex;
  const wasPlaying = !!state.isPlaying && !isNonQueueSourceActive();
  let nextOld = -1;
  if (removingCurrent) {
    if (state.isShuffle && state.shuffleOrder.length === len) {
      const pos = state.shufflePointer + 1;
      nextOld = pos < len ? state.shuffleOrder[pos] : (state.repeatMode === 'all' ? state.shuffleOrder[0] : -1);
    } else {
      nextOld = index + 1 < len ? index + 1 : (state.repeatMode === 'all' ? 0 : -1);
    }
  }
  const map = state.queue.map((_, i) => (i === index ? -1 : (i < index ? i : i - 1)));
  pushQueueUndo({ kind: 'remove', index, track: removed, shuffleOrder: state.isShuffle ? state.shuffleOrder.slice() : null });
  commitQueueEdit(state.queue.filter((_, i) => i !== index), map);
  if (removingCurrent) {
    const target = nextOld >= 0 ? map[nextOld] : -1;
    if (target >= 0 && wasPlaying) state.currentTrackIndex = target;
    else primeQueueTrack(target >= 0 ? target : state.queue.length - 1);
    if (state.isShuffle) state.shufflePointer = state.shuffleOrder.indexOf(state.currentTrackIndex);
    if (target >= 0 && wasPlaying) playCurrentTrack();
  }
  renderEditedQueue();
  showToast(`已從佇列移除「${removed.title || '未知曲目'}」`, { label: '復原', run: undoQueueEdit });
}

function undoQueueEdit() {
  const undo = _queueUndoStack[_queueUndoStack.length - 1];
  if (!undo) return;
  if (undo.zoneId !== (state.activeAudioZone || 'local')) {
    showToast('已切換播放裝置，無法復原佇列');
    return;
  }
  _queueUndoStack.pop();
  syncQueueUndoButton();
  dismissToastAction();

  if (undo.kind === 'remove') {
    const queue = state.queue.slice();
    queue.splice(undo.index, 0, undo.track);
    commitQueueEdit(queue, state.queue.map((_, i) => (i < undo.index ? i : i + 1)));
    if (state.isShuffle && undo.shuffleOrder && undo.shuffleOrder.length === queue.length) {
      state.shuffleOrder = undo.shuffleOrder;
      state.shufflePointer = undo.shuffleOrder.indexOf(state.currentTrackIndex);
      reconcileGaplessAfterEdit(queue.map((_, i) => i));
    }
    renderEditedQueue();
    showToast('已復原播放佇列');
    return;
  }

  state.queue = undo.queue.slice();
  state.currentTrackIndex = undo.index;
  _queueCurated = true;
  if (state.isShuffle) {
    if (undo.shuffleOrder && undo.shuffleOrder.length === state.queue.length) {
      state.shuffleOrder = undo.shuffleOrder.slice();
      state.shufflePointer = Math.max(0, state.shuffleOrder.indexOf(undo.index));
    } else {
      generateShuffleOrder(undo.index);
    }
  }
  const track = state.queue[undo.index];
  if (track && undo.playing) {
    playCurrentTrack();
    seekWhenPlaying(track, undo.sec);
  } else if (track) {
    primeQueueTrack(undo.index, undo.sec);
  } else if (!isNonQueueSourceActive()) {
    stopQueuePlayback();
    syncPlayerBarForActiveZone();
  }
  renderEditedQueue();
  showToast('已復原播放佇列');
}

// ----------------- 佇列拖曳排序（指標事件：Tauri 視窗會攔截 HTML5 拖放） -----------------
let _queueDrag = null;

function endQueueDrag(commit) {
  const drag = _queueDrag;
  if (!drag) return;
  _queueDrag = null;
  clearInterval(drag.scrollTimer);
  drag.item.classList.remove('dragging');
  queueList.querySelectorAll('.drop-before, .drop-after').forEach((el) => el.classList.remove('drop-before', 'drop-after'));
  if (!commit || drag.insertAt === null) return;
  const to = drag.insertAt > drag.from ? drag.insertAt - 1 : drag.insertAt;
  moveQueueItem(drag.from, to);
}

function updateQueueDropTarget() {
  const drag = _queueDrag;
  if (!drag) return;
  queueList.querySelectorAll('.drop-before, .drop-after').forEach((el) => el.classList.remove('drop-before', 'drop-after'));
  const items = Array.from(queueList.querySelectorAll('.queue-item[data-qidx]'));
  let target = items.find((el) => {
    const r = el.getBoundingClientRect();
    return drag.y < r.top + r.height / 2;
  });
  if (target) {
    target.classList.add('drop-before');
    drag.insertAt = Number(target.dataset.qidx);
  } else if (items.length) {
    target = items[items.length - 1];
    target.classList.add('drop-after');
    drag.insertAt = Number(target.dataset.qidx) + 1;
  }
}

document.addEventListener('pointerdown', (e) => {
  const grip = e.button === 0 && e.target.closest && e.target.closest('.queue-item-grip');
  if (!grip) return;
  const item = grip.closest('.queue-item');
  e.preventDefault();
  try { grip.setPointerCapture(e.pointerId); } catch (_) {}
  item.classList.add('dragging');
  _queueDrag = { from: Number(item.dataset.qidx), item, y: e.clientY, insertAt: null, scrollTimer: 0 };
  _queueDrag.scrollTimer = setInterval(() => {
    const r = queueList.getBoundingClientRect();
    const y = _queueDrag.y;
    const step = y < r.top + 36 ? -12 : (y > r.bottom - 36 ? 12 : 0);
    if (!step) return;
    queueList.scrollTop += step;
    updateQueueDropTarget();
  }, 24);
});
document.addEventListener('pointermove', (e) => {
  if (!_queueDrag) return;
  _queueDrag.y = e.clientY;
  updateQueueDropTarget();
});
document.addEventListener('pointerup', () => endQueueDrag(true));
document.addEventListener('pointercancel', () => endQueueDrag(false));

// ----------------- 右鍵選單 -----------------
let _trackMenuReturnFocus = null;

function closeTrackMenu(restoreFocus = false) {
  const menu = document.getElementById('trackContextMenu');
  if (!menu) return;
  menu.remove();
  if (restoreFocus && _trackMenuReturnFocus && _trackMenuReturnFocus.isConnected) {
    _trackMenuReturnFocus.focus({ preventScroll: true });
  }
  _trackMenuReturnFocus = null;
}

function openTrackMenu(entries, x, y, origin) {
  closeTrackMenu();
  _trackMenuReturnFocus = origin || null;
  const menu = document.createElement('div');
  menu.id = 'trackContextMenu';
  menu.className = 'track-context-menu';
  menu.setAttribute('role', 'menu');
  entries.forEach(({ label, run }) => {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.setAttribute('role', 'menuitem');
    btn.tabIndex = -1;
    btn.textContent = label;
    btn.addEventListener('click', (e) => {
      e.stopPropagation();
      closeTrackMenu(true);
      run();
    });
    menu.appendChild(btn);
  });
  document.body.appendChild(menu);
  menu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - menu.offsetWidth - 8))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - menu.offsetHeight - 8))}px`;
  menu.firstElementChild.focus({ preventScroll: true });
}

async function resolveAlbumTracks(album) {
  if (album.tracks && album.tracks.length) return album.tracks;
  if (album.isTidal && window.tidalService) {
    try {
      const data = await window.tidalService.getAlbum(album.tidalId);
      if (data && data.tracks && data.tracks.length) album.tracks = data.tracks;
    } catch (err) {
      console.warn('Failed to load tracks for TIDAL album:', err);
    }
  }
  return album.tracks || [];
}

async function enqueueAlbum(album, next) {
  const tracks = await resolveAlbumTracks(album);
  if (!addToQueue(tracks, { next })) {
    showToast('無法載入專輯曲目');
    return;
  }
  showToast(next ? `將接著播放《${album.title}》（${tracks.length} 首）` : `已將《${album.title}》加入播放佇列（${tracks.length} 首）`);
}

function trackMenuEntries(el) {
  if (el.matches('.queue-item')) {
    const index = Number(el.dataset.qidx);
    const entries = [{ label: '播放', run: () => el.click() }];
    if (index !== state.currentTrackIndex) entries.push({ label: '下一首播放', run: () => playQueueItemNext(index) });
    entries.push({ label: '從佇列移除', run: () => removeFromQueue(index) });
    return entries;
  }
  if (el._album) {
    const album = el._album;
    const entries = [
      { label: '播放', run: () => playAlbum(album) },
      { label: '下一首播放', run: () => enqueueAlbum(album, true) },
      { label: '加入佇列', run: () => enqueueAlbum(album, false) },
      { label: isAlbumFavorite(album) ? '取消最愛專輯' : '加入最愛專輯', run: () => toggleAlbumFavorite(album) },
    ];
    if (album.tracks && album.tracks.length && !album.isTidal) entries.push({ label: '選取以合併專輯', run: () => window.RooAlbumMerge.pick(album) });
    if (window.RooAlbumMerge.mergeIdOf(album)) entries.push({ label: '拆開專輯', run: () => window.RooAlbumMerge.split(album) });
    return entries;
  }
  const track = el._track || el._kkboxTrack;
  if (!track) return null;
  return [
    { label: '播放', run: () => el.click() },
    { label: '下一首播放', run: () => { addToQueue(track, { next: true }); showToast(`將接著播放「${track.title}」`); } },
    { label: '加入佇列', run: () => { addToQueue(track); showToast(`已將「${track.title}」加入播放佇列`); } },
    { label: isTrackFavorite(track) ? '取消最愛歌曲' : '加入最愛歌曲', run: () => toggleTrackFavorite(track) },
  ];
}

document.addEventListener('contextmenu', (e) => {
  const el = e.target.closest && e.target.closest('.queue-item, .album-card, .tracklist-table tbody tr, .tidal-track-row, .kkbox-track-row, .search-track-row');
  if (!el) {
    if (e.target.closest && e.target.closest('#trackContextMenu')) e.preventDefault();
    else closeTrackMenu();
    return;
  }
  const entries = trackMenuEntries(el);
  if (!entries) return;
  e.preventDefault();
  openTrackMenu(entries, e.clientX, e.clientY, document.activeElement === el ? el : null);
});
document.addEventListener('pointerdown', (e) => {
  if (!(e.target.closest && e.target.closest('#trackContextMenu'))) closeTrackMenu();
}, true);
document.addEventListener('wheel', () => closeTrackMenu(), { passive: true });
window.addEventListener('blur', () => closeTrackMenu());

// ----------------- 鍵盤移動：Tab 進入清單，方向鍵移動，Enter 開啟或播放 -----------------
const NAV_ITEM_SELECTOR = [
  '.content-view.active .album-card',
  '.content-view.active .artist-card',
  '.content-view.active .tracklist-table tbody tr:not(.tracks-virtual-spacer, .disc-divider)',
  '.content-view.active .tidal-track-row',
  '.content-view.active .kkbox-track-row',
  '.content-view.active .search-track-row',
  '#queueDrawer.open .queue-item',
].join(',');
const NAV_INNER_SELECTOR = 'button, a[href], input, select';
let _navByKeyboard = false;

function setNavInnerTabbable(item, on) {
  item.querySelectorAll(NAV_INNER_SELECTOR).forEach((el) => {
    if (on) el.removeAttribute('tabindex');
    else el.tabIndex = -1;
  });
}

// 每個清單只留一個 Tab 停留點，避免數百張卡片的按鈕逐一停留
function prepareNavStops() {
  const groups = new Map();
  document.querySelectorAll(NAV_ITEM_SELECTOR).forEach((item) => {
    if (!item.offsetParent && !item.closest('#queueDrawer')) return;
    const list = groups.get(item.parentElement);
    if (list) list.push(item);
    else groups.set(item.parentElement, [item]);
  });
  groups.forEach((items) => {
    const focused = items.find((i) => i.contains(document.activeElement));
    const visible = (i) => {
      const r = i.getBoundingClientRect();
      return r.bottom > 60 && r.top < window.innerHeight - 90;
    };
    const stop = focused || items.find((i) => i.tabIndex === 0 && visible(i)) || items.find(visible) || items[0];
    items.forEach((item) => {
      if (item === stop) item.tabIndex = 0;
      else item.removeAttribute('tabindex');
      setNavInnerTabbable(item, item === stop);
    });
  });
}

function focusNavItem(from, to) {
  if (!to) return;
  from.removeAttribute('tabindex');
  setNavInnerTabbable(from, false);
  setNavInnerTabbable(to, true);
  to.tabIndex = 0;
  to.focus({ preventScroll: true });
  to.scrollIntoView({ block: 'nearest' });
}

function findNavNeighbor(item, key) {
  const items = Array.from(item.parentElement.children).filter((el) => el.matches(NAV_ITEM_SELECTOR));
  const at = items.indexOf(item);
  const isGrid = item.matches('.album-card, .artist-card');
  if (!isGrid) return items[at + (key === 'ArrowDown' ? 1 : -1)];
  if (key === 'ArrowRight') return items[at + 1];
  if (key === 'ArrowLeft') return items[at - 1];
  const dir = key === 'ArrowDown' ? 1 : -1;
  const box = item.getBoundingClientRect();
  let best = null;
  let rowTop = null;
  for (let i = at + dir; items[i]; i += dir) {
    const r = items[i].getBoundingClientRect();
    if (Math.abs(r.top - box.top) < 4) continue;
    if (rowTop === null) rowTop = r.top;
    if (Math.abs(r.top - rowTop) > 4) break;
    if (!best || Math.abs(r.left - box.left) < Math.abs(best.getBoundingClientRect().left - box.left)) best = items[i];
  }
  return best;
}

function handleTrackMenuKey(menu, e) {
  const btns = Array.from(menu.children);
  const at = btns.indexOf(document.activeElement);
  if (e.key === 'Escape' || e.key === 'Tab') closeTrackMenu(true);
  else if (e.key === 'ArrowDown') btns[(at + 1) % btns.length].focus();
  else if (e.key === 'ArrowUp') btns[(at - 1 + btns.length) % btns.length].focus();
  else if ((e.key === 'Enter' || e.key === ' ') && at >= 0) btns[at].click();
  e.preventDefault();
  e.stopPropagation();
}

window.addEventListener('pointerdown', () => { _navByKeyboard = false; }, true);
window.addEventListener('keydown', (e) => {
  const menu = document.getElementById('trackContextMenu');
  if (menu) {
    handleTrackMenuKey(menu, e);
    return;
  }
  if (_queueDrag) {
    if (e.key === 'Escape') endQueueDrag(false);
    return;
  }
  if (e.key === 'Tab') {
    _navByKeyboard = true;
    prepareNavStops();
    return;
  }
  // 滑鼠點選後仍保留原本的方向鍵快轉／音量快捷鍵
  if (!_navByKeyboard || e.ctrlKey || e.metaKey) return;
  const item = document.activeElement;
  if (!item || !item.matches(NAV_ITEM_SELECTOR)) return;
  const isQueueItem = item.matches('.queue-item');
  const isGrid = item.matches('.album-card, .artist-card');
  if (isQueueItem && ((e.altKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) || e.key === 'Delete')) {
    e.preventDefault();
    e.stopPropagation();
    const from = Number(item.dataset.qidx);
    let to = from;
    if (e.key === 'Delete') {
      removeFromQueue(from);
      to = Math.min(from, state.queue.length - 1);
    } else {
      to = Math.max(0, Math.min(state.queue.length - 1, from + (e.key === 'ArrowDown' ? 1 : -1)));
      moveQueueItem(from, to);
    }
    const el = queueList.querySelector(`.queue-item[data-qidx="${to}"]`);
    if (el) {
      el.tabIndex = 0;
      el.focus({ preventScroll: true });
      el.scrollIntoView({ block: 'nearest' });
    }
    return;
  }
  if (e.altKey || e.shiftKey) return;
  if (e.key === 'Enter') {
    e.preventDefault();
    e.stopPropagation();
    item.click();
  } else if (e.key === 'ArrowUp' || e.key === 'ArrowDown' || (isGrid && (e.key === 'ArrowLeft' || e.key === 'ArrowRight'))) {
    e.preventDefault();
    e.stopPropagation();
    focusNavItem(item, findNavNeighbor(item, e.key));
  }
}, true);

// 提示顯示中才打開底部面板時，讓提示一起移開
window.addEventListener('click', () => {
  const toastEl = document.getElementById('appToast');
  if (toastEl && toastEl.classList.contains('show')) setTimeout(() => positionToast(toastEl), 30);
}, true);

document.addEventListener('DOMContentLoaded', () => {
  const btn = document.getElementById('btnUndoQueue');
  if (btn) btn.addEventListener('click', undoQueueEdit);
});
