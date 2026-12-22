// ----------------- Spotify Connect (Soloist + Windows Process Loopback) -----------------
function isSpotifyAllowedZoneId(zoneId) {
  const id = String(zoneId || '').trim();
  if (!id || id === 'local') return false;
  if (id.startsWith('airplay:')) return false;
  if (typeof isAsioZone === 'function' && isAsioZone(id)) return true;
  return true;
}

function isSpotifyAllowedZoneTarget(target) {
  if (!target || target === 'local') return false;
  if (typeof target === 'string') return isSpotifyAllowedZoneId(target);
  if (target.isLocal) return false;
  if (target.protocol === 'airplay') return false;
  if (target.isAsio) return true;
  return isSpotifyAllowedZoneId(target.id);
}

function isActiveZoneSpotifyAllowed() {
  if (typeof isAsioZone === 'function' && isAsioZone(state.activeAudioZone)) return true;
  if (typeof isActiveZoneDlnaTarget === 'function' && isActiveZoneDlnaTarget()) return true;
  return false;
}

function extractSpotifyNowPlayingSummary(payload) {
  if (!payload || typeof payload !== 'object') return null;
  const trackObj = payload.track || payload.item || payload.current || payload;
  const title = String(payload.title || trackObj.title || trackObj.name || '').trim();
  let artist = String(payload.artist || '').trim();
  if (!artist) {
    if (Array.isArray(trackObj.artists)) {
      artist = trackObj.artists
        .map((a) => (typeof a === 'string' ? a : (a && a.name ? a.name : '')))
        .filter(Boolean)
        .join(', ');
    } else if (typeof trackObj.artist === 'string') {
      artist = trackObj.artist.trim();
    }
  }
  let album = String(payload.album || '').trim();
  if (!album && trackObj.album) {
    album = typeof trackObj.album === 'string'
      ? trackObj.album.trim()
      : String(trackObj.album.name || trackObj.album.title || '').trim();
  }
  const coverUrl = String(payload.coverUrl || payload.cover_url || '').trim();
  const uri = String(payload.uri || trackObj.uri || '').trim();
  const isPlaying = payload.isPlaying !== undefined ? !!payload.isPlaying : true;
  const positionMs = Math.max(0, Number(payload.positionMs ?? payload.position_ms ?? 0) || 0);
  const durationMs = Math.max(0, Number(payload.durationMs ?? payload.duration_ms ?? 0) || 0);
  if (!title && !artist) return null;
  return { title, artist, album, coverUrl, uri, isPlaying, positionMs, durationMs };
}

function formatSpotifyMs(ms) {
  const totalSec = Math.max(0, Math.floor((Number(ms) || 0) / 1000));
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return `${m}:${String(s).padStart(2, '0')}`;
}

function stopSpotifyWidgetProgressTimer() {
  if (_spotifyWidgetProgressTimer) {
    clearInterval(_spotifyWidgetProgressTimer);
    _spotifyWidgetProgressTimer = null;
  }
}

function isSpotifyConnectActive() {
  return !!(_spotifyConnectStreaming && _spotifyConnectNowPlaying && _spotifyConnectNowPlaying.title);
}

function getSpotifyCurrentPositionMs() {
  if (!_spotifyConnectStreaming) return 0;
  const elapsed = _spotifyWidgetIsPlaying && _spotifyWidgetPosUpdatedAt > 0
    ? Math.max(0, Date.now() - _spotifyWidgetPosUpdatedAt)
    : 0;
  const dur = Math.max(0, _spotifyWidgetDurMs);
  const raw = _spotifyWidgetPosMs + elapsed;
  return dur > 0 ? Math.min(dur, raw) : raw;
}

function getSpotifyCurrentPositionSec() {
  return getSpotifyCurrentPositionMs() / 1000;
}

function getSpotifyVirtualTrack() {
  if (!isSpotifyConnectActive()) return null;
  const np = _spotifyConnectNowPlaying;
  const durMs = _spotifyWidgetDurMs > 0 ? _spotifyWidgetDurMs : (Number(np.durationMs) || 0);
  const inRate = Number((_audioCaptureLastStatus && _audioCaptureLastStatus.inputRate) || 48000);
  return {
    id: np.uri || `spotify:${np.title}:${np.artist}`,
    uri: np.uri || '',
    title: np.title || 'Spotify Connect',
    artist: np.artist || 'Spotify Connect',
    album: np.album || 'Spotify Connect',
    cover: np.coverUrl || 'icon.png',
    duration: durMs > 0 ? (durMs / 1000) : 0,
    formatName: 'SPOTIFY',
    sampleRate: inRate,
    bitsPerSample: 24,
    isSpotifyConnect: true,
  };
}

let _spotifyLastBarTrackKey = '';

function setSpotifyBarTransportDisabled(disabled) {
  if (typeof btnShuffle !== 'undefined' && btnShuffle) {
    btnShuffle.disabled = !!disabled;
    btnShuffle.style.opacity = disabled ? '0.35' : '';
    btnShuffle.style.pointerEvents = disabled ? 'none' : '';
  }
  if (typeof btnRepeat !== 'undefined' && btnRepeat) {
    btnRepeat.disabled = !!disabled;
    btnRepeat.style.opacity = disabled ? '0.35' : '';
    btnRepeat.style.pointerEvents = disabled ? 'none' : '';
  }
}

