// ============================================================================
// rooPlayer — One-Click UVR MDX-Net Karaoke Mode (DirectML GPU Accelerated)
// First click automatically downloads UVR-MDX-NET-Inst_HQ_3.onnx + DirectML
// runtime DLLs into %APPDATA%/rooPlayer/, separates vocals into a 2 GB LRU
// cache, and seamlessly swaps playback at the exact current timestamp.
// ============================================================================
(function () {
  'use strict';

  let enabled = false;
  let busy = false;
  let activeOrigPath = '';
  let progressLabel = '';
  const memMap = new Map(); // origPath -> instrumental_path
  const prefetched = new Set();

  function invokeTauri(cmd, args) {
    if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function') {
      return window.__TAURI__.core.invoke(cmd, args);
    }
    if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {
      return window.__TAURI_INTERNALS__.invoke(cmd, args);
    }
    return Promise.reject(new Error('tauri_unavailable'));
  }

  function bindProgressListener() {
    const listen = window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen;
    if (typeof listen !== 'function') return;
    listen('karaoke-progress', (ev) => {
      const p = ev && ev.payload ? ev.payload : null;
      if (!p) return;
      const pct = Math.round((p.progress || 0) * 100);
      if (p.stage === 'download') {
        progressLabel = `下載 ${pct}%`;
      } else if (p.stage === 'separate') {
        progressLabel = `消人聲 ${pct}%`;
      } else {
        progressLabel = '';
      }
      updateButton();
    }).catch(() => {});
  }

  function updateButton() {
    const btn = document.getElementById('btnNpKaraoke');
    if (!btn) return;
    const span = btn.querySelector('span');
    btn.setAttribute('aria-pressed', enabled ? 'true' : 'false');
    btn.classList.toggle('active', enabled);
    btn.disabled = busy;
    if (span) {
      span.textContent = busy && progressLabel ? progressLabel : '卡拉OK';
    }
    btn.title = enabled
      ? '關閉卡拉 OK（恢復原曲人聲）'
      : '一鍵卡拉 OK（UVR MDX-Net DirectML AI 消人聲，首次使用將自動下載模型）';
  }

  function toast(msg) {
    if (window.RooKaraokeHost && typeof window.RooKaraokeHost.notify === 'function') {
      window.RooKaraokeHost.notify(msg);
    }
  }

  function prefetchNext(nextOrigPath) {
    if (!enabled || !nextOrigPath || memMap.has(nextOrigPath) || prefetched.has(nextOrigPath)) return;
    if (/^(https?|tidal):/i.test(nextOrigPath)) return;
    prefetched.add(nextOrigPath);
    setTimeout(() => {
      if (!enabled || memMap.has(nextOrigPath)) return;
      invokeTauri('karaoke_separate_track', { filePath: nextOrigPath })
        .then((res) => {
          if (res && res.instrumental_path) memMap.set(nextOrigPath, res.instrumental_path);
        })
        .catch(() => {
          prefetched.delete(nextOrigPath);
        });
    }, 1500);
  }

  async function activateForCurrentTrack(isAutoNext) {
    const host = window.RooKaraokeHost;
    if (!host || typeof host.getCurrentTrack !== 'function') return;
    const cur = host.getCurrentTrack();
    if (!cur || !cur.origPath) {
      if (!isAutoNext) {
        enabled = false;
        updateButton();
        toast('請先播放一首本機音樂');
      }
      return;
    }
    if (/^(https?|tidal):/i.test(cur.origPath)) {
      if (!isAutoNext) {
        enabled = false;
        updateButton();
        toast('卡拉 OK 消人聲目前僅支援本機／NAS 音樂檔');
      }
      return;
    }
    // Already playing instrumental for this exact track
    if (cur.activePath === memMap.get(cur.origPath)) {
      activeOrigPath = cur.origPath;
      prefetchNext(cur.nextOrigPath);
      return;
    }

    const origPath = cur.origPath;
    if (memMap.has(origPath)) {
      activeOrigPath = origPath;
      host.swapTrackFile(memMap.get(origPath), origPath, cur.timeSec);
      if (!isAutoNext) toast('🎤 已切換至卡拉 OK 純伴奏');
      prefetchNext(cur.nextOrigPath);
      return;
    }

    busy = true;
    progressLabel = '準備中…';
    updateButton();
    try {
      const st = await invokeTauri('karaoke_status', {});
      if (st && !st.ready) {
        toast('首次啟用卡拉 OK：正在自動下載 UVR MDX-Net 模型與 DirectML 加速元件…');
      } else if (!isAutoNext) {
        toast('正在以 UVR MDX-Net 消除人聲…');
      }
      const res = await invokeTauri('karaoke_separate_track', { filePath: origPath });
      if (res && res.instrumental_path) {
        memMap.set(origPath, res.instrumental_path);
        const latest = host.getCurrentTrack();
        if (enabled && latest && latest.origPath === origPath) {
          activeOrigPath = origPath;
          host.swapTrackFile(res.instrumental_path, origPath, latest.timeSec);
          if (res.cached) {
            if (!isAutoNext) toast('🎤 已切換至卡拉 OK 純伴奏（快取）');
          } else {
            toast(`🎤 卡拉 OK 伴奏已就緒（${res.provider}，${res.elapsed_s.toFixed(1)}s）`);
          }
          prefetchNext(latest.nextOrigPath);
        }
      }
    } catch (err) {
      if (!isAutoNext) {
        enabled = false;
        toast(`卡拉 OK 消人聲失敗：${String(err)}`);
      }
    } finally {
      busy = false;
      progressLabel = '';
      updateButton();
    }
  }

  function deactivateKaraoke() {
    const host = window.RooKaraokeHost;
    enabled = false;
    activeOrigPath = '';
    updateButton();
    if (!host || typeof host.getCurrentTrack !== 'function') return;
    const cur = host.getCurrentTrack();
    if (cur && cur.origPath && cur.activePath !== cur.origPath) {
      host.swapTrackFile(cur.origPath, null, cur.timeSec);
      toast('已恢復原曲人聲');
    }
  }

  function init() {
    bindProgressListener();
    const btn = document.getElementById('btnNpKaraoke');
    if (btn && !btn._karaokeBound) {
      btn._karaokeBound = true;
      btn.addEventListener('click', () => {
        if (busy) return;
        if (enabled) {
          deactivateKaraoke();
        } else {
          enabled = true;
          updateButton();
          activateForCurrentTrack(false);
        }
      });
    }
    updateButton();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }

  window.RooKaraoke = {
    isEnabled: () => enabled,
    onTrackStarted(origPath, activePath) {
      if (!enabled || busy) return;
      if (!origPath || activePath === memMap.get(origPath)) return;
      // Only auto-separate when a genuinely new track starts
      if (origPath !== activeOrigPath) {
        activateForCurrentTrack(true);
      }
    },
  };
})();
