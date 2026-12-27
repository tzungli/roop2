// ----------------- Spotify Connect (Soloist + Windows Process Loopback) -----------------
function isSpotifyAllowedZoneId(zoneId) {
  const id = String(zoneId || '').trim();
  if (!id || id === 'local') return false;
  if (id.startsWith('airplay:') || id.startsWith('hqp:')) return false;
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
  return {
    title, artist, album, coverUrl, uri, isPlaying, positionMs, durationMs,
    qualityTier: String(payload.qualityTier || ''),
    sourceBitDepth: Number(payload.sourceBitDepth) || 0,
  };
}

const SPOTIFY_QUALITY_NAMES = { low: '低音質', normal: '一般音質', high: '高音質', very_high: '極高音質', lossless: '無損' };

// Lossy coding, or the Windows mixer converting Spotify's 44.1 kHz to another rate, leaves no flat
// tops for the declipper to find.
function spotifyCanDeclip(inputRate) {
  return inputRate === 44100 && (!_spotifyQualityTier || _spotifyQualityTier === 'lossless');
}

// Between songs the quality can be missing for a moment; keep the last one then.
function syncSpotifyDeclip() {
  _spotifyQualityTier = (_spotifyConnectNowPlaying && _spotifyConnectNowPlaying.qualityTier) || _spotifyQualityTier;
  const can = spotifyCanDeclip(Number(_audioCaptureLastStatus && _audioCaptureLastStatus.inputRate));
  if (can === _spotifyDeclipAllowed) return;
  _spotifyDeclipAllowed = can;
  if (buildDspExtraPayload().declip) syncAudioCaptureDsp();
}

// Empty with a soloist.exe that does not report the quality.
function formatSpotifyQuality(np) {
  const tier = np ? SPOTIFY_QUALITY_NAMES[np.qualityTier] : '';
  if (!tier) return '';
  return np.sourceBitDepth ? `${tier} ${np.sourceBitDepth}bit` : tier;
}

// ----------------- Shuffle, repeat and volume shared with the phone -----------------
// Null unless Spotify owns the player bar and has reported its options.
function getSpotifyPlayerOptions() {
  if (!_spotifyWidgetVisible || _spotifyControls.shuffle === null || !_spotifyControls.repeat) return null;
  return {
    shuffle: _spotifyControls.shuffle,
    repeatMode: { off: 'off', context: 'all', track: 'one' }[_spotifyControls.repeat],
  };
}

function updateSpotifyControls(controls) {
  if (!controls) return;
  if (typeof controls.shuffle === 'boolean') _spotifyControls.shuffle = controls.shuffle;
  if (controls.repeat) _spotifyControls.repeat = controls.repeat;
  if (_spotifyWidgetVisible) {
    setSpotifyBarTransportDisabled(!getSpotifyPlayerOptions());
    updateShuffleUI();
    updateRepeatUI();
  }
  if (Number.isFinite(controls.volume)) applySpotifyPhoneVolume(controls.volume);
}

async function sendSpotifyPlayerOption(command, value) {
  try {
    await window.electronAPI.spotifyConnectCtl(command, value);
    updateSpotifyControls(command === 'shuffle' ? { shuffle: value === 'on' } : { repeat: value });
  } catch (err) {
    console.warn(`[SpotifyConnect] ${command} failed:`, err);
  }
}

function spotifyConnectToggleShuffle() {
  return sendSpotifyPlayerOption('shuffle', _spotifyControls.shuffle ? 'off' : 'on');
}

function spotifyConnectCycleRepeat() {
  const next = { off: 'context', context: 'track', track: 'off' }[_spotifyControls.repeat];
  return sendSpotifyPlayerOption('repeat', next);
}

// The DLNA device's own volume when it has one that may be changed and the phone already follows
// it; otherwise rooPlayer scales the audio itself.
function getSpotifyDeviceVolumeCap() {
  return _spotifyVolumeZone === state.activeAudioZone ? readSpotifyDeviceVolumeCap() : null;
}

