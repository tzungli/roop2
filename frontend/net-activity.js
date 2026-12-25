/* 音樂庫標題旁的連線動畫：背景補充資料或上網查詢時顯示。TIDAL 的查詢由 TIDAL 旁的潮汐表示。 */
(function () {
  'use strict';

  const NAMES = {
    albums: '專輯辨識',
    genres: '音樂類型',
    credits: '製作人員',
    artists: '專輯歌手',
    ratings: '專輯評分',
    intro: '介紹',
    portraits: '歌手照片',
    lyrics: '歌詞',
    online: '其他資料',
  };

  let topics = [];
  let albumsLeft = 0;
  let shownText = '';

  function render() {
    const mark = document.getElementById('netActivity');
    if (!mark) return;
    const active = topics.length > 0 && navigator.onLine !== false;
    mark.classList.toggle('is-active', active);
    mark.setAttribute('aria-hidden', active ? 'false' : 'true');
    if (!active) return;
    const names = topics.map((topic) => {
      const name = NAMES[topic] || NAMES.online;
      return topic === 'albums' && albumsLeft > 0 ? `${name}（剩餘 ${albumsLeft} 張）` : name;
    });
    const text = `正在上網查詢：${names.join('、')}`;
    // 英文介面會把 title 換成譯文，所以和上次的原文比較
    if (text === shownText) return;
    shownText = text;
    mark.title = text;
    mark.setAttribute('aria-label', text);
  }

  function init() {
    const api = window.electronAPI || {};
    if (!api.onNetActivity) return;
    let heard = false;
    const show = (next) => {
      topics = Array.isArray(next) ? next : [];
      render();
    };
    api.onNetActivity((next) => {
      heard = true;
      show(next);
    });
    api.getNetActivityNative().then((now) => { if (!heard) show(now); }).catch(() => {});
    api.onIdentifyProgress((progress) => {
      albumsLeft = progress && progress.running ? progress.remaining : 0;
      render();
    });
    window.addEventListener('online', render);
    window.addEventListener('offline', render);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
