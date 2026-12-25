// 找出專輯演出者在 TIDAL 上是哪一位。
// 同名的人很多，只有名字相同不算數：要有專輯或歌曲對得上，或是名字夠特別而且 TIDAL 只有一位。
// 沒有把握時傳回 null，寧可不列出，也不列出別人的作品。
(function () {
  'use strict';

  const MAX_SAME_NAME = 3;
  const TRACK_LOOKUPS = 3;
  const CJK = /[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af]/;
  const CJK_ALL = /[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af]/g;
  const BRACKETS = /\([^)]*\)|\[[^\]]*\]|（[^）]*）|【[^】]*】|「[^」]*」|《[^》]*》/g;
  // 只說明版本、格式或「精選」的字眼，不能證明是同一張專輯
  const FILLER = /\b(?:the|very|best|of|greatest|hits?|essentials?|ultimate|complete|collections?|anthology|selections?|albums?|live|unknown|remaster(?:ed)?|deluxe|expanded|anniversary|edition|version|bonus|hi-?res|sacd|hqcd|xrcd\d*|k2hd|shm|mqa(?:cd)?|dsd\d*|flac|(?:cd|disc|disk|vol|volume|no)\.?\s*\d*|\d+\s*bits?)\b|精選輯?|精选辑?|專輯|专辑|全集|合輯|合辑|選輯|选辑|演唱會|演唱会/g;

  const fold = (s) => {
    const matcher = typeof window !== 'undefined' && window.RooCreditsMatcher;
    return matcher ? matcher.foldTraditionalToSimplified(String(s || '')) : String(s || '');
  };

  const cjkCount = (s) => (String(s).match(CJK_ALL) || []).length;
  const plain = (s) => fold(String(s || '').normalize('NFKC')).toLowerCase();

  // 去掉大小寫、重音、標點與繁簡差異
  function nameKey(name) {
    return plain(name)
      .replace(/ß/g, 'ss')
      .replace(/ø/g, 'o')
      .replace(/^the\s+/, '')
      .normalize('NFD').replace(/[\u0300-\u036f]/g, '').normalize('NFC')
      .replace(/[^\p{L}\p{N}]+/gu, '');
  }

  // 「Skye 歌手」「孫燕姿 (Yanzi Sun)」拆成各種寫法
  function spellings(name) {
    const raw = String(name || '').trim();
    const bare = raw.replace(BRACKETS, ' ').trim();
    const inside = (raw.match(/[(（[【]([^)）\]】]+)[)）\]】]/g) || []).map(m => m.slice(1, -1));
    const out = [raw, bare, ...inside];
    if (CJK.test(bare) && /[a-z]/i.test(bare)) {
      out.push((bare.match(/[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af]+/g) || []).join(' '));
      out.push(bare.replace(CJK_ALL, ' ').replace(/\s+/g, ' ').trim());
    }
    return out.filter(s => nameKey(s));
  }

  function people(artist) {
    const parts = String(artist || '').split(/\s*[,;/、;＆&+]\s*|\s+(?:feat\.?|ft\.?|featuring|with|and)\s+/i).filter(Boolean);
    return parts.length > 1 ? [artist, ...parts] : [artist];
  }

  // 至少兩個字的西文全名，或三個以上的漢字，才不容易和別人同名
  function isTellingName(name) {
    const cjk = cjkCount(name);
    if (cjk) return cjk >= 3;
    return String(name).split(/\s+/).filter(w => (w.match(/[\p{L}\p{N}]/gu) || []).length > 1).length >= 2;
  }

  function titleKeys(title, artistKeys) {
    const clean = (s) => {
      let key = plain(s).replace(FILLER, ' ').normalize('NFD').replace(/[\u0300-\u036f]/g, '').normalize('NFC')
        .replace(/[^\p{L}\p{N}]+/gu, '');
      for (const artist of artistKeys) if (artist.length > 1) key = key.split(artist).join('');
      return /^\d*$/.test(key) ? '' : key;
    };
    const bare = String(title || '').replace(BRACKETS, ' ');
    const full = clean(bare) || clean(title);
    const parts = bare.split(/\s*[/|]\s*|\s+[-–—]\s+/);
    if (CJK.test(bare) && /[a-z]/i.test(bare)) {
      parts.push(bare.replace(CJK_ALL, ' '), (bare.match(CJK_ALL) || []).join(''));
    }
    return { full, parts: parts.map(clean).filter(p => isTellingTitle(p) && !artistKeys.some(a => a.includes(p))) };
  }

  const isTellingTitle = (key) => cjkCount(key) >= 4 || (!cjkCount(key) && key.length >= 8);

  const trackCount = (alb) => Number(alb.numberOfTracks || alb.trackCount || (alb.tracks && alb.tracks.length)) || 0;

  function albumSeconds(alb) {
    if (alb.isTidal || !Array.isArray(alb.tracks)) return Number(alb.duration) || 0;
    return alb.tracks.reduce((sum, t) => sum + (Number(t.duration) || 0), 0);
  }

  const closeCount = (a, b, most) => trackCount(a) > 2 && Math.abs(trackCount(a) - trackCount(b)) <= most;

  // 曲數與總長度都一致
  function sameLength(local, remote) {
    const seconds = albumSeconds(local);
    return trackCount(local) >= 5 && closeCount(local, remote, 0) && seconds > 0
      && Math.abs(seconds - albumSeconds(remote)) <= Math.max(10, seconds * 0.015);
  }

  /**
   * 兩張專輯是否為同一張。trust 是演出者名字的把握程度：
   * telling 是夠特別的同名、common 是容易重複的同名、none 是名字寫法不同（玉置浩二與 Koji Tamaki）。
   */
  function sameAlbum(local, remote, artistKeys, trust) {
    const a = titleKeys(local.title, artistKeys);
    const b = titleKeys(remote.title, artistKeys);
    const sameFull = !!a.full && a.full === b.full;
    const samePart = a.parts.some(p => p === b.full || b.parts.includes(p)) || b.parts.includes(a.full);
    // 「精選」之類的名稱本身不算證據，曲數與長度都相同才算
    if (sameLength(local, remote) && (sameFull || samePart || nameKey(local.title) === nameKey(remote.title))) return true;
    if (sameFull) return isTellingTitle(a.full) || (trust !== 'none' && closeCount(local, remote, 2));
    return samePart && (trust === 'telling' || (trust === 'common' && closeCount(local, remote, 3)));
  }

  function describe(artist, aliasKeys) {
    const own = [];
    people(artist).forEach((person, order) => {
      spellings(person).forEach(s => {
        const key = nameKey(s);
        if (!own.some(o => o.key === key)) own.push({ key, order, telling: isTellingName(s) });
      });
    });
    const aliases = new Set((aliasKeys || []).map(nameKey).filter(Boolean));
    // 傳回 null 表示不是同一個名字
    const match = (name) => {
      const keys = spellings(name).map(s => ({ key: nameKey(s), telling: isTellingName(s) }));
      const hits = own.filter(o => keys.some(k => k.key === o.key));
      if (hits.length) return { order: Math.min(...hits.map(h => h.order)), telling: hits.some(h => h.telling) };
      const alias = keys.find(k => aliases.has(k.key));
      return alias ? { order: 0, telling: alias.telling } : null;
    };
    return { keys: own.map(o => o.key), match, hasCjk: CJK.test(artist) };
  }

  const trustOf = (match) => (match.telling ? 'telling' : 'common');
  const firstName = (artists) => String(artists || '').split(', ')[0];

  // 專輯搜尋結果裡就有這一張：直接知道是哪一位
  function idFromAlbums(album, who, found) {
    const usable = found.filter(a => a && a.artistId);
    const byName = usable.find(a => {
      const match = who.match(firstName(a.artist));
      return match && sameAlbum(album, a, who.keys, trustOf(match));
    });
    if (byName) return byName.artistId;
    const other = usable.find(a => CJK.test(firstName(a.artist)) !== who.hasCjk && sameLength(album, a)
      && sameAlbum(album, a, who.keys, 'none'));
    return other ? other.artistId : null;
  }

  // 同名、同歌名、長度也相同：就是同一個錄音
  function idFromTracks(track, who, found) {
    const key = nameKey(String(track.title).replace(BRACKETS, ' '));
    for (const t of found) {
      if (!t || nameKey(String(t.title).replace(BRACKETS, ' ')) !== key) continue;
      if (Math.abs((Number(t.duration) || 0) - Number(track.duration)) > 3) continue;
      const artist = (t.artists || (t.artist ? [t.artist] : [])).find(a => a && a.id && who.match(a.name));
      if (artist) return artist.id;
    }
    return null;
  }

  function lookupTracks(album, who) {
    return (album.tracks || [])
      .filter(t => t && t.title && Number(t.duration) > 60 && nameKey(String(t.title).replace(BRACKETS, ' ')).length > 1)
      .filter(t => !t.artist || who.match(t.artist))
      .slice(0, TRACK_LOOKUPS);
  }

  /**
   * lookup: { artists(name), discography(id), albums(title, artist), tracks(title, artist) }，都傳回 Promise<陣列>。
   * ownAlbums 是曲庫中同一位演出者的專輯。查詢失敗時會丟出錯誤，呼叫端不可把它記成「查不到」。
   */
  async function find({ album, ownAlbums, aliasKeys, lookup }) {
    const who = describe(album.artist, aliasKeys);
    if (!who.keys.length) return null;
    const own = [album, ...(ownAlbums || []).filter(a => a !== album)];

    const hits = (await lookup.artists(album.artist)).filter(a => a && a.id && a.name);
    const named = hits.map(a => ({ id: a.id, ...who.match(a.name) }))
      .filter(a => a.order !== undefined)
      .sort((a, b) => a.order - b.order)
      .slice(0, MAX_SAME_NAME);
    const candidates = named.slice();
    // TIDAL 常以另一種文字登錄同一人；名字比不出來，只有專輯對得上才採用
    const top = hits[0];
    if (top && CJK.test(top.name) !== who.hasCjk && !named.some(c => c.id === top.id)) {
      candidates.push({ id: top.id });
    }

    let best = null;
    for (const c of candidates) {
      const works = await lookup.discography(c.id);
      const trust = c.order === undefined ? 'none' : trustOf(c);
      const has = (a) => works.some(w => sameAlbum(a, w, who.keys, trust));
      c.works = works.length;
      if (has(album)) return c.id;
      const score = own.filter(has).length;
      if (score > (best ? best.score : 0)) best = { id: c.id, score };
    }
    if (best) return best.id;

    const byAlbum = idFromAlbums(album, who, await lookup.albums(album.title, album.artist));
    if (byAlbum) return byAlbum;
    for (const track of lookupTracks(album, who)) {
      const byTrack = idFromTracks(track, who, await lookup.tracks(track.title, album.artist));
      if (byTrack) return byTrack;
    }

    const possible = named.filter(c => c.works > 0);
    const first = possible.filter(c => c.order === (possible[0] || {}).order);
    return first.length === 1 && first[0].telling ? first[0].id : null;
  }

  const sameName = (a, b) => !!describe(a).match(b);

  /**
   * 搜尋結果中同名那一位的照片，沒有就是空字串，不拿別人的來代替。
   * 同名的有好幾位時，只有其中一位明顯最有名才採用。
   */
  function pictureOf(name, artists) {
    const raw = plain(name).trim();
    const own = new Set(spellings(name).map(nameKey));
    const found = new Map();
    for (const a of artists || []) {
      const picture = a && (a.picture || a.image);
      if (!picture || !(plain(a.name).trim() === raw || spellings(a.name).some(s => own.has(nameKey(s))))) continue;
      found.set(picture, Math.max(found.get(picture) || 0, Number(a.popularity) || 0));
    }
    const [first, second] = [...found].sort((a, b) => b[1] - a[1]);
    if (!first || (second && first[1] - second[1] < 30)) return '';
    return first[0];
  }

  const api = { find, sameName, pictureOf };
  if (typeof window !== 'undefined') window.RooTidalArtist = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = { ...api, describe, sameAlbum, titleKeys };
})();