function readSpotifyDeviceVolumeCap() {
  if (state.lineOut || !isActiveZoneDlnaTarget()) return null;
  const cap = zoneVolumeCaps.get(state.activeAudioZone);
  return cap && cap.supported && Number.isFinite(cap.volume) ? cap : null;
}

function getSpotifySoftwareVolume() {
  if (!_spotifyVolumePassthrough || getSpotifyDeviceVolumeCap()) return 100;
  return _spotifyControls.volume ?? 100;
}

function applySpotifyGain() {
  const v = getSpotifySoftwareVolume() / 100;
  // Cubic, so that the slider feels even; 100% leaves the samples untouched
  return window.electronAPI.spotifyConnectSetGain(v * v * v).catch(() => {});
}

// Called before a player connects. The phone takes over the device's volume, never the other way
// round: a phone at 100% must not make the device jump to full volume.
async function syncSpotifyVolumeWithOutput() {
  if (!_spotifyVolumePassthrough) return;
  _spotifyVolumeZone = null;
  if (isActiveZoneDlnaTarget() && !state.lineOut) {
    const dev = state.activeDlnaDevice;
    // Another probe may be under way; wait for its answer rather than trust an old volume
    for (let i = 0; i < 10 && zoneVolumeProbing.has(dev.id); i++) {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    const cap = await probeZoneVolumeCapability(dev, { force: true });
    if (cap && state.activeAudioZone === dev.id && readSpotifyDeviceVolumeCap()) {
      _spotifyVolumeZone = dev.id;
      sendSpotifyPhoneVolume(Math.round(cap.volume));
    }
  }
  await applySpotifyGain();
}

function sendSpotifyPhoneVolume(pct) {
  _spotifyControls.volume = pct;
  _spotifyVolumeSyncUntil = Date.now() + 2000;
  if (_spotifyVolumeSendTimer) clearTimeout(_spotifyVolumeSendTimer);
  _spotifyVolumeSendTimer = setTimeout(async () => {
    _spotifyVolumeSendTimer = null;
    try {
      await window.electronAPI.spotifyConnectCtl('volume', pct);
      _spotifyVolumeSyncUntil = Date.now() + 1000;
    } catch (err) {
      console.warn('[SpotifyConnect] volume failed:', err);
    }
  }, 120);
}

// The volume was changed in rooPlayer or on the device.
function followSpotifyVolume(pct) {
  if (!_spotifyVolumePassthrough || !_spotifyConnectStreaming) return;
  if (pct !== _spotifyControls.volume) sendSpotifyPhoneVolume(pct);
  applySpotifyGain();
}

// The phone reported its volume.
function applySpotifyPhoneVolume(pct) {
  if (pct === _spotifyControls.volume) return;
  if (!_spotifyVolumePassthrough || !_spotifyConnectStreaming) {
    _spotifyControls.volume = pct;
    return;
  }
  if (Date.now() < _spotifyVolumeSyncUntil) return;
  _spotifyControls.volume = pct;
  applySpotifyGain();
  if (getSpotifyDeviceVolumeCap()) {
    lastUserVolumeWriteMs = Date.now();
    sendDlnaVolumeThrottled(state.activeDlnaDevice.id, 'dlna', pct);
  }
  applySyncedVolumeFromDevice(pct, true);
  if (typeof updateSignalPathUI === 'function') updateSignalPathUI();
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
    bitsPerSample: np.sourceBitDepth || null,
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
  updateShuffleUI();
  updateRepeatUI();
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
  setSpotifyBarTransportDisabled(!getSpotifyPlayerOptions());
  updateShuffleUI();
  updateRepeatUI();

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
  // Until the output is ready nothing of the song would be heard, so it waits
  const startMs = np.positionMs < 3000 ? 0 : Math.round(np.positionMs);
  const paused = window.electronAPI.spotifyConnectCtl('pause').then(() => true, () => false);
  try {
    await yieldExternalSources('spotify');
    _spotifyQualityTier = np.qualityTier;
    _spotifyDeclipAllowed = false; // until the capture rate is known
    const dspCfg = buildAudioCaptureDspConfig(48000, true);
    const st = await window.electronAPI.spotifyConnectBeginStream(dspCfg);
    if (!_spotifyConnectListening) {
      if (window.electronAPI && typeof window.electronAPI.spotifyConnectEndStream === 'function') {
        await window.electronAPI.spotifyConnectEndStream(true).catch(() => {});
      }
      return;
    }
    _spotifyConnectStreaming = true;
    refreshSpotifyOutputs()
      .then(() => { const issue = getSpotifyOutputIssue(); if (issue) showToast(issue); })
      .catch(() => {});
    _spotifyConnectNowPlaying = np;
    _spotifySongUri = np.uri;
    _spotifyConnectDlnaMetaKey = '';
    if (st && st.captureStatus) {
      _audioCaptureLastStatus = st.captureStatus;
      if (!_spotifyOutput.id && st.captureStatus.inputRate !== 44100) {
        showToast('系統輸出無法改為 44.1 kHz，Windows 會先轉換取樣率');
      }
      await startAudioCapturePlayback(st.captureStatus, { skipYield: true });
    }
    if (await paused) {
      await window.electronAPI.spotifyConnectResumeWhenReady(startMs, isActiveZoneDlnaTarget() && !isActiveZoneSlim() ? SPOTIFY_DLNA_LEAD_MS : null);
      np = { ...(_spotifyConnectNowPlaying || np), isPlaying: true };
      if (np.uri === _spotifySongUri) np.positionMs = startMs;
      if (_spotifyConnectStreaming) _spotifyConnectNowPlaying = np;
    }
    if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
    updateSpotifyConnectStatusUI(_audioCaptureLastStatus);
    updateSpotifyFloatingWidget(np);
    syncSpotifyDeclip();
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
  // Another song may have been chosen meanwhile
  await pushSpotifyMetadataToDlna(_audioCaptureLastStatus, _spotifyConnectNowPlaying);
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
  if (wasStreaming) state.isPlaying = false;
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
  updateSpotifyControls(npRaw);
  if (!_spotifyConnectStreaming) {
    if (parsed && parsed.title && parsed.isPlaying) {
      await startSpotifyConnectStreaming(parsed);
    }
  } else {
    if (!npRaw) {
      await stopSpotifyConnectStreaming(false, true);
      return;
    }
    // Just after a skip the new song can be without a title for a moment
    if (!parsed) return;
    _spotifyConnectNowPlaying = parsed;
    _spotifySongUri = parsed.uri;
    // The start has yet to connect the player and to resume the song
    if (_spotifyConnectStreamBusy) return;
    syncSpotifyDeclip();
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
        await setSpotifyConnectEnabled(false, false, true, { persistPref: false, keepWanted: true });
        handleSpotifyConnectFailure(st && st.lastError, st && st.errorKind);
        return;
      }
      if (st.outputReturned && !_spotifyConnectStreaming && !_spotifyConnectStreamBusy) {
        await restartSpotifyConnect();
        await refreshSpotifyOutputs();
        return;
      }
      if (Date.now() - _spotifyStartedAt > 120000) _spotifyRestartCount = 0;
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
      const askedAt = Date.now();
      const npRaw = await window.electronAPI.spotifyConnectNowPlaying();
      // An event that came meanwhile is newer than this answer
      if (_spotifyConnectLastPushAt >= askedAt) return;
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

// Details that arrive later must not restart a song the player already has.
function buildSpotifyDlnaMetaKey(np) {
  if (!np) return '';
  if (np.uri) return `${state.activeAudioZone || ''}|${np.uri}`;
  return [
    state.activeAudioZone || '',
    np.title || '',
    np.artist || '',
    np.album || '',
    np.coverUrl || '',
  ].join('|');
}

function isSpotifyDlnaSeamless() {
  try { return localStorage.getItem(SPOTIFY_DLNA_SEAMLESS_KEY) === '1'; } catch (_) { return false; }
}

// Players may stop where the 4 GB that a WAV header can announce end, so renew the stream
// between two songs before that.
function isSpotifyDlnaStreamNearEnd(capStatus) {
  if (Number(capStatus.dsdRate) > 0) return false;
  const bytesPerSec = (Number(capStatus.outputRate) || 48000) * 6;
  return (Date.now() - _spotifyDlnaStreamStartedAt) / 1000 * bytesPerSec > 3.4e9;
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
  const seamless = isSpotifyDlnaSeamless();
  if (seamless && !isSpotifyDlnaStreamNearEnd(capStatus)) return;

  _spotifyConnectDlnaSyncInFlight = true;
  try {
    const sid = Number(capStatus.streamId) || 1;
    const outRate = Number(capStatus.outputRate) || 48000;
    const dsdRate = Number(capStatus.dsdRate) || 0;
    const isDsdOut = dsdRate >= 2822400;
    const lanHost = capStatus.localIp || '127.0.0.1';
    const spSeq = ++_spotifyConnectDlnaSyncSeq;
    const liveUrl = isDsdOut
      ? `http://${lanHost}:39840/capture-rx/live.dsf?sid=${sid}&rate=${dsdRate}&sp=${spSeq}&preroll_ms=1300&song=1&lead_ms=${SPOTIFY_DLNA_LEAD_MS}`
      : `http://${lanHost}:39840/capture-rx/live.wav?sid=${sid}&rate=${outRate}&sp=${spSeq}&preroll_ms=1300&song=1&lead_ms=${SPOTIFY_DLNA_LEAD_MS}`;

    await window.electronAPI.dlnaPlayLiveUrl({
      deviceId: state.activeAudioZone,
      streamUrl: liveUrl,
      title: seamless ? `Spotify Connect · ${_spotifyConnectDeviceName}` : np.title,
      artist: (!seamless && np.artist) || 'Spotify Connect',
      album: (!seamless && np.album) || 'Spotify Connect',
      coverUrl: (!seamless && np.coverUrl) || null,
      sampleRate: isDsdOut ? 352800 : outRate,
      dsdHz: isDsdOut ? dsdRate : null,
    });
    _audioCaptureActiveDlnaDeviceId = state.activeAudioZone;
    _spotifyDlnaStreamStartedAt = Date.now();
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
    const error = _spotifyConnectWanted ? _spotifyConnectError : '';
    statusEl.style.display = error ? 'block' : 'none';
    statusEl.textContent = error;
    return;
  }
  if (!_spotifyConnectStreaming || !capStatus || !capStatus.running) {
    const expiry = getSpotifySoloistExpiryText();
    statusEl.textContent = `監聽中 · ${_spotifyConnectDeviceName}${expiry ? ` · ${expiry}` : ''}`;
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

// Spotify lets each soloist.exe build run for 90 days; say so in the last two weeks.
function getSpotifySoloistExpiryText() {
  const left = _spotifySoloistExpiresAt - Date.now();
  if (!_spotifySoloistExpiresAt || left > 14 * 86400000) return '';
  return `soloist.exe 將於 ${new Date(_spotifySoloistExpiresAt).toLocaleDateString('zh-TW')} 到期，請下載新版`;
}

// Names are all there is to compare: an ASIO driver does not tell which Windows device it belongs to.
function looksLikeSameAudioDevice(a, b) {
  const generic = /^(asio|audio|usb|driver|device|devices|output|digital|speakers?|headphones?|high|definition|optical|spdif|virtual|cable|for|the|and)$/;
  const words = (s) => String(s || '').toLowerCase().split(/[^\p{L}\p{N}]+/u).filter((w) => /[a-z]/.test(w) && w.length > 2 && !generic.test(w));
  const other = new Set(words(b));
  return words(a).some((w) => other.has(w));
}

// Why the chosen output does not work as intended; empty when all is well.
function getSpotifyOutputIssue() {
  if (!_spotifyOutput.id) return '';
  if (_spotifyOutputUnsupported) return '這個版本的 soloist.exe 不能指定輸出裝置，改用系統預設輸出並在播放時靜音';
  const dev = _spotifyOutputs.find((d) => d.id === _spotifyOutput.id);
  if (!dev) return `找不到「${_spotifyOutput.name}」，改用系統預設輸出並在播放時靜音`;
  if (isAsioZone(state.activeAudioZone) && state.activeAsioDevice && looksLikeSameAudioDevice(state.activeAsioDevice.name, dev.name)) {
    return `「${dev.name}」和目前的 ASIO 設備可能是同一台，靜音後可能沒有聲音，請改選其他裝置`;
  }
  // Set by rooPlayer when the device is chosen and when soloist.exe starts
  if (_spotifyConnectListening && dev.sampleRate !== 44100) {
    return `「${dev.name}」目前是 ${dev.sampleRate / 1000} kHz，無法自動改為 44.1 kHz，Windows 會先轉換取樣率`;
  }
  return '';
}

function renderSpotifyOutputs() {
  const select = document.getElementById('spotifyOutputDevice');
  if (!select) return;
  const { id, name } = _spotifyOutput;
  // The system default has its own entry
  const items = _spotifyOutputs.filter((d) => !d.isDefault || d.id === id).map((d) => [d.id, d.name]);
  if (id && !items.some(([itemId]) => itemId === id)) items.push([id, `${name}（未連接）`]);
  select.replaceChildren(select.options[0], ...items.map(([value, label]) => new Option(label, value)));
  select.value = id;
  const issueEl = document.getElementById('spotifyOutputIssue');
  issueEl.textContent = getSpotifyOutputIssue();
  issueEl.style.display = issueEl.textContent ? 'block' : 'none';
}

async function refreshSpotifyOutputs() {
  if (window.rooIsMac) return;
  _spotifyOutputs = (await window.electronAPI.spotifyConnectListOutputs()) || [];
  renderSpotifyOutputs();
}

async function changeSpotifyOutput(id) {
  const dev = _spotifyOutputs.find((d) => d.id === id);
  const previous = _spotifyOutput;
  _spotifyOutput = { id, name: dev ? dev.name : '' };
  try {
    await window.electronAPI.spotifyConnectSetOutput(_spotifyOutput.id, _spotifyOutput.name);
  } catch (err) {
    _spotifyOutput = previous;
    renderSpotifyOutputs();
    showToast(`Spotify 輸出裝置設定失敗：${err?.message || err}`);
    return;
  }
  // The choice also set the rate of the device
  await refreshSpotifyOutputs().catch(renderSpotifyOutputs);
  // soloist.exe takes its output only at startup
  if (_spotifyConnectStreaming || _spotifyConnectStreamBusy) {
    showToast('新的 Spotify 輸出裝置會在下次啟動 Spotify Connect 時套用');
  } else if (_spotifyConnectListening) {
    await restartSpotifyConnect();
  }
}

async function restartSpotifyConnect() {
  await setSpotifyConnectEnabled(false, false, true, { persistPref: false });
  await setSpotifyConnectEnabled(true, false, true, { persistPref: false });
}

function cancelSpotifyRestart() {
  if (_spotifyRestartTimer) clearTimeout(_spotifyRestartTimer);
  _spotifyRestartTimer = null;
}

// The switch stays on. A soloist.exe that quit is started again, a few times at growing intervals;
// an expired build or a wrong setting needs the user.
function handleSpotifyConnectFailure(message, kind) {
  const firstTime = !_spotifyConnectError;
  _spotifyConnectError = message || 'soloist.exe 已停止執行';
  if (firstTime) showToast(`Spotify Connect 無法執行：${_spotifyConnectError}`);
  updateSpotifyConnectStatusUI(null);
  cancelSpotifyRestart();
  const delaySec = [2, 5, 15, 30, 60][_spotifyRestartCount];
  if (kind !== 'exited' || !delaySec || !_spotifyConnectWanted) return;
  _spotifyRestartCount += 1;
  _spotifyRestartTimer = setTimeout(() => {
    _spotifyRestartTimer = null;
    if (_spotifyConnectWanted && !_spotifyConnectListening) {
      setSpotifyConnectEnabled(true, false, true, { persistPref: false, isRestart: true }).catch(() => {});
    }
  }, delaySec * 1000);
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
        _spotifyOutput = { id: cfg.outputDeviceId || '', name: cfg.outputDeviceName || '' };
        refreshSpotifyOutputs().catch(() => {});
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
    if (cb) cb.checked = _spotifyConnectWanted;
    if (lbl) lbl.textContent = _spotifyConnectWanted ? '是' : '否';
    return;
  }

  _spotifyConnectToggleBusy = true;
  cancelSpotifyRestart();
  if (!options.keepWanted) _spotifyConnectWanted = val;
  if (!options.keepWanted && !options.isRestart) {
    _spotifyConnectError = '';
    _spotifyRestartCount = 0;
  }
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
      if (cb) cb.checked = _spotifyConnectWanted;
      if (lbl) lbl.textContent = _spotifyConnectWanted ? '是' : '否';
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
    if (!soloistPath || !apiKey) _spotifyConnectWanted = false;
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
        const deviceVolume = readSpotifyDeviceVolumeCap();
        const initialVolume = deviceVolume ? Math.round(deviceVolume.volume) : 100;
        const st = await window.electronAPI.spotifyConnectStart(soloistPath, apiKey, 'rooPlayer', initialVolume);
        _spotifyConnectListening = true;
        _spotifyConnectError = '';
        _spotifyStartedAt = Date.now();
        _spotifyVolumePassthrough = !!(st && st.volumePassthrough);
        _spotifyOutputUnsupported = !(st && st.audioDeviceOption);
        refreshSpotifyOutputs().catch(() => {});
        _spotifyControls = { shuffle: null, repeat: null, volume: initialVolume };
        _spotifySoloistExpiresAt = Number(st && st.soloistExpiresAtMs) || 0;
        _spotifyConnectStreaming = false;
        _spotifyConnectDeviceName = (st && st.deviceName) || 'rooPlayer';
        _spotifyConnectNowPlaying = null;
        updateSpotifyConnectStatusUI(null);
        startSpotifyConnectPolling();
        if (showFeedback) showToast(`已啟動 Spotify Connect 監聽（裝置名稱：${_spotifyConnectDeviceName}）`);
        const expiry = getSpotifySoloistExpiryText();
        if (expiry && !_spotifyExpiryWarned) {
          _spotifyExpiryWarned = true;
          showToast(expiry);
        }
      } catch (err) {
        console.warn('[SpotifyConnect] start failed:', err);
        _spotifyConnectListening = false;
        _spotifyConnectStreaming = false;
        stopSpotifyConnectPolling();
        hideSpotifyFloatingWidget();
        _audioCaptureLastStatus = null;
        const st = await window.electronAPI.spotifyConnectStop(false).catch(() => null);
        handleSpotifyConnectFailure(String(err?.message || err), st && st.errorKind);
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
    window.electronAPI.onSpotifyConnectControls(updateSpotifyControls);
    window.electronAPI.onSpotifyConnectPosition((ms) => {
      _spotifyWidgetPosMs = Number(ms) || 0;
      _spotifyWidgetPosUpdatedAt = Date.now();
      renderSpotifyWidgetProgress();
    });
  }

  const seamlessCb = document.getElementById('toggleSpotifyDlnaSeamless');
  const seamlessLbl = document.getElementById('toggleSpotifyDlnaSeamlessLabel');
  if (seamlessCb) {
    const showSeamless = () => {
      seamlessCb.checked = isSpotifyDlnaSeamless();
      if (seamlessLbl) seamlessLbl.textContent = seamlessCb.checked ? '是' : '否';
    };
    showSeamless();
    seamlessCb.addEventListener('change', () => {
      try { localStorage.setItem(SPOTIFY_DLNA_SEAMLESS_KEY, seamlessCb.checked ? '1' : '0'); } catch (_) {}
      showSeamless();
    });
  }

  const outputSelect = document.getElementById('spotifyOutputDevice');
  if (outputSelect) outputSelect.addEventListener('change', () => changeSpotifyOutput(outputSelect.value).catch(() => {}));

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
          if (_spotifyConnectWanted && !_spotifyConnectListening) setSpotifyConnectEnabled(true, true).catch(() => {});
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