function renderSpotifyWidgetProgress() {
  if (document.hidden || !_spotifyConnectStreaming) return;
  const durMs = Math.max(0, _spotifyWidgetDurMs);
  const curMs = getSpotifyCurrentPositionMs();
  const ratio = durMs > 0 ? Math.min(1, Math.max(0, curMs / durMs)) : 0;

  if (typeof currentTimeLabel !== 'undefined' && currentTimeLabel) {
    const curTxt = formatSpotifyMs(curMs);
    if (currentTimeLabel._spLastTxt !== curTxt) {
      currentTimeLabel._spLastTxt = curTxt;
      currentTimeLabel.textContent = curTxt;
    }
  }
  if (typeof totalTimeLabel !== 'undefined' && totalTimeLabel) {
    const durTxt = formatSpotifyMs(durMs);
    if (totalTimeLabel._spLastTxt !== durTxt) {
      totalTimeLabel._spLastTxt = durTxt;
      totalTimeLabel.textContent = durTxt;
    }
  }
  if (typeof setScrubberFillPercent === 'function') {
    setScrubberFillPercent(ratio * 100);
  }
  if (typeof updateNowPlayingPlaybackProgress === 'function' && typeof isNowPlayingModalVisible === 'function' && isNowPlayingModalVisible()) {
    updateNowPlayingPlaybackProgress();
  }
}

function hideSpotifyFloatingWidget() {
  stopSpotifyWidgetProgressTimer();
  _spotifyWidgetVisible = false;
  _spotifyWidgetIsPlaying = false;
  _spotifyLastBarTrackKey = '';
  const widget = document.getElementById('spotifyFloatingWidget');
  if (widget) widget.style.display = 'none';
  const btnSpStop = document.getElementById('btnSpotifyRxStop');
  if (btnSpStop) btnSpStop.style.display = 'none';
  setSpotifyBarTransportDisabled(false);
  const heartBtn = document.getElementById('btnPlayerHeart');
  if (heartBtn) heartBtn.style.display = '';
  if (typeof currentTimeLabel !== 'undefined' && currentTimeLabel) currentTimeLabel._spLastTxt = '';
  if (typeof totalTimeLabel !== 'undefined' && totalTimeLabel) totalTimeLabel._spLastTxt = '';
}

function updateSpotifyFloatingWidget(np) {
  // Always keep legacy floating card hidden; Spotify Connect is fully integrated into the bottom player bar & fullscreen modal.
  const widget = document.getElementById('spotifyFloatingWidget');
  if (widget) widget.style.display = 'none';

  if (!_spotifyConnectStreaming || !np || !np.title) {
    hideSpotifyFloatingWidget();
    return;
  }

  // After user clicked disconnect (deactivate), stay hidden during brief cooldown
  if (Date.now() < _spotifyWidgetDismissedUntil) {
    hideSpotifyFloatingWidget();
    return;
  }

  // Only activate once Spotify actually starts playing;
  // once active, keep integrated while paused so user can press Play to resume.
  if (!_spotifyWidgetVisible && !np.isPlaying) {
    return;
  }

  const trackKey = `${np.uri || ''}|${np.title || ''}|${np.artist || ''}|${np.album || ''}|${np.coverUrl || ''}`;
  const trackChanged = trackKey !== _spotifyLastBarTrackKey;
  _spotifyLastBarTrackKey = trackKey;

  _spotifyWidgetVisible = true;
  _spotifyWidgetIsPlaying = !!np.isPlaying;
  _spotifyWidgetPosMs = Number(np.positionMs) || 0;
  _spotifyWidgetDurMs = Number(np.durationMs) || 0;
  _spotifyWidgetPosUpdatedAt = Date.now();

  // Sync bottom player bar cover, title, artist/album, disconnect button, and badges
  if (typeof playerCoverImg !== 'undefined' && playerCoverImg) {
    const targetSrc = np.coverUrl || 'icon.png';
    if (playerCoverImg.getAttribute('data-sp-src') !== targetSrc) {
      playerCoverImg.setAttribute('data-sp-src', targetSrc);
      playerCoverImg.src = targetSrc;
      playerCoverImg.onerror = () => {
        playerCoverImg.onerror = null;
        playerCoverImg.src = 'icon.png';
      };
    }
  }
  if (typeof playerTitle !== 'undefined' && playerTitle) {
    playerTitle.textContent = np.title;
    playerTitle.title = np.title;
  }
  if (typeof playerArtist !== 'undefined' && playerArtist) {
    const sub = [np.artist, np.album].filter(Boolean).join(' — ') || 'Spotify Connect';
    playerArtist.textContent = sub;
    playerArtist.title = sub;
  }
  const btnSpStop = document.getElementById('btnSpotifyRxStop');
  if (btnSpStop) btnSpStop.style.display = 'inline-flex';
  const heartBtn = document.getElementById('btnPlayerHeart');
  if (heartBtn) heartBtn.style.display = 'none';
  if (typeof updatePlayerReplayGainBadge === 'function') {
    updatePlayerReplayGainBadge(null);
  }
  setSpotifyBarTransportDisabled(true);

  if (typeof state !== 'undefined') {
    state.isPlaying = _spotifyWidgetIsPlaying;
  }
  if (typeof updatePlayPauseBtnUI === 'function') {
    updatePlayPauseBtnUI();
  }
  if (typeof updateSignalPathUI === 'function') {
    updateSignalPathUI();
  }

  renderSpotifyWidgetProgress();

  if (_spotifyWidgetIsPlaying && !_spotifyWidgetProgressTimer) {
    _spotifyWidgetProgressTimer = setInterval(renderSpotifyWidgetProgress, 250);
  } else if (!_spotifyWidgetIsPlaying) {
    stopSpotifyWidgetProgressTimer();
  }

  // Auto-refresh fullscreen modal (cover, dynamic backdrop, album info, synced lyrics, deck visualizer) on track change
  if (trackChanged && typeof isNowPlayingModalVisible === 'function' && isNowPlayingModalVisible() && typeof updateNowPlayingModalContent === 'function') {
    updateNowPlayingModalContent();
  }
}

