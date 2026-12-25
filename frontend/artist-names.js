/*
 * 同一位藝術家的簡體與繁體寫法視為同一位。只在讀取時比對，曲庫存的名稱與檔案標籤不變。
 * 日文名稱不合併：只差日文新字體的不算，只有日文也用的字不同時，歌名裡有假名就不算。
 */
(function (root) {
  'use strict';

  const clean = (name) => String(name || '').trim().toLowerCase();
  const KANA = /[\u3041-\u3096\u30a1-\u30fa]/;
  const HAN = /[\u3400-\u9fff]/;

  let groups = new Map(); // 摺疊後的名稱 -> [{ main, key, names: [{ key, name, tracks, kana }] }]
  let byName = new Map(); // 出現在曲庫的寫法 -> 它所屬的那一組
  let asked = new Map(); // 不在曲庫的寫法 -> 它所屬的那一組，或 null

  /** 前一個字是後一個字的簡體時，傳回它是只有簡體用的字，或繁體、日文也用的字。 */
  function pairKind(simplified, traditional) {
    const kind = RooZhHant.kindOf(simplified);
    if (kind !== 'simplified' && kind !== 'both') return '';
    return RooZhHant.kindOf(traditional) === 'traditional' || RooZhHant.traditionalOf(simplified) === traditional ? kind : '';
  }

  /** 0 是不同的名稱，1 是只差日文也用的字，2 是確定只差簡繁。 */
  function likeness(a, b) {
    if (a === b) return 2;
    if (a.length !== b.length) return 0;
    let sure = false;
    for (let i = 0; i < a.length; i += 1) {
      if (a[i] === b[i]) continue;
      const kind = pairKind(a[i], b[i]) || pairKind(b[i], a[i]);
      if (!kind) return 0;
      if (kind === 'simplified') sure = true;
    }
    return sure ? 2 : 1;
  }

  const isSame = (a, b) => {
    const like = likeness(a.key, b.key);
    return like === 2 || (like === 1 && !a.kana && !b.kana);
  };

  function learn(tracks) {
    const found = new Map();
    const note = (raw, count, kana) => {
      const name = String(raw || '').trim();
      if (!name) return;
      const key = name.toLowerCase();
      let entry = found.get(key);
      if (!entry) found.set(key, entry = { key, name, tracks: 0, kana: false });
      entry.tracks += count;
      if (kana) entry.kana = true;
    };
    for (const t of tracks || []) {
      if (!t) continue;
      const kana = KANA.test(t.title || '') || KANA.test(t.album || '');
      note(t.artist, 1, kana);
      if (t.albumArtist && t.albumArtist !== t.artist) note(t.albumArtist, 0, kana);
    }
    groups = new Map();
    byName = new Map();
    asked = new Map();
    for (const entry of found.values()) {
      if (!HAN.test(entry.key)) continue;
      const folded = RooZhHant.fold(entry.key);
      let list = groups.get(folded);
      if (!list) groups.set(folded, list = []);
      const own = list.find((g) => g.names.some((n) => isSame(n, entry)));
      if (own) own.names.push(entry);
      else list.push({ names: [entry] });
    }
    for (const list of groups.values()) {
      for (const group of list) {
        // 歌曲最多的寫法當代表
        group.names.sort((a, b) => b.tracks - a.tracks || (a.key < b.key ? 1 : -1));
        [{ name: group.main, key: group.key }] = group.names;
        for (const n of group.names) byName.set(n.key, group);
      }
    }
  }

  function groupOf(name) {
    const key = clean(name);
    if (!HAN.test(key)) return null;
    const own = byName.get(key) || asked.get(key);
    if (own !== undefined) return own;
    const entry = { key, kana: false };
    const group = (groups.get(RooZhHant.fold(key)) || []).find((g) => g.names.some((n) => isSame(n, entry))) || null;
    asked.set(key, group);
    return group;
  }

  /** 比對用的代號：簡繁寫法得到同一個。 */
  const key = (name) => {
    const group = groupOf(name);
    return group ? group.key : clean(name);
  };

  /** 代表這位藝術家的寫法，是曲庫裡存的名稱。 */
  const main = (name) => {
    const group = groupOf(name);
    return group && group.key !== clean(name) ? group.main : String(name || '').trim();
  };

  /** 曲庫裡的每一種寫法，代表的寫法在最前面。 */
  const spellings = (name) => {
    const group = groupOf(name);
    return group ? group.names.map((n) => n.name) : [String(name || '').trim()].filter(Boolean);
  };

  function same(a, b) {
    const x = key(a);
    const y = key(b);
    return !!x && (x === y || (HAN.test(x) && likeness(x, y) === 2));
  }

  /** 把藝術家清單裡同一位的項目合成一個，位置是第一次出現的地方。 */
  function mergeEntries(artists) {
    const out = new Map();
    for (const art of artists) {
      const id = key(art.name);
      const own = out.get(id);
      if (!own || !HAN.test(id)) {
        out.set(own ? Symbol(id) : id, { ...art, name: main(art.name) });
        continue;
      }
      own.albums = new Set([...own.albums, ...art.albums]);
      own.tracks = own.tracks.concat(art.tracks);
    }
    return Array.from(out.values());
  }

  root.RooArtists = { learn, key, main, same, spellings, mergeEntries };
})(typeof window !== 'undefined' ? window : globalThis);
