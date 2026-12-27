/**
 * rooPlayer Multi-Room Zone Grouping Coordinator (`zone-group.js`)
 * Supports synchronized multi-zone playback for:
 *   1. DLNA + Local (System Output / WASAPI)
 *   2. Multi-DLNA (2+ DLNA / UPnP devices)
 *
 * Includes per-zone sync delay compensation (0..2000 ms, 25 ms step),
 * synchronized Play / Pause / Resume / Seek / Stop fan-out, and Tonal Studio UI.
 */
(function () {
  'use strict';

  const ZONE_GROUP_STORAGE_KEY = 'rooplayer_zone_group_v1';
  const MAX_SYNC_OFFSET_MS = 2000;

  let _groupState = loadZoneGroupState();
  let _draftMemberIds = new Set(_groupState.memberIds);
  let _draftOffsetsMs = Object.assign({}, _groupState.offsetsMs);
  let _groupSyncTimers = [];
  let _groupPlayGen = 0;
  let _groupFollowerAudio = null; // Dedicated audio element for Local follower so it never hijacks DLNA progress/ended events

  function getFollowerAudioEl() {
    if (!_groupFollowerAudio) {
      _groupFollowerAudio = document.createElement('audio');
      _groupFollowerAudio.preload = 'auto';
      _groupFollowerAudio.style.display = 'none';
      document.body.appendChild(_groupFollowerAudio);
    }
    return _groupFollowerAudio;
  }

  function loadZoneGroupState() {
    try {
      const raw = localStorage.getItem(ZONE_GROUP_STORAGE_KEY);
      if (raw) {
        const p = JSON.parse(raw);
        if (p && typeof p === 'object') {
          const members = Array.isArray(p.memberIds) ? p.memberIds.map(String).filter(Boolean) : [];
          const offsets = (p.offsetsMs && typeof p.offsetsMs === 'object') ? p.offsetsMs : {};
          return {
            enabled: Boolean(p.enabled && members.length >= 2),
            memberIds: members,
            offsetsMs: offsets,
          };
        }
      }
    } catch (_) {}
    return { enabled: false, memberIds: [], offsetsMs: {} };
  }

  function saveZoneGroupState() {
    try {
      localStorage.setItem(ZONE_GROUP_STORAGE_KEY, JSON.stringify(_groupState));
    } catch (_) {}
  }

  function clearGroupSyncTimers() {
    while (_groupSyncTimers.length > 0) {
      clearTimeout(_groupSyncTimers.pop());
    }
  }

  function getEligibleGroupZones() {
    const out = [];
    const seen = new Set();
    const isDisabled = (id) => (typeof isAudioDeviceDisabled === 'function' ? isAudioDeviceDisabled(id) : false);
    const isRenderer = (d) => (typeof isAudioRendererDevice === 'function' ? isAudioRendererDevice(d) : true);

    const netList = (typeof state !== 'undefined' && Array.isArray(state.availableDevices))
      ? state.availableDevices.filter(d => d && d.id && !d.isLocal && isRenderer(d) && !isDisabled(d.id))
      : [];

    for (const dev of netList) {
      if (seen.has(dev.id)) continue;
      seen.add(dev.id);
      if (dev.protocol === 'slimproto' || dev.protocol === 'hqplayer') continue; // 尚不支援同步播放
      const isAirPlay = dev.protocol === 'airplay' || String(dev.id).startsWith('airplay:');
      out.push({
        id: dev.id,
        name: dev.name || dev.id,
        kind: isAirPlay ? 'airplay' : 'dlna',
        device: dev,
      });
    }

    if (!isDisabled('local') && !seen.has('local')) {
      seen.add('local');
      out.push({ id: 'local', name: 'System Output', kind: 'local', device: null });
    }

    return out;
  }

  function getActiveGroupMemberIds() {
    if (!_groupState.enabled || !Array.isArray(_groupState.memberIds) || _groupState.memberIds.length < 2) {
      return [];
    }
    const eligible = new Set(getEligibleGroupZones().map(z => z.id));
    const active = _groupState.memberIds.filter(id => eligible.has(id));
    return active.length >= 2 ? active : [];
  }

  function isZoneGroupActive() {
    const members = getActiveGroupMemberIds();
    if (members.length < 2) return false;
    const leaderId = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    return members.includes(leaderId);
  }

  function getGroupFollowers() {
    const members = getActiveGroupMemberIds();
    if (members.length < 2) return [];
    const leaderId = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    if (!members.includes(leaderId)) return [];
    return members.filter(id => id !== leaderId);
  }

  function getZoneOffsetMs(zoneId) {
    const v = Number(_groupState.offsetsMs && _groupState.offsetsMs[zoneId]);
    if (!Number.isFinite(v)) return 0;
    return Math.max(0, Math.min(MAX_SYNC_OFFSET_MS, Math.round(v)));
  }

  function buildMemberDspOptions(zoneId, track) {
    try {
      const allProfiles = (typeof loadAllZoneDspProfiles === 'function') ? loadAllZoneDspProfiles() : {};
      const dev = (typeof state !== 'undefined' && Array.isArray(state.availableDevices))
        ? state.availableDevices.find(d => d && d.id === zoneId)
        : null;
      let zoneDsp = null;
      if (typeof getZoneDspAliasKeys === 'function') {
        for (const k of getZoneDspAliasKeys(zoneId, dev)) {
          if (allProfiles[k]) { zoneDsp = allProfiles[k]; break; }
        }
      }
      if (typeof buildDspOptions === 'function') {
        return buildDspOptions(track, zoneDsp || undefined);
      }
    } catch (_) {}
    return undefined;
  }

  function startFollowerLocalPlayback(track, startSec) {
    if (!track) return;
    const sec = Math.max(0, Math.floor(Number(startSec) || 0));
    try {
      const audio = getFollowerAudioEl();
      let streamUrl = '';
      if (track.filePath && window.electronAPI && typeof window.electronAPI.getMediaUrl === 'function') {
        streamUrl = window.electronAPI.getMediaUrl(track.filePath);
      } else if (track.streamUrl) {
        streamUrl = track.streamUrl;
      } else if (track.filePath) {
        streamUrl = track.filePath;
      }
      if (!streamUrl) return;
      audio.volume = (typeof state !== 'undefined' && Number.isFinite(Number(state.volume)))
        ? Math.max(0, Math.min(1, Number(state.volume)))
        : 1.0;
      if (audio.src !== streamUrl) {
        audio.src = streamUrl;
      }
      const playNow = () => {
        if (sec > 0) {
          try { audio.currentTime = sec; } catch (_) {}
        }
        audio.play().catch((err) => {
          console.warn('[ZoneGroup] Local follower audio.play failed:', err);
        });
      };
      if (sec > 0 && audio.readyState < 1) {
        audio.addEventListener('loadedmetadata', playNow, { once: true });
        audio.load();
      } else {
        playNow();
      }
    } catch (e) {
      console.warn('[ZoneGroup] Local follower start failed:', e);
    }
  }

  function stopFollowerLocalPlayback() {
    try {
      if (_groupFollowerAudio) {
        _groupFollowerAudio.pause();
        _groupFollowerAudio.removeAttribute('src');
        _groupFollowerAudio.load();
      }
    } catch (_) {}
  }

  function pauseFollowerLocalPlayback() {
    try {
      if (_groupFollowerAudio) _groupFollowerAudio.pause();
    } catch (_) {}
  }

  function resumeFollowerLocalPlayback() {
    try {
      if (_groupFollowerAudio && _groupFollowerAudio.src) {
        _groupFollowerAudio.play().catch(() => {});
      }
    } catch (_) {}
  }

  // ---- Public Synchronized Hooks (called by app.js) ----

  function zoneGroupOnPlay(track, startSec = 0) {
    clearGroupSyncTimers();
    const followers = getGroupFollowers();
    if (!followers.length || !track) return;

    const gen = ++_groupPlayGen;
    const leaderId = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    const leaderOffset = getZoneOffsetMs(leaderId);
    const enriched = (typeof getEnrichedTrack === 'function') ? getEnrichedTrack(track) : track;
    const sec = Math.max(0, Math.floor(Number(startSec) || 0));

    for (const memberId of followers) {
      const memberOffset = getZoneOffsetMs(memberId);
      const delayMs = Math.max(0, memberOffset - leaderOffset);

      const fire = () => {
        if (gen !== _groupPlayGen) return;
        if (memberId === 'local') {
          startFollowerLocalPlayback(enriched, sec);
        } else if (window.electronAPI && typeof window.electronAPI.playDlnaTrack === 'function') {
          const dspOpts = buildMemberDspOptions(memberId, enriched);
          window.electronAPI.playDlnaTrack(memberId, enriched, sec, dspOpts).catch((err) => {
            console.warn(`[ZoneGroup] DLNA follower ${memberId} play failed:`, err);
          });
        }
      };

      if (delayMs > 0) {
        _groupSyncTimers.push(setTimeout(fire, delayMs));
      } else {
        fire();
      }
    }
  }

  function zoneGroupOnPause() {
    clearGroupSyncTimers();
    const followers = getGroupFollowers();
    for (const memberId of followers) {
      if (memberId === 'local') {
        pauseFollowerLocalPlayback();
      } else if (window.electronAPI && typeof window.electronAPI.pauseDlna === 'function') {
        window.electronAPI.pauseDlna(memberId).catch(() => {});
      }
    }
  }

  function zoneGroupOnResume(currentTrack = null, currentSec = 0) {
    const followers = getGroupFollowers();
    for (const memberId of followers) {
      if (memberId === 'local') {
        resumeFollowerLocalPlayback();
      } else if (window.electronAPI && typeof window.electronAPI.resumeDlna === 'function') {
        window.electronAPI.resumeDlna(memberId).catch(() => {
          if (currentTrack && window.electronAPI.playDlnaTrack) {
            const enriched = (typeof getEnrichedTrack === 'function') ? getEnrichedTrack(currentTrack) : currentTrack;
            window.electronAPI.playDlnaTrack(memberId, enriched, Math.floor(currentSec || 0), buildMemberDspOptions(memberId, enriched)).catch(() => {});
          }
        });
      }
    }
  }

  function zoneGroupOnSeek(targetSec, track = null) {
    const followers = getGroupFollowers();
    if (!followers.length) return;
    const sec = Math.max(0, Math.floor(Number(targetSec) || 0));
    for (const memberId of followers) {
      if (memberId === 'local') {
        if (_groupFollowerAudio && _groupFollowerAudio.src) {
          try { _groupFollowerAudio.currentTime = sec; } catch (_) {}
        } else if (track) {
          startFollowerLocalPlayback(track, sec);
        }
      } else if (window.electronAPI && typeof window.electronAPI.seekDlna === 'function') {
        window.electronAPI.seekDlna(memberId, sec).catch(() => {});
      }
    }
  }

  function zoneGroupOnStop() {
    clearGroupSyncTimers();
    _groupPlayGen++;
    const followers = getGroupFollowers();
    for (const memberId of followers) {
      if (memberId === 'local') {
        stopFollowerLocalPlayback();
      } else if (window.electronAPI && typeof window.electronAPI.stopDlna === 'function') {
        window.electronAPI.stopDlna(memberId).catch(() => {});
      }
    }
  }

  function zoneGroupOnVolumeChange(volPercent) {
    const followers = getGroupFollowers();
    if (!followers.length) return;
    const v = Math.max(0, Math.min(100, Math.round(Number(volPercent) || 0)));
    for (const memberId of followers) {
      if (memberId === 'local') {
        if (_groupFollowerAudio) {
          _groupFollowerAudio.volume = v / 100;
        }
      } else if (window.electronAPI && typeof window.electronAPI.setDlnaVolume === 'function') {
        window.electronAPI.setDlnaVolume(memberId, v).catch(() => {});
      }
    }
  }

  // ---- UI Rendering & Interaction ----

  function updateZoneGroupBadgesUI() {
    const members = getActiveGroupMemberIds();
    const active = members.length >= 2;
    const btn = document.getElementById('btnToggleZoneGroup');
    const lbl = document.getElementById('btnToggleZoneGroupLabel');
    const badge = document.getElementById('roonZoneGroupCountBadge');

    if (btn) btn.classList.toggle('is-group-active', active);
    if (lbl) lbl.textContent = active ? `群組 (${members.length})` : '群組';
    if (badge) {
      badge.textContent = active ? `已群組 · ${members.length} 台` : '未群組';
      badge.classList.toggle('is-active', active);
    }

    // Highlight grouped zone cards in the Zone Picker list
    document.querySelectorAll('#roonZoneList .roon-zone-card').forEach(card => {
      const zid = card.getAttribute('data-device-id');
      card.classList.toggle('in-zone-group', active && members.includes(zid));
    });

    // If the group drawer is currently open and device list changed, refresh its rows cleanly
    const drawer = document.getElementById('roonZoneGroupDrawer');
    if (drawer && drawer.style.display !== 'none' && !drawer._rendering) {
      const renderedIds = Array.from(drawer.querySelectorAll('.roon-group-checkbox')).map(el => el.getAttribute('data-group-zone-id'));
      const currentIds = getEligibleGroupZones().map(z => z.id);
      if (renderedIds.length !== currentIds.length || renderedIds.some((id, idx) => id !== currentIds[idx])) {
        renderZoneGroupDrawer();
      }
    }
  }

  function syncDraftFromDrawerDom() {
    const listEl = document.getElementById('roonZoneGroupList');
    const applyBtn = document.getElementById('btnApplyZoneGroup');
    if (!listEl) return;
    const nextSet = new Set();
    listEl.querySelectorAll('.roon-group-checkbox:checked').forEach(cb => {
      const zid = cb.getAttribute('data-group-zone-id');
      if (zid) nextSet.add(zid);
    });
    _draftMemberIds = nextSet;
    if (applyBtn) applyBtn.disabled = _draftMemberIds.size < 2;
  }

  function renderZoneGroupDrawer() {
    const drawer = document.getElementById('roonZoneGroupDrawer');
    const listEl = document.getElementById('roonZoneGroupList');
    const applyBtn = document.getElementById('btnApplyZoneGroup');
    const dissolveBtn = document.getElementById('btnDissolveZoneGroup');
    if (!listEl) return;

    if (drawer) drawer._rendering = true;
    const zones = getEligibleGroupZones();
    const eligibleSet = new Set(zones.map(z => z.id));
    // Prune any stale/ineligible IDs from draft set so count matches visible checkboxes
    _draftMemberIds = new Set(Array.from(_draftMemberIds).filter(id => eligibleSet.has(id)));
    listEl.innerHTML = '';

    for (const z of zones) {
      const checked = _draftMemberIds.has(z.id);
      const offsetVal = Math.max(0, Math.min(MAX_SYNC_OFFSET_MS, Math.round(Number(_draftOffsetsMs[z.id]) || 0)));
      const pct = (offsetVal / MAX_SYNC_OFFSET_MS) * 100;

      const row = document.createElement('div');
      row.className = `roon-group-member-row ${checked ? 'is-checked' : ''}`;
      row.innerHTML = `
        <label class="roon-group-member-top">
          <span class="roon-group-member-left">
            <input type="checkbox" class="roon-group-checkbox" data-group-zone-id="${escapeXml(z.id)}" ${checked ? 'checked' : ''}>
            <span class="roon-group-member-name">${escapeXml(z.name)}</span>
          </span>
          <span class="roon-group-member-tag">${z.kind === 'local' ? '本機' : (z.kind === 'airplay' ? 'AirPlay' : 'DLNA')}</span>
        </label>
        <div class="roon-group-offset-row" style="display: ${checked ? 'flex' : 'none'};">
          <span class="roon-group-offset-lbl">延遲補償</span>
          <input type="range" class="roon-group-offset-slider" data-offset-zone-id="${escapeXml(z.id)}" min="0" max="${MAX_SYNC_OFFSET_MS}" step="25" value="${offsetVal}" style="--offset-pct: ${pct.toFixed(1)}%;">
          <span class="roon-group-offset-val">+${offsetVal} ms</span>
        </div>
      `;

      const cb = row.querySelector('.roon-group-checkbox');
      const offsetRow = row.querySelector('.roon-group-offset-row');
      const slider = row.querySelector('.roon-group-offset-slider');
      const valSpan = row.querySelector('.roon-group-offset-val');

      cb.addEventListener('change', () => {
        row.classList.toggle('is-checked', cb.checked);
        offsetRow.style.display = cb.checked ? 'flex' : 'none';
        syncDraftFromDrawerDom();
      });

      slider.addEventListener('input', () => {
        const ms = Math.max(0, Math.min(MAX_SYNC_OFFSET_MS, parseInt(slider.value, 10) || 0));
        _draftOffsetsMs[z.id] = ms;
        slider.style.setProperty('--offset-pct', `${((ms / MAX_SYNC_OFFSET_MS) * 100).toFixed(1)}%`);
        valSpan.textContent = `+${ms} ms`;
      });

      listEl.appendChild(row);
    }

    syncDraftFromDrawerDom();
    if (dissolveBtn) dissolveBtn.disabled = !_groupState.enabled;
    if (drawer) drawer._rendering = false;
    updateZoneGroupBadgesUI();
    syncBottomZoneIndicator();
  }

  function applyZoneGroupFromDraft() {
    syncDraftFromDrawerDom();
    const members = Array.from(_draftMemberIds);
    if (members.length < 2) {
      if (typeof showToast === 'function') showToast('請至少勾選 2 台設備建立群組');
      return;
    }

    // Stop any previously grouped followers that were removed
    const prevFollowers = getGroupFollowers();
    for (const oldId of prevFollowers) {
      if (!members.includes(oldId)) {
        if (oldId === 'local') stopFollowerLocalPlayback();
        else if (window.electronAPI && window.electronAPI.stopDlna) window.electronAPI.stopDlna(oldId).catch(() => {});
      }
    }

    _groupState = {
      enabled: true,
      memberIds: members,
      offsetsMs: Object.assign({}, _draftOffsetsMs),
    };
    saveZoneGroupState();

    // Ensure active zone is part of the group (prefer a DLNA leader if present so DLNA drives progress cleanly)
    const curActive = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    if (!members.includes(curActive) && typeof switchAudioZone === 'function') {
      const preferredLeaderId = members.find(id => id !== 'local') || members[0];
      if (preferredLeaderId === 'local') {
        switchAudioZone('local');
      } else {
        const dev = (state.availableDevices || []).find(d => d && d.id === preferredLeaderId);
        if (dev) switchAudioZone(dev);
      }
    }

    updateZoneGroupBadgesUI();
    syncBottomZoneIndicator();
    if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
    const drawer = document.getElementById('roonZoneGroupDrawer');
    if (drawer) drawer.style.display = 'none';

    // If currently playing, immediately sync followers to current track & timestamp
    if (typeof state !== 'undefined' && state.isPlaying && !isNonQueueSourceActive() && state.queue && state.currentTrackIndex >= 0) {
      const trk = state.queue[state.currentTrackIndex];
      const curSec = (typeof getCurrentPlaybackTime === 'function') ? getCurrentPlaybackTime() : 0;
      if (trk) zoneGroupOnPlay(trk, curSec);
    }

    if (typeof showToast === 'function') {
      showToast(`🔗 已啟用多區同步群組（${members.length} 台設備）`);
    }
  }

  function dissolveZoneGroup() {
    zoneGroupOnStop();
    _groupState = { enabled: false, memberIds: [], offsetsMs: Object.assign({}, _groupState.offsetsMs) };
    _draftMemberIds.clear();
    saveZoneGroupState();
    updateZoneGroupBadgesUI();
    syncBottomZoneIndicator();
    if (typeof renderAudioDevicesList === 'function') renderAudioDevicesList();
    const drawer = document.getElementById('roonZoneGroupDrawer');
    if (drawer) drawer.style.display = 'none';
    if (typeof showToast === 'function') showToast('已解除多區群組');
  }

  function getActiveGroupSummary() {
    const members = getActiveGroupMemberIds();
    if (members.length < 2) return null;
    const curActive = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    if (!members.includes(curActive)) return null;

    const eligible = getEligibleGroupZones();
    const byId = new Map(eligible.map(z => [z.id, z]));
    const memberObjs = members.map(id => byId.get(id)).filter(Boolean);
    if (memberObjs.length < 2) return null;

    const names = memberObjs.map(m => m.name);
    const displayName = names.join(' + ');
    const iconSvg = `<svg class="roo-bottom-svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="8" height="16" rx="1"/><rect x="14" y="4" width="8" height="16" rx="1"/><line x1="10" y1="12" x2="14" y2="12"/></svg>`;
    return {
      active: true,
      count: memberObjs.length,
      names,
      displayName,
      iconSvg,
    };
  }

  function syncBottomZoneIndicator() {
    if (typeof updateBottomZoneIcon !== 'function') return;
    if (typeof state === 'undefined') return;
    const target = state.activeAudioZone === 'local'
      ? 'local'
      : (state.activeDlnaDevice || state.activeAsioDevice || 'local');
    updateBottomZoneIcon(target);
  }

  function initZoneGroupUI() {
    const toggleBtn = document.getElementById('btnToggleZoneGroup');
    const drawer = document.getElementById('roonZoneGroupDrawer');
    const applyBtn = document.getElementById('btnApplyZoneGroup');
    const dissolveBtn = document.getElementById('btnDissolveZoneGroup');

    if (toggleBtn && drawer) {
      toggleBtn.addEventListener('click', (e) => {
        e.stopPropagation();
        const opening = drawer.style.display === 'none' || !drawer.style.display;
        const ipDrawer = document.getElementById('roonDirectIpDrawer');
        if (opening && ipDrawer) ipDrawer.style.display = 'none';
        if (opening) {
          _draftMemberIds = new Set(_groupState.enabled ? _groupState.memberIds : [(typeof state !== 'undefined' && state.activeAudioZone) || 'local']);
          _draftOffsetsMs = Object.assign({}, _groupState.offsetsMs);
          renderZoneGroupDrawer();
          drawer.style.display = 'flex';
        } else {
          drawer.style.display = 'none';
        }
      });
    }

    if (drawer) {
      drawer.addEventListener('click', (e) => e.stopPropagation());
    }
    if (applyBtn) applyBtn.addEventListener('click', (e) => { e.stopPropagation(); applyZoneGroupFromDraft(); });
    if (dissolveBtn) dissolveBtn.addEventListener('click', (e) => { e.stopPropagation(); dissolveZoneGroup(); });

    updateZoneGroupBadgesUI();
    syncBottomZoneIndicator();
  }

  function getGroupLeaderId(members) {
    if (!Array.isArray(members) || members.length === 0) return 'local';
    const curActive = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    if (members.includes(curActive)) return curActive;
    return members.find(id => id !== 'local') || members[0];
  }

  function buildGroupedZoneCardElement() {
    const members = getActiveGroupMemberIds();
    if (members.length < 2) return null;

    const eligible = getEligibleGroupZones();
    const byId = new Map(eligible.map(z => [z.id, z]));
    const memberObjs = members.map(id => byId.get(id)).filter(Boolean);
    if (memberObjs.length < 2) return null;

    const leaderId = getGroupLeaderId(members);
    const curActive = (typeof state !== 'undefined' && state.activeAudioZone) ? state.activeAudioZone : 'local';
    const isActive = members.includes(curActive);
    const info = (typeof getZoneLiveInfo === 'function') ? getZoneLiveInfo(leaderId) : { track: null, isPlaying: false };
    const hasTrack = !!(info && info.track);

    const card = document.createElement('div');
    card.className = `roon-zone-card is-group-card ${isActive ? 'active' : ''} ${info && info.isPlaying ? 'is-playing' : ''}`;
    card.setAttribute('data-device-id', '__zone_group__');

    const groupSvg = `<svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="8" height="16" rx="1"/><rect x="14" y="4" width="8" height="16" rx="1"/><line x1="10" y1="12" x2="14" y2="12"/></svg>`;
    const prevSvg = `<svg viewBox="0 0 24 24" width="12" height="12" fill="currentColor"><rect x="4" y="5" width="2.4" height="14" rx="1"/><polygon points="20 5 9 12 20 19 20 5"/></svg>`;
    const playSvg = `<svg viewBox="0 0 24 24" width="12" height="12" fill="currentColor" style="margin-left:1px;"><polygon points="6 4 20 12 6 20 6 4"/></svg>`;
    const pauseSvg = `<svg viewBox="0 0 24 24" width="12" height="12" fill="currentColor"><rect x="6" y="4" width="4" height="16" rx="1"/><rect x="14" y="4" width="4" height="16" rx="1"/></svg>`;
    const nextSvg = `<svg viewBox="0 0 24 24" width="12" height="12" fill="currentColor"><polygon points="4 5 15 12 4 19 4 5"/><rect x="17.6" y="5" width="2.4" height="14" rx="1"/></svg>`;

    let miniCoverSrc = 'icon.png';
    let miniFallbackSrc = 'icon.png';
    if (hasTrack) {
      const foundAlb = typeof findAlbumForTrack === 'function' ? findAlbumForTrack(info.track) : null;
      miniFallbackSrc = typeof createSvgCover === 'function'
        ? createSvgCover(info.track.album, info.track.artist, '#27272a', '#09090b')
        : 'icon.png';
      const rawCov = info.track.cover || (foundAlb ? foundAlb.cover : null);
      miniCoverSrc = (typeof formatCoverSrc === 'function' ? formatCoverSrc(rawCov) : rawCov) || miniFallbackSrc;
    }

    const chipsHtml = memberObjs.map(m => {
      const tag = m.kind === 'local' ? '本機' : (m.kind === 'airplay' ? 'AirPlay' : 'DLNA');
      const offsetMs = getZoneOffsetMs(m.id);
      const offsetStr = offsetMs > 0 ? ` +${offsetMs}ms` : '';
      return `<span class="roon-group-card-chip" title="${escapeXml(m.name)} (${tag}${offsetStr})"><span class="roon-group-card-chip-name">${escapeXml(m.name)}</span><span class="roon-group-card-chip-tag">${tag}</span></span>`;
    }).join('');

    const disabledAttr = hasTrack ? '' : 'disabled';

    card.innerHTML = `
      <div class="roon-zone-card-main">
        <span class="roon-zone-icon">${groupSvg}</span>
        <div class="roon-zone-meta">
          <div class="roon-zone-title-line">
            <span class="roon-zone-name">群組</span>
            <div class="roon-zone-badges">
              <span class="roon-zone-dsp-pill">${memberObjs.length} 台同步</span>
            </div>
          </div>
          <div class="roon-group-card-chips">${chipsHtml}</div>
          <div class="roon-zone-bottom-line">
            ${hasTrack ? `
              <div class="roon-zone-track-line">
                <img class="roon-zone-mini-cover" src="${escapeXml(miniCoverSrc)}" alt="">
                <span class="roon-zone-now-playing">${info.isPlaying ? '▶ ' : '⏸ '}${escapeXml(info.track.title || info.track.album || '')}</span>
              </div>
            ` : `<div class="roon-zone-idle-label">待命中</div>`}
            <div class="roon-zone-transport">
              <button type="button" class="roon-zone-inline-nav roon-zone-inline-prev" ${disabledAttr} title="群組上一首" aria-label="群組上一首">${prevSvg}</button>
              <button type="button" class="roon-zone-inline-play ${info && info.isPlaying ? 'playing' : ''}" ${disabledAttr} title="${info && info.isPlaying ? '暫停群組' : '繼續播放群組'}" aria-label="${info && info.isPlaying ? '暫停群組' : '繼續播放群組'}">${info && info.isPlaying ? pauseSvg : playSvg}</button>
              <button type="button" class="roon-zone-inline-nav roon-zone-inline-next" ${disabledAttr} title="群組下一首" aria-label="群組下一首">${nextSvg}</button>
            </div>
          </div>
        </div>
      </div>
    `;

    const miniImg = card.querySelector('.roon-zone-mini-cover');
    if (miniImg) {
      miniImg.onerror = () => {
        miniImg.onerror = null;
        miniImg.src = miniFallbackSrc;
      };
    }

    card.querySelector('.roon-zone-card-main').addEventListener('click', () => {
      if (typeof switchAudioZone === 'function') {
        if (leaderId === 'local') {
          switchAudioZone('local');
        } else {
          const dev = (state.availableDevices || []).find(d => d && d.id === leaderId);
          if (dev) switchAudioZone(dev);
        }
      }
    });

    const transportWrap = card.querySelector('.roon-zone-transport');
    if (transportWrap) transportWrap.addEventListener('click', (e) => e.stopPropagation());

    const prevBtn = card.querySelector('.roon-zone-inline-prev');
    if (prevBtn) prevBtn.addEventListener('click', (e) => { e.stopPropagation(); if (typeof stepZoneInlineTrack === 'function') stepZoneInlineTrack(leaderId, -1); });

    const playBtn = card.querySelector('.roon-zone-inline-play');
    if (playBtn) playBtn.addEventListener('click', (e) => { e.stopPropagation(); if (typeof toggleZoneInlinePlayPause === 'function') toggleZoneInlinePlayPause(leaderId); });

    const nextBtn = card.querySelector('.roon-zone-inline-next');
    if (nextBtn) nextBtn.addEventListener('click', (e) => { e.stopPropagation(); if (typeof stepZoneInlineTrack === 'function') stepZoneInlineTrack(leaderId, 1); });

    return card;
  }

  window.RooZoneGroup = {
    isActive: isZoneGroupActive,
    getMembers: getActiveGroupMemberIds,
    getActiveSummary: getActiveGroupSummary,
    buildGroupCard: buildGroupedZoneCardElement,
    onPlay: zoneGroupOnPlay,
    onPause: zoneGroupOnPause,
    onResume: zoneGroupOnResume,
    onSeek: zoneGroupOnSeek,
    onStop: zoneGroupOnStop,
    onVolume: zoneGroupOnVolumeChange,
    refreshUI: updateZoneGroupBadgesUI,
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initZoneGroupUI);
  } else {
    initZoneGroupUI();
  }
})();