async function spotifyConnectTogglePlayPause() {
  if (!_spotifyConnectStreaming || !window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
  const cmd = _spotifyWidgetIsPlaying ? 'pause' : 'play';
  try {
    await window.electronAPI.spotifyConnectCtl(cmd);
    _spotifyWidgetPosMs = getSpotifyCurrentPositionMs();
    _spotifyWidgetIsPlaying = (cmd === 'play');
    _spotifyWidgetPosUpdatedAt = Date.now();
    if (_spotifyConnectNowPlaying) {
      _spotifyConnectNowPlaying.isPlaying = _spotifyWidgetIsPlaying;
      _spotifyConnectNowPlaying.positionMs = _spotifyWidgetPosMs;
    }
    if (typeof state !== 'undefined') {
      state.isPlaying = _spotifyWidgetIsPlaying;
    }
    if (typeof updatePlayPauseBtnUI === 'function') {
      updatePlayPauseBtnUI();
    }
    if (_spotifyWidgetIsPlaying && !_spotifyWidgetProgressTimer) {
      _spotifyWidgetProgressTimer = setInterval(renderSpotifyWidgetProgress, 250);
    } else if (!_spotifyWidgetIsPlaying) {
      stopSpotifyWidgetProgressTimer();
    }
    renderSpotifyWidgetProgress();
    setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 350);
  } catch (err) {
    console.warn('[SpotifyConnect] play/pause failed:', err);
  }
}

async function spotifyConnectNext() {
  if (!_spotifyConnectStreaming || !window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
  try {
    await window.electronAPI.spotifyConnectCtl('next');
    setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 350);
  } catch (err) {
    console.warn('[SpotifyConnect] next failed:', err);
  }
}

async function spotifyConnectPrev() {
  if (!_spotifyConnectStreaming || !window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
  try {
    await window.electronAPI.spotifyConnectCtl('prev');
    setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 350);
  } catch (err) {
    console.warn('[SpotifyConnect] prev failed:', err);
  }
}

async function spotifyConnectSeekSec(targetSec) {
  if (!_spotifyConnectStreaming || _spotifyWidgetDurMs <= 0) return;
  if (!window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
  const targetMs = Math.max(0, Math.min(_spotifyWidgetDurMs, Math.round((Number(targetSec) || 0) * 1000)));
  try {
    await window.electronAPI.spotifyConnectCtl('seek', targetMs);
    _spotifyWidgetPosMs = targetMs;
    _spotifyWidgetPosUpdatedAt = Date.now();
    if (_spotifyConnectNowPlaying) {
      _spotifyConnectNowPlaying.positionMs = targetMs;
    }
    renderSpotifyWidgetProgress();
    setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 450);
  } catch (err) {
    console.warn('[SpotifyConnect] seek failed:', err);
  }
}

async function startSpotifyConnectStreaming(np) {
  if (!_spotifyConnectListening || _spotifyConnectStreaming || _spotifyConnectStreamBusy) return;

  if (!isActiveZoneSpotifyAllowed()) {
    _spotifyWidgetDismissedUntil = Date.now() + 3000;
    showToast('⚠️ 避免音訊回授：使用 Spotify Connect 時請先選擇 DLNA 或 ASIO 設備');
    if (window.electronAPI && typeof window.electronAPI.spotifyConnectCtl === 'function') {
      window.electronAPI.spotifyConnectCtl('deactivate').catch(() => {});
    }
    return;
  }

  _spotifyConnectStreamBusy = true;
  try {
    await yieldExternalSources('spotify');
    const dspCfg = buildAudioCaptureDspConfig(48000);
    const st = await window.electronAPI.spotifyConnectBeginStream(dspCfg);
    if (!_spotifyConnectListening) {
      if (window.electronAPI && typeof window.electronAPI.spotifyConnectEndStream === 'function') {
        await window.electronAPI.spotifyConnectEndStream(true).catch(() => {});
      }
      return;
    }
    _spotifyConnectStreaming = true;
    _spotifyConnectNowPlaying = np;
    _spotifyConnectDlnaMetaKey = '';
    if (st && st.captureStatus) {
      _audioCaptureLastStatus = st.captureStatus;
      await startAudioCapturePlayback(st.captureStatus, { skipYield: true });
    }
    if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
    updateSpotifyConnectStatusUI(_audioCaptureLastStatus);
    updateSpotifyFloatingWidget(np);
  } catch (err) {
    console.warn('[SpotifyConnect] begin stream failed:', err);
    _spotifyConnectStreaming = false;
    _spotifyConnectNowPlaying = null;
    _spotifyConnectDlnaMetaKey = '';
    hideSpotifyFloatingWidget();
    stopAudioCapturePlayback(true);
    _audioCaptureLastStatus = null;
    if (window.electronAPI && typeof window.electronAPI.spotifyConnectEndStream === 'function') {
      await window.electronAPI.spotifyConnectEndStream(true).catch(() => {});
    }
    if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
    updateSpotifyConnectStatusUI(null);
    showToast(`Spotify Connect 播放啟動失敗：${err?.message || err}`);
  } finally {
    _spotifyConnectStreamBusy = false;
  }
}

