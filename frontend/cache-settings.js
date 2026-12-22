// ----------------- Playback cache settings (TIDAL tracks & Spotify Connect) -----------------
let _cacheOverview = null;

function formatCacheBytes(bytes) {
  const mb = (Number(bytes) || 0) / (1024 * 1024);
  return mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${Math.round(mb)} MB`;
}

function renderCacheSettings(overview) {
  if (!overview) return;
  _cacheOverview = overview;
  for (const kind of ['tidal', 'spotify']) {
    const info = overview[kind];
    const limitEl = document.getElementById(`${kind}CacheLimit`);
    const dirEl = document.getElementById(`${kind}CacheDir`);
    if (!info || !limitEl || !dirEl) continue;
    limitEl.value = String(info.limitMb);
    dirEl.value = info.dir;
    dirEl.title = info.dir;
    document.getElementById(`${kind}CacheUsage`).textContent = `已使用 ${formatCacheBytes(info.usedBytes)}`;
    document.getElementById(`${kind}CacheReset`).style.display = info.isDefault ? 'none' : '';
  }
}

async function refreshCacheSettings() {
  renderCacheSettings(await window.electronAPI.mediaCacheGet());
}

// soloist.exe reads its cache folder and limit only at startup
async function applySpotifyCacheChange() {
  if (_spotifyConnectStreaming) {
    showToast('新的 Spotify 快取設定會在下次啟動 Spotify Connect 時套用');
    return;
  }
  if (!_spotifyConnectListening) return;
  await setSpotifyConnectEnabled(false, false, true, { persistPref: false });
  await setSpotifyConnectEnabled(true, false, true, { persistPref: false });
  await refreshCacheSettings();
}

async function changeCacheLimit(kind, limitMb) {
  const usedBytes = _cacheOverview ? _cacheOverview[kind].usedBytes : 0;
  const excess = usedBytes - limitMb * 1024 * 1024;
  if (kind === 'tidal' && limitMb > 0 && excess > 0) {
    const ok = await showAppConfirm({
      title: '縮小 TIDAL 快取',
      message: `將刪除最久沒播放的 TIDAL 快取，約 ${formatCacheBytes(excess)}。`,
      danger: true
    });
    if (!ok) {
      renderCacheSettings(_cacheOverview);
      return;
    }
  }
  renderCacheSettings(await window.electronAPI.mediaCacheSetLimit(kind, limitMb));
  if (kind === 'spotify') await applySpotifyCacheChange();
}

async function changeCacheDir(kind, dir) {
  renderCacheSettings(await window.electronAPI.mediaCacheSetDir(kind, dir));
  if (kind === 'tidal') {
    showToast(_cacheOverview.tidal.usedBytes > 0 ? '已變更快取資料夾，正在背景搬移現有快取' : '已變更快取資料夾');
  } else {
    showToast('已變更快取資料夾');
    await applySpotifyCacheChange();
  }
}

function initCacheSettingsUI() {
  if (!window.electronAPI || !window.electronAPI.mediaCacheGet) return;

  const run = async (action) => {
    try {
      await action();
    } catch (err) {
      renderCacheSettings(_cacheOverview);
      showToast(`快取設定失敗：${err?.message || err}`);
    }
  };

  for (const kind of ['tidal', 'spotify']) {
    const limitEl = document.getElementById(`${kind}CacheLimit`);
    if (!limitEl) continue;
    limitEl.addEventListener('change', () => run(() => changeCacheLimit(kind, Number(limitEl.value))));
    document.getElementById(`${kind}CacheBrowse`).addEventListener('click', () => run(async () => {
      const picked = await window.electronAPI.mediaCachePickDir(document.getElementById(`${kind}CacheDir`).value);
      if (picked) await changeCacheDir(kind, picked);
    }));
    document.getElementById(`${kind}CacheReset`).addEventListener('click', () => run(() => changeCacheDir(kind, null)));
  }

  window.electronAPI.onMediaCacheUpdated(renderCacheSettings);
  refreshCacheSettings().catch(() => {});
}