async function stopSpotifyConnectStreaming(deactivate = true, restorePlayerUi = true) {
  _spotifyWidgetDismissedUntil = Date.now() + 2500;
  hideSpotifyFloatingWidget();
  const wasStreaming = _spotifyConnectStreaming;
  _spotifyConnectStreaming = false;
  _spotifyConnectNowPlaying = null;
  _spotifyConnectDlnaMetaKey = '';
  _spotifyConnectDlnaSyncInFlight = false;
  _spotifyConnectPendingDlnaNp = null;
  if (wasStreaming || _audioCaptureActiveStreamId !== 0) {
    stopAudioCapturePlayback(restorePlayerUi);
  }
  _audioCaptureLastStatus = null;
  if (window.electronAPI && typeof window.electronAPI.spotifyConnectEndStream === 'function') {
    await window.electronAPI.spotifyConnectEndStream(deactivate).catch(() => {});
  }
  if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
  updateSpotifyConnectStatusUI(null);
  if (typeof updateSignalPathUI === 'function') updateSignalPathUI();
  if (typeof isNowPlayingModalVisible === 'function' && isNowPlayingModalVisible()) {
    if (state.currentTrackIndex >= 0 && state.queue[state.currentTrackIndex]) {
      if (typeof updateNowPlayingModalContent === 'function') updateNowPlayingModalContent();
    } else if (typeof closeNowPlayingModal === 'function') {
      closeNowPlayingModal();
    }
  }
}

async function handleSpotifyNowPlayingUpdate(npRaw) {
  if (!_spotifyConnectListening || Date.now() < _spotifyWidgetDismissedUntil) return;
  const parsed = extractSpotifyNowPlayingSummary(npRaw);
  if (!_spotifyConnectStreaming) {
    if (parsed && parsed.title && parsed.isPlaying) {
      await startSpotifyConnectStreaming(parsed);
    }
  } else {
    if (!parsed) {
      await stopSpotifyConnectStreaming(false, true);
      return;
    }
    _spotifyConnectNowPlaying = parsed;
    updateSpotifyConnectStatusUI(_audioCaptureLastStatus);
    updateSpotifyFloatingWidget(parsed);
    if (parsed.title && parsed.isPlaying && isActiveZoneDlnaTarget() && _audioCaptureLastStatus && _audioCaptureLastStatus.running) {
      await pushSpotifyMetadataToDlna(_audioCaptureLastStatus, parsed);
    }
  }
}

async function pollSpotifyNowPlaying(checkStatus = false) {
  if (!_spotifyConnectListening || !window.electronAPI) {
    stopSpotifyConnectPolling();
    return;
  }
  if (_spotifyConnectPollInFlight || _spotifyConnectStreamBusy) return;
  _spotifyConnectPollInFlight = true;
  try {
    if (checkStatus && typeof window.electronAPI.spotifyConnectStatus === 'function') {
      const st = await window.electronAPI.spotifyConnectStatus();
      if (!st || !st.running) {
        const errMsg = st && st.lastError ? st.lastError : '';
        await setSpotifyConnectEnabled(false, false, true, { persistPref: false });
        if (errMsg) showToast(errMsg);
        return;
      }
      if (st.streaming && st.captureStatus) {
        _audioCaptureLastStatus = st.captureStatus;
      }
    }
    if (Date.now() < _spotifyWidgetDismissedUntil) {
      hideSpotifyFloatingWidget();
      return;
    }
    // Real-time soloist trace WS events drive track updates instantly;
    // only fall back to ctl now --json if no push event was received recently.
    const pushStale = !checkStatus || (Date.now() - _spotifyConnectLastPushAt > 8000);
    if (pushStale && typeof window.electronAPI.spotifyConnectNowPlaying === 'function') {
      const npRaw = await window.electronAPI.spotifyConnectNowPlaying();
      await handleSpotifyNowPlayingUpdate(npRaw);
    }
  } catch (_) {
  } finally {
    _spotifyConnectPollInFlight = false;
  }
}

function refreshSpotifyNowPlayingOnce() {
  return pollSpotifyNowPlaying(false);
}

function buildSpotifyDlnaMetaKey(np) {
  if (!np) return '';
  return [
    state.activeAudioZone || '',
    np.uri || '',
    np.title || '',
    np.artist || '',
    np.album || '',
    np.coverUrl || '',
  ].join('|');
}

async function pushSpotifyMetadataToDlna(capStatus, np) {
  if (!_spotifyConnectStreaming || !capStatus || !capStatus.running || !np || !np.title) return;
  if (!isActiveZoneDlnaTarget()) return;
  if (!window.electronAPI || typeof window.electronAPI.dlnaPlayLiveUrl !== 'function') return;
  if (_spotifyConnectDlnaSyncInFlight) {
    _spotifyConnectPendingDlnaNp = np;
    return;
  }

  const metaKey = buildSpotifyDlnaMetaKey(np);
  if (metaKey === _spotifyConnectDlnaMetaKey) return;

  _spotifyConnectDlnaSyncInFlight = true;
  try {
    const sid = Number(capStatus.streamId) || 1;
    const outRate = Number(capStatus.outputRate) || 48000;
    const dsdRate = Number(capStatus.dsdRate) || 0;
    const isDsdOut = dsdRate >= 2822400;
    const lanHost = capStatus.localIp || '127.0.0.1';
    const spSeq = ++_spotifyConnectDlnaSyncSeq;
    const liveUrl = isDsdOut
      ? `http://${lanHost}:39840/capture-rx/live.dsf?sid=${sid}&rate=${dsdRate}&sp=${spSeq}&preroll_ms=1300`
      : `http://${lanHost}:39840/capture-rx/live.wav?sid=${sid}&rate=${outRate}&sp=${spSeq}&preroll_ms=1300`;

    await window.electronAPI.dlnaPlayLiveUrl({
      deviceId: state.activeAudioZone,
      streamUrl: liveUrl,
      title: np.title,
      artist: np.artist || 'Spotify Connect',
      album: np.album || 'Spotify Connect',
      coverUrl: np.coverUrl || null,
      sampleRate: isDsdOut ? 352800 : outRate,
      dsdHz: isDsdOut ? dsdRate : null,
    });
    _audioCaptureActiveDlnaDeviceId = state.activeAudioZone;
    _spotifyConnectDlnaMetaKey = metaKey;
  } catch (err) {
    console.warn('[SpotifyConnect] Failed to push metadata/artwork to DLNA:', err);
  } finally {
    _spotifyConnectDlnaSyncInFlight = false;
    if (_spotifyConnectPendingDlnaNp && _spotifyConnectStreaming) {
      const nextNp = _spotifyConnectPendingDlnaNp;
      _spotifyConnectPendingDlnaNp = null;
      if (buildSpotifyDlnaMetaKey(nextNp) !== _spotifyConnectDlnaMetaKey && _audioCaptureLastStatus && _audioCaptureLastStatus.running) {
        pushSpotifyMetadataToDlna(_audioCaptureLastStatus, nextNp).catch(() => {});
      }
    }
  }
}

function formatSpotifyRouteDesc(capStatus) {
  const inRate = Number(capStatus && capStatus.inputRate) || 48000;
  const outRate = Number(capStatus && capStatus.outputRate) || inRate;
  const inKhz = (inRate / 1000).toFixed(inRate % 1000 === 0 ? 0 : 1);
  const dsdRate = Number(capStatus && capStatus.dsdRate) || 0;
  let fmtLabel = `${(outRate / 1000).toFixed(outRate % 1000 === 0 ? 0 : 1)}kHz PCM`;
  if (_audioCaptureActiveAirplayDeviceId) {
    fmtLabel = '44.1kHz ALAC (AirPlay)';
  } else if (isActiveZoneDlnaTarget() && dsdRate >= 2822400 && capStatus && capStatus.dsdMode) {
    fmtLabel = String(capStatus.dsdMode).toUpperCase();
  }
  const dstLabel = _audioCaptureActiveAirplayDeviceId && state.activeDlnaDevice
    ? state.activeDlnaDevice.name
    : (_audioCaptureActiveDlnaDeviceId && state.activeDlnaDevice
      ? state.activeDlnaDevice.name
      : (typeof isAsioZone === 'function' && isAsioZone(state.activeAudioZone) && state.activeAsioDevice
        ? `${state.activeAsioDevice.name} (ASIO)`
        : 'System Output'));
  return `${inKhz}kHz → ${fmtLabel} (${dstLabel})`;
}

function updateSpotifyConnectStatusUI(capStatus) {
  const statusEl = document.getElementById('spotifyConnectStatusText');
  const btnSpStop = document.getElementById('btnSpotifyRxStop');
  if (btnSpStop) btnSpStop.style.display = _spotifyConnectStreaming ? 'inline-flex' : 'none';
  if (_spotifyConnectStreaming) {
    clearExternalSourceInfoUI();
  }
  if (!statusEl) return;
  if (!_spotifyConnectListening) {
    statusEl.style.display = 'none';
    statusEl.textContent = '';
    return;
  }
  if (!_spotifyConnectStreaming || !capStatus || !capStatus.running) {
    statusEl.textContent = `監聽中 · ${_spotifyConnectDeviceName}`;
    statusEl.style.display = 'block';
    return;
  }
  const routeDesc = formatSpotifyRouteDesc(capStatus);
  const np = _spotifyConnectNowPlaying;
  if (np && np.title) {
    const metaParts = [np.artist, np.album].filter(Boolean).join(' · ');
    const trackText = metaParts ? `${np.title} — ${metaParts}` : np.title;
    statusEl.textContent = `${_spotifyConnectDeviceName} · ${trackText} · ${routeDesc}`;
  } else {
    statusEl.textContent = `${_spotifyConnectDeviceName} · ${routeDesc}`;
  }
  statusEl.style.display = 'block';
}

function stopSpotifyConnectPolling() {
  if (_spotifyConnectPollTimer) {
    clearInterval(_spotifyConnectPollTimer);
    _spotifyConnectPollTimer = null;
  }
}

function startSpotifyConnectPolling() {
  stopSpotifyConnectPolling();
  _spotifyConnectPollTimer = setInterval(() => {
    pollSpotifyNowPlaying(true);
  }, 4000);
}

function persistSpotifyConnectConfigLocal(soloistPath, apiKey) {
  try {
    localStorage.setItem(SPOTIFY_SOLOIST_PATH_KEY, String(soloistPath || '').trim());
    localStorage.setItem(SPOTIFY_API_KEY_STORAGE_KEY, String(apiKey || '').trim());
  } catch (_) {}
}

function saveSpotifyConnectConfig(immediate = false) {
  const pathEl = document.getElementById('spotifySoloistPathInput');
  const keyEl = document.getElementById('spotifyApiKeyInput');
  const soloistPath = String(pathEl ? pathEl.value : '').trim();
  const apiKey = String(keyEl ? keyEl.value : '').trim();
  const cfgKey = `${soloistPath}\0${apiKey}`;
  if (cfgKey === _spotifyLastSavedConfigKey) return;

  persistSpotifyConnectConfigLocal(soloistPath, apiKey);

  const commit = () => {
    _spotifyConnectSaveTimer = null;
    if (cfgKey === _spotifyLastSavedConfigKey) return;
    _spotifyLastSavedConfigKey = cfgKey;
    if (window.electronAPI && typeof window.electronAPI.spotifyConnectSetConfig === 'function') {
      window.electronAPI.spotifyConnectSetConfig(soloistPath, apiKey).catch(() => {});
    }
  };

  if (_spotifyConnectSaveTimer) {
    clearTimeout(_spotifyConnectSaveTimer);
    _spotifyConnectSaveTimer = null;
  }
  if (immediate) {
    commit();
  } else {
    _spotifyConnectSaveTimer = setTimeout(commit, 350);
  }
}

async function loadSpotifyConnectConfig() {
  const pathEl = document.getElementById('spotifySoloistPathInput');
  const keyEl = document.getElementById('spotifyApiKeyInput');
  const cb = document.getElementById('toggleSpotifyConnect');
  const lbl = document.getElementById('toggleSpotifyConnectLabel');
  let savedEnabled = null;
  try {
    const localPath = localStorage.getItem(SPOTIFY_SOLOIST_PATH_KEY) || '';
    const localKey = localStorage.getItem(SPOTIFY_API_KEY_STORAGE_KEY) || '';
    const localEn = localStorage.getItem(SPOTIFY_CONNECT_ENABLED_KEY);
    if (localEn === '1' || localEn === '0') savedEnabled = localEn === '1';
    if (pathEl && localPath) pathEl.value = localPath;
    if (keyEl && localKey) keyEl.value = localKey;
    _spotifyLastSavedConfigKey = `${localPath.trim()}\0${localKey.trim()}`;
  } catch (_) {}

  if (window.electronAPI && typeof window.electronAPI.spotifyConnectGetConfig === 'function') {
    try {
      const cfg = await window.electronAPI.spotifyConnectGetConfig();
      if (cfg) {
        if (pathEl && cfg.soloistPath) pathEl.value = cfg.soloistPath;
        if (keyEl && cfg.apiKey) keyEl.value = cfg.apiKey;
        const p = String(pathEl ? pathEl.value : (cfg.soloistPath || '')).trim();
        const k = String(keyEl ? keyEl.value : (cfg.apiKey || '')).trim();
        _spotifyLastSavedConfigKey = `${p}\0${k}`;
        persistSpotifyConnectConfigLocal(p, k);
        if (typeof cfg.enabled === 'boolean') {
          savedEnabled = cfg.enabled;
          try { localStorage.setItem(SPOTIFY_CONNECT_ENABLED_KEY, savedEnabled ? '1' : '0'); } catch (_) {}
        }
      }
    } catch (_) {}
  }

  const shouldEnable = !!savedEnabled;
  if (cb) cb.checked = shouldEnable;
  if (lbl) lbl.textContent = shouldEnable ? '是' : '否';

  // Auto-start standby listening on launch if user previously enabled Spotify Connect (like AirPlay Receiver)
  const finalPath = String(pathEl ? pathEl.value : '').trim();
  const finalKey = String(keyEl ? keyEl.value : '').trim();
  if (shouldEnable && finalPath && finalKey && !_spotifyConnectListening) {
    setSpotifyConnectEnabled(true, false).catch(() => {});
  }
}

async function setSpotifyConnectEnabled(enabled, showFeedback = false, restorePlayerUi = true, options = {}) {
  const val = !!enabled;
  const persistPref = options.persistPref !== false;
  const cb = document.getElementById('toggleSpotifyConnect');
  const lbl = document.getElementById('toggleSpotifyConnectLabel');
  const pathEl = document.getElementById('spotifySoloistPathInput');
  const keyEl = document.getElementById('spotifyApiKeyInput');

  if (_spotifyConnectToggleBusy) {
    if (cb) cb.checked = _spotifyConnectListening;
    if (lbl) lbl.textContent = _spotifyConnectListening ? '是' : '否';
    return;
  }

  _spotifyConnectToggleBusy = true;
  if (cb) cb.disabled = true;
  try {
    if (!val) {
      if (persistPref) {
        try { localStorage.setItem(SPOTIFY_CONNECT_ENABLED_KEY, '0'); } catch (_) {}
      }
      stopSpotifyConnectPolling();
      hideSpotifyFloatingWidget();
      const wasStreaming = _spotifyConnectStreaming;
      _spotifyConnectListening = false;
      _spotifyConnectStreaming = false;
      _spotifyConnectNowPlaying = null;
      _spotifyConnectDlnaMetaKey = '';
      _spotifyConnectDlnaSyncInFlight = false;
      _spotifyConnectPendingDlnaNp = null;
      _spotifyWidgetDismissedUntil = 0;
      if (cb) cb.checked = false;
      if (lbl) lbl.textContent = '否';
      if (wasStreaming || _audioCaptureActiveStreamId !== 0) {
        stopAudioCapturePlayback(restorePlayerUi);
      }
      _audioCaptureLastStatus = null;
      updateSpotifyConnectStatusUI(null);
      if (window.electronAPI && typeof window.electronAPI.spotifyConnectStop === 'function') {
        try {
          await window.electronAPI.spotifyConnectStop(persistPref);
        } catch (_) {}
      }
      if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
      if (showFeedback) showToast('已停止 Spotify Connect');
      return;
    }

    const soloistPath = String(pathEl ? pathEl.value : '').trim();
    const apiKey = String(keyEl ? keyEl.value : '').trim();
    if (!soloistPath) {
      if (cb) cb.checked = false;
      if (lbl) lbl.textContent = '否';
      if (showFeedback) showToast('請先設定 soloist.exe 的檔案位置');
      return;
    }
    if (!apiKey) {
      if (cb) cb.checked = false;
      if (lbl) lbl.textContent = '否';
      if (showFeedback) showToast('請先輸入 Soloist API Key');
      return;
    }

    // Backend spotify_connect_start persists config + enabled=true to DB; sync local cache & dedup key
    persistSpotifyConnectConfigLocal(soloistPath, apiKey);
    _spotifyLastSavedConfigKey = `${soloistPath}\0${apiKey}`;
    if (persistPref) {
      try { localStorage.setItem(SPOTIFY_CONNECT_ENABLED_KEY, '1'); } catch (_) {}
    }
    if (cb) cb.checked = true;
    if (lbl) lbl.textContent = '是';

    if (window.electronAPI && typeof window.electronAPI.spotifyConnectStart === 'function') {
      try {
        const st = await window.electronAPI.spotifyConnectStart(soloistPath, apiKey, 'rooPlayer', null);
        _spotifyConnectListening = true;
        _spotifyConnectStreaming = false;
        _spotifyConnectDeviceName = (st && st.deviceName) || 'rooPlayer';
        _spotifyConnectNowPlaying = null;
        updateSpotifyConnectStatusUI(null);
        startSpotifyConnectPolling();
        if (showFeedback) showToast(`已啟動 Spotify Connect 監聽（裝置名稱：${_spotifyConnectDeviceName}）`);
      } catch (err) {
        console.warn('[SpotifyConnect] start failed:', err);
        if (persistPref) {
          try { localStorage.setItem(SPOTIFY_CONNECT_ENABLED_KEY, '0'); } catch (_) {}
        }
        _spotifyConnectListening = false;
        _spotifyConnectStreaming = false;
        stopSpotifyConnectPolling();
        hideSpotifyFloatingWidget();
        if (cb) cb.checked = false;
        if (lbl) lbl.textContent = '否';
        _audioCaptureLastStatus = null;
        updateSpotifyConnectStatusUI(null);
        if (window.electronAPI && typeof window.electronAPI.spotifyConnectStop === 'function') {
          await window.electronAPI.spotifyConnectStop(persistPref).catch(() => {});
        }
        if (showFeedback) showToast(`Spotify Connect 啟動失敗：${err?.message || err}`);
      }
    }
  } finally {
    _spotifyConnectToggleBusy = false;
    if (cb) cb.disabled = false;
  }
}

function bindSpotifyConnectEvents() {
  if (_spotifyConnectEventsBound) return;
  _spotifyConnectEventsBound = true;

  if (window.electronAPI && typeof window.electronAPI.onSpotifyConnectNowPlaying === 'function') {
    window.electronAPI.onSpotifyConnectNowPlaying((npRaw) => {
      _spotifyConnectLastPushAt = Date.now();
      handleSpotifyNowPlayingUpdate(npRaw).catch(() => {});
    });
  }

  const cb = document.getElementById('toggleSpotifyConnect');
  if (cb) {
    cb.addEventListener('change', () => {
      setSpotifyConnectEnabled(cb.checked, true).catch(() => {});
    });
  }

  const pathEl = document.getElementById('spotifySoloistPathInput');
  if (pathEl) {
    pathEl.addEventListener('input', () => saveSpotifyConnectConfig(false));
    pathEl.addEventListener('change', () => saveSpotifyConnectConfig(true));
    pathEl.addEventListener('blur', () => saveSpotifyConnectConfig(true));
  }

  const keyEl = document.getElementById('spotifyApiKeyInput');
  if (keyEl) {
    keyEl.addEventListener('input', () => saveSpotifyConnectConfig(false));
    keyEl.addEventListener('change', () => saveSpotifyConnectConfig(true));
    keyEl.addEventListener('blur', () => saveSpotifyConnectConfig(true));
  }

  const linkSoloistApply = document.getElementById('linkSpotifySoloistApply');
  if (linkSoloistApply) {
    linkSoloistApply.addEventListener('click', (e) => {
      e.preventDefault();
      const url = 'https://developer.spotify.com/personal/documentation/soloist';
      if (window.electronAPI && typeof window.electronAPI.openExternal === 'function') {
        window.electronAPI.openExternal(url);
      } else {
        window.open(url, '_blank', 'noopener,noreferrer');
      }
    });
  }

  const btnBrowse = document.getElementById('btnBrowseSoloistPath');
  if (btnBrowse) {
    btnBrowse.addEventListener('click', async () => {
      if (!window.electronAPI || typeof window.electronAPI.spotifyConnectPickBinary !== 'function') return;
      try {
        const picked = await window.electronAPI.spotifyConnectPickBinary(pathEl ? pathEl.value : '');
        if (picked && pathEl) {
          pathEl.value = picked;
          saveSpotifyConnectConfig(true);
        }
      } catch (err) {
        console.warn('[SpotifyConnect] pick binary failed:', err);
      }
    });
  }

  const btnStop = document.getElementById('btnSpotifyRxStop');
  if (btnStop) {
    btnStop.addEventListener('click', async () => {
      await stopSpotifyConnectStreaming(true, true);
      showToast('已斷開 Spotify 連線（保持監聽中）');
    });
  }

  const btnWidgetPrev = document.getElementById('btnSpotifyWidgetPrev');
  if (btnWidgetPrev) {
    btnWidgetPrev.addEventListener('click', async () => {
      if (!_spotifyConnectStreaming || !window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
      try {
        await window.electronAPI.spotifyConnectCtl('prev');
        setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 350);
      } catch (err) {
        console.warn('[SpotifyConnect] prev failed:', err);
      }
    });
  }

  const btnWidgetPlayPause = document.getElementById('btnSpotifyWidgetPlayPause');
  if (btnWidgetPlayPause) {
    btnWidgetPlayPause.addEventListener('click', async () => {
      if (!_spotifyConnectStreaming || !window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
      const cmd = _spotifyWidgetIsPlaying ? 'pause' : 'play';
      try {
        await window.electronAPI.spotifyConnectCtl(cmd);
        _spotifyWidgetIsPlaying = (cmd === 'play');
        _spotifyWidgetPosUpdatedAt = Date.now();
        const playIcon = document.getElementById('spotifyWidgetPlayIcon');
        const pauseIcon = document.getElementById('spotifyWidgetPauseIcon');
        if (playIcon) playIcon.style.display = _spotifyWidgetIsPlaying ? 'none' : 'block';
        if (pauseIcon) pauseIcon.style.display = _spotifyWidgetIsPlaying ? 'block' : 'none';
        if (_spotifyWidgetIsPlaying && !_spotifyWidgetProgressTimer) {
          _spotifyWidgetProgressTimer = setInterval(renderSpotifyWidgetProgress, 250);
        } else if (!_spotifyWidgetIsPlaying) {
          stopSpotifyWidgetProgressTimer();
        }
        setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 350);
      } catch (err) {
        console.warn('[SpotifyConnect] play/pause failed:', err);
      }
    });
  }

  const btnWidgetNext = document.getElementById('btnSpotifyWidgetNext');
  if (btnWidgetNext) {
    btnWidgetNext.addEventListener('click', async () => {
      if (!_spotifyConnectStreaming || !window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
      try {
        await window.electronAPI.spotifyConnectCtl('next');
        setTimeout(() => { refreshSpotifyNowPlayingOnce(); }, 350);
      } catch (err) {
        console.warn('[SpotifyConnect] next failed:', err);
      }
    });
  }

  const progressBar = document.getElementById('spotifyWidgetProgressBar');
  if (progressBar) {
    progressBar.addEventListener('click', async (e) => {
      if (!_spotifyConnectStreaming || _spotifyWidgetDurMs <= 0) return;
      if (!window.electronAPI || typeof window.electronAPI.spotifyConnectCtl !== 'function') return;
      const rect = progressBar.getBoundingClientRect();
      if (!rect || rect.width <= 0) return;
      const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
      const targetMs = Math.round(ratio * _spotifyWidgetDurMs);
      try {
        await window.electronAPI.spotifyConnectCtl('seek', targetMs);
        _spotifyWidgetPosMs = targetMs;
        _spotifyWidgetPosUpdatedAt = Date.now();
        renderSpotifyWidgetProgress();
      } catch (err) {
        console.warn('[SpotifyConnect] seek failed:', err);
      }
    });
  }

  const btnWidgetClose = document.getElementById('btnSpotifyWidgetClose');
  if (btnWidgetClose) {
    btnWidgetClose.addEventListener('click', async () => {
      await stopSpotifyConnectStreaming(true, true);
      showToast('已斷開 Spotify 連線（保持監聽中）');
    });
  }
}
