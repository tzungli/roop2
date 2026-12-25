/* Shows every Chinese text in Traditional Chinese, whatever form it is stored in.
 *
 * Display only: the text on the page is replaced, and the library, the file tags and everything
 * the code passes around keep the original. Code that has to read a name back from the page must
 * use RooZhHant.sourceText(element), never textContent.
 *
 * Japanese stays as it is. 国, 学 and 会 are normal in both languages, so a text is changed when
 *   - it has a character that only Simplified Chinese uses (这, 专, 孙), or
 *   - it has only shared characters, and what belongs to it is Chinese: the album and artist in the
 *     library (learn), otherwise the texts next to it on the page.
 * Characters that are also Traditional in their own right (后, 里, 范, 余) change only inside
 * Simplified text, so names that are already Traditional are never touched.
 */
(function (root) {
  'use strict';

  const DICT = root.ROO_ZH_HANT_DICT;
  if (!DICT) return;

  const pairs = (text) => {
    const map = new Map();
    const list = Array.from(text);
    for (let i = 0; i + 1 < list.length; i += 2) map.set(list[i], list[i + 1]);
    return map;
  };
  const CHARS = pairs(DICT.chars);
  const FOLD = pairs(DICT.fold);
  const STRONG = new Set(DICT.strong);
  const WEAK = new Set(DICT.weak);
  const TRAD = new Set(DICT.trad);
  const MARK = new Set(DICT.mark);

  const PHRASES = new Map();
  const PHRASE_MAX = new Map(); // first character -> longest phrase that starts with it
  function addPhrase(key, value) {
    PHRASES.set(key, value);
    if (key.length > (PHRASE_MAX.get(key[0]) || 0)) PHRASE_MAX.set(key[0], key.length);
  }
  for (const entry of DICT.phrases.split(' ')) {
    const half = entry.length / 2;
    addPhrase(entry.slice(0, half), entry.slice(half));
  }

  const HAN = /[\u3400-\u9fff]/;
  const KANA = /[\u3041-\u3096\u30a1-\u30fa]/;
  // Words that neither Traditional Chinese nor Japanese writes with 后
  const AFTER = /(以|之|然|最|背|今|身|此|往|午|雨|先|前|饭|酒|婚|别|死|日|事|幕)后|后(来|悔|面|会|退|代|记|续|方|果|天|半)/g;
  const safeWords = (text) => text.replace(AFTER, (word) => word.replace('后', '後'));
  const CHINESE_WORDS = /[你妳她它很吧呢啊吗呀哦咱俩]|的[\u3400-\u9fff]/;
  // The place of a file is shown as it is on the disk
  const FILE_PATH = /[A-Za-z]:[\\/]|\\\\[^\\]|^\/[^/]+\//;
  // Surnames that keep their form, or have one of their own
  const SURNAMES = { 范: '范', 余: '余', 于: '于', 游: '游', 郁: '郁', 涂: '涂', 种: '种', 仇: '仇', 钟: '鍾', 后: '后', 里: '里', 征: '征', 丰: '豐', 云: '雲' };

  // What each character says about the language, in a table because whole libraries go through it
  const [KIND_KANA, KIND_NO, KIND_STRONG, KIND_WEAK, KIND_TRAD, KIND_HANGUL, KIND_SHARED] = [1, 2, 3, 4, 5, 6, 7];
  const KIND = new Uint8Array(0x10000);
  for (let code = 0x3041; code < 0xd7b0; code += 1) {
    const ch = String.fromCharCode(code);
    if (ch === 'の') KIND[code] = KIND_NO;
    else if (KANA.test(ch)) KIND[code] = KIND_KANA;
    else if (code >= 0xac00) KIND[code] = KIND_HANGUL;
    else if (STRONG.has(ch)) KIND[code] = KIND_STRONG;
    else if (WEAK.has(ch)) KIND[code] = KIND_WEAK;
    else if (TRAD.has(ch)) KIND[code] = KIND_TRAD;
    else if (CHARS.has(ch)) KIND[code] = KIND_SHARED;
  }

  function evidence(text) {
    const count = [0, 0, 0, 0, 0, 0, 0, 0];
    for (let i = 0; i < text.length; i += 1) count[KIND[text.charCodeAt(i)]] += 1;
    return { kana: count[KIND_KANA], no: count[KIND_NO], strong: count[KIND_STRONG], weak: count[KIND_WEAK], trad: count[KIND_TRAD], hangul: count[KIND_HANGUL], shared: count[KIND_SHARED] };
  }

  // Longest phrase first, then single characters. The length of the text never changes.
  function convertRun(text) {
    let out = '';
    let i = 0;
    while (i < text.length) {
      const longest = Math.min(PHRASE_MAX.get(text[i]) || 0, text.length - i);
      let hit = null;
      for (let n = longest; n > 1 && !hit; n -= 1) hit = PHRASES.get(text.substr(i, n)) || null;
      if (hit) {
        out += hit;
        i += hit.length;
      } else {
        out += CHARS.get(text[i]) || text[i];
        i += 1;
      }
    }
    return out;
  }

  const isOnlySimplified = (ch) => STRONG.has(ch) || WEAK.has(ch);

  // Keeps 后, 里, 范 and the like: for text that is Traditional apart from a few characters.
  function convertFirm(text) {
    text = safeWords(text);
    const full = convertRun(text);
    let out = '';
    for (let i = 0; i < text.length; i += 1) out += isOnlySimplified(text[i]) ? full[i] : text[i];
    return out;
  }

  function convertName(name) {
    const full = convertRun(name);
    const surname = SURNAMES[name[0]];
    return surname && name.length >= 2 && name.length <= 4 ? surname + full.slice(1) : full;
  }

  const RUN = /[\u3041-\u3096\u30a1-\u30fc\u3400-\u9fff]+/g;
  function convertSimplified(text) {
    return text.replace(RUN, (run) => {
      const found = evidence(run);
      if (found.kana > 0 && found.strong === 0) return run; // a Japanese title quoted in Chinese text
      if (found.trad > 0 || Array.from(run).some((ch) => MARK.has(ch))) return convertFirm(run);
      if (run.length === 3 && SURNAMES[run[0]] && !PHRASES.has(run) && !PHRASES.has(run.slice(0, 2))) return convertName(run);
      return convertRun(run);
    });
  }

  // ---- What is known about the texts of the library ----
  const known = new Map(); // text with only shared characters -> 'ja' | 'hans' | 'hant'

  function knownLanguage(text) {
    const whole = known.get(text.trim());
    if (whole) return whole;
    for (const run of text.match(RUN) || []) if (known.has(run)) return known.get(run);
    return '';
  }

  /** Which language a group of texts that belong together is in: 'ja', 'hans', 'hant' or ''. */
  function judge(texts) {
    const tally = { ja: 0, hans: 0, hant: 0 };
    for (const text of texts) addTo(tally, evidence(String(text || '')));
    return verdict(tally);
  }
  function addTo(tally, found) {
    if (found.strong > 0 && found.kana <= found.strong * 2) tally.hans += 1;
    else if (found.kana > 0 || (found.no > 0 && found.trad === 0)) tally.ja += 1;
    else if (found.trad > 0) tally.hant += 1;
  }
  function verdict(tally) {
    const chinese = tally.hans + tally.hant;
    if (tally.ja > 0 && tally.ja >= chinese) return 'ja';
    if (!chinese) return '';
    return tally.hans >= tally.hant ? 'hans' : 'hant';
  }

  /**
   * text    any text
   * context 'ja' | 'hans' | 'hant' when the caller knows it, or a function that finds it out;
   *         it is asked only when the text itself does not tell
   */
  function convert(text, context) {
    if (typeof text !== 'string' || !HAN.test(text)) return text;
    const found = evidence(text);
    if (found.strong + found.weak + found.shared === 0) return text;
    if (FILE_PATH.test(text.trim())) return text;

    if (found.strong > 0) return found.kana > found.strong * 2 && text.length < 200 ? text : convertSimplified(text);
    if (found.kana + found.no + found.hangul > 0) return text;
    // Also a sentence of the player around a title: a title known to be Japanese stays in it
    if (found.trad > 0) return text.replace(RUN, (run) => (known.get(run) === 'ja' ? run : convertFirm(run)));

    let language = typeof context === 'string' ? context : '';
    if (!language) language = knownLanguage(text);
    // 声 may be a Japanese song in the library, and here stand beside a Simplified name
    if (language === 'ja' && typeof context === 'function' && context(text, true) === 'hans') language = 'hans';
    if (!language && CHINESE_WORDS.test(text)) language = found.weak ? 'hans' : 'hant';
    if (!language && typeof context === 'function') language = context(text) || '';
    if (language === 'ja') return text;
    if (language === 'hans') return convertSimplified(text);
    return language === 'hant' && found.weak ? convertFirm(text) : safeWords(text);
  }

  /** Converts texts that belong together, such as the title, artist and tracks of one album. */
  function convertAll(texts) {
    const language = judge(texts);
    return texts.map((text) => convert(text, language));
  }

  const needsContext = (found) => {
    if (found.strong + found.kana + found.no + found.trad + found.hangul > 0) return false;
    return found.weak + found.shared > 0;
  };
  const splitNames = (names) => String(names || '').split(/\s*[;/、，,&＆|]\s*|\s+(?:feat|ft|with|vs)\.?\s+/i).map((s) => s.trim()).filter(Boolean);

  /**
   * Learns from the tracks of the library which of the undecided texts are Japanese, and how
   * the names of its artists are written in Traditional Chinese.
   */
  function learn(tracks) {
    if (!Array.isArray(tracks)) return;
    const albums = new Map();
    const artists = new Map();
    const open = []; // [text, album tally, artist tally]
    const names = new Set();
    const cache = new Map();
    const evidenceOf = (text) => {
      let found = cache.get(text);
      if (!found) cache.set(text, found = evidence(text));
      return found;
    };
    const tallyOf = (map, key) => {
      let tally = map.get(key);
      if (!tally) map.set(key, tally = { ja: 0, hans: 0, hant: 0 });
      return tally;
    };
    for (const track of tracks) {
      if (!track) continue;
      const title = String(track.title || '').trim();
      const album = String(track.album || '').trim();
      const artist = String(track.artist || '').trim();
      const albumArtist = String(track.albumArtist || track.album_artist || artist).trim();
      const albumTally = tallyOf(albums, `${albumArtist}\n${album}`);
      const people = new Set([...splitNames(artist), ...splitNames(albumArtist)]);
      for (const text of new Set([title, album, artist])) {
        if (!text) continue;
        const found = evidenceOf(text);
        addTo(albumTally, found);
        for (const person of people) addTo(tallyOf(artists, person), found);
      }
      for (const person of people) names.add(person);
      const artistTally = tallyOf(artists, splitNames(albumArtist)[0] || albumArtist);
      for (const text of new Set([title, album, artist, albumArtist])) if (text && needsContext(evidenceOf(text))) open.push([text, albumTally, artistTally]);
    }

    const votes = new Map();
    const vote = (text, language) => {
      if (!language) return;
      let tally = votes.get(text);
      if (!tally) votes.set(text, tally = { ja: 0, hans: 0, hant: 0 });
      tally[language] += 1;
    };
    for (const [text, albumTally, artistTally] of open) vote(text, verdict(albumTally) || verdict(artistTally));
    for (const person of names) if (needsContext(evidenceOf(person))) vote(person, verdict(artists.get(person)));
    known.clear();
    // A title that both a Japanese and a Chinese album have is decided where it is shown
    for (const [text, tally] of votes) if (!tally.ja || !(tally.hans + tally.hant)) known.set(text, verdict(tally));

    // The artists' names, for wherever they appear: 范玮琪 is 范瑋琪, also in an album title
    const simplifiedNames = [];
    for (const person of names) {
      if (person.length < 3 || person.length > 5 || !/^[\u3400-\u9fff]+$/.test(person)) continue;
      const found = evidenceOf(person);
      if (found.strong) { simplifiedNames.push(person); continue; }
      const simplified = Array.from(person, (ch) => FOLD.get(ch) || ch).join('');
      if (simplified !== person && found.trad && !found.weak && simplified.length === person.length) addPhrase(simplified, person);
    }
    for (const person of simplifiedNames) if (!PHRASES.has(person) && !evidenceOf(person).trad) addPhrase(person, convertName(person));
    results.clear();
  }

  /** What a single character is: 'simplified', 'both' (also in Japanese or Traditional texts), 'traditional' or ''. */
  const KIND_NAMES = { [KIND_STRONG]: 'simplified', [KIND_WEAK]: 'both', [KIND_SHARED]: 'both', [KIND_TRAD]: 'traditional' };
  const traditionalOf = (ch) => CHARS.get(ch) || '';
  const kindOf = (ch) => KIND_NAMES[KIND[ch.charCodeAt(0)]] || '';

  /** For searching: Simplified and Traditional become the same text. */
  function fold(text) {
    let out = '';
    for (const ch of String(text || '').toLowerCase()) out += FOLD.get(ch) || ch;
    return out;
  }

  // Words of their own, not other forms of 他, 你, 它 and 借
  const NOT_VARIANTS = /[她妳您牠祂藉]/;
  /** What to search for online: the text as typed and, for Chinese, also in the other form. */
  function bothForms(text) {
    const typed = String(text || '').trim();
    if (!HAN.test(typed) || KANA.test(typed) || typed.includes('の')) return [typed];
    const simplified = Array.from(typed, (ch) => (NOT_VARIANTS.test(ch) ? ch : FOLD.get(ch) || ch)).join('');
    const other = simplified === typed ? convert(typed, 'hans') : simplified;
    return other === typed ? [typed] : [typed, other];
  }

  /**
   * Searches for both forms and joins the results, taking from each in turn so that the best of
   * both come first. idOf: id of an item. likeOf: text that is the same for two entries of one work.
   */
  async function searchBothForms(text, search, lists) {
    const answers = await Promise.allSettled(bothForms(text).map((form) => search(form)));
    const good = answers.filter((a) => a.status === 'fulfilled').map((a) => a.value);
    if (!good.length) throw answers[0].reason;
    if (good.length < 2) return good[0];
    const joined = { ...good[0] };
    for (const [name, { idOf, likeOf }] of Object.entries(lists)) {
      const [first, second] = good.map((answer) => (answer && answer[name]) || []);
      const ids = new Set(first.map(idOf));
      const likes = new Set(first.map((item) => fold(likeOf(item))));
      const extra = second.filter((item) => !ids.has(idOf(item)) && !likes.has(fold(likeOf(item))));
      joined[name] = [];
      for (let i = 0; i < Math.max(first.length, extra.length); i += 1) {
        if (i < first.length) joined[name].push(first[i]);
        if (i < extra.length) joined[name].push(extra[i]);
      }
    }
    return joined;
  }

  const results = new Map();
  function convertCached(text, context) {
    if (!HAN.test(text)) return text;
    const hit = results.get(text);
    if (hit !== undefined) return hit;
    let asked = false;
    const out = convert(text, context && ((value, near) => { asked = true; return context(value, near); }));
    if (!asked) { // what depends on the place in the page is not kept
      if (results.size > 30000) results.clear();
      results.set(text, out);
    }
    return out;
  }

  const api = { convert, convertAll, convertName, judge, learn, kindOf, traditionalOf, fold, bothForms, searchBothForms, sourceText: (el) => (el ? el.textContent : '') };
  root.RooZhHant = api;
  if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') return;

  // ---- The page ----
  const ATTRIBUTES = ['title', 'placeholder', 'aria-label'];
  const SKIP_TAGS = { SCRIPT: 1, STYLE: 1, TEXTAREA: 1, NOSCRIPT: 1 };
  const SKIP = '[data-zh-source], [contenteditable="true"]';
  const nodes = new WeakMap();      // text node -> { source, shown }
  const attributes = new WeakMap(); // element -> { attribute: { source, shown } }

  const isInterfaceText = (() => {
    const cache = new Map();
    return (text) => {
      if (!root.I18N || typeof root.I18N.translate !== 'function') return false;
      let hit = cache.get(text);
      if (hit === undefined) {
        if (cache.size > 5000) cache.clear();
        cache.set(text, hit = root.I18N.translate(text) !== null);
      }
      return hit;
    };
  })();

  // The row first, then the list around it, until something tells the language
  function languageAround(element, near) {
    let area = element;
    for (let level = 0; level < (near ? 4 : 7) && area && area !== document.body; level += 1, area = area.parentElement) {
      const tally = { ja: 0, hans: 0, hant: 0 };
      const walker = document.createTreeWalker(area, NodeFilter.SHOW_TEXT);
      let node;
      let count = 0;
      while (count < 160 && (node = walker.nextNode())) {
        const record = nodes.get(node);
        const text = (record && record.shown === node.nodeValue ? record.source : node.nodeValue).trim();
        if (!text || text.length > 600 || !HAN.test(text) && !KANA.test(text) || isInterfaceText(text)) continue;
        count += 1;
        addTo(tally, evidence(text));
      }
      if (near && count > 12) return '';
      const language = verdict(tally);
      if (language) return language;
    }
    return '';
  }

  const isSkipped = (element) => !element || SKIP_TAGS[element.tagName]
    || (element.tagName === 'OPTION' && !element.hasAttribute('value')) // its text is its value
    || !!element.closest(SKIP);

  function applyToText(node) {
    const value = node.nodeValue;
    const record = nodes.get(node);
    if (record && record.shown === value) return;
    if (record) nodes.delete(node);
    if (!HAN.test(value) || isSkipped(node.parentElement)) return;
    const shown = convertCached(value, (_, near) => languageAround(node.parentElement, near));
    if (shown === value) return;
    nodes.set(node, { source: value, shown });
    node.nodeValue = shown;
  }

  function applyToAttribute(element, name) {
    const value = element.getAttribute(name);
    if (!value || !HAN.test(value)) return;
    const records = attributes.get(element) || {};
    if (records[name] && records[name].shown === value) return;
    if (isSkipped(element) && element.tagName !== 'TEXTAREA') return;
    const shown = convertCached(value, (_, near) => languageAround(element, near));
    if (shown === value) return;
    records[name] = { source: value, shown };
    attributes.set(element, records);
    element.setAttribute(name, shown);
  }

  function walk(target) {
    if (target.nodeType === 3) { applyToText(target); return; }
    if (target.nodeType !== 1 && target.nodeType !== 11) return;
    const walker = document.createTreeWalker(target, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
    let node = target.nodeType === 1 ? target : walker.nextNode();
    while (node) {
      if (node.nodeType === 3) applyToText(node);
      else for (const name of ATTRIBUTES) if (node.hasAttribute(name)) applyToAttribute(node, name);
      node = walker.nextNode();
    }
  }

  // Runs before the page is painted, so the stored form is never seen.
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      if (record.type === 'characterData') applyToText(record.target);
      else if (record.type === 'attributes') applyToAttribute(record.target, record.attributeName);
      else for (const node of record.addedNodes) if (node.isConnected) walk(node);
    }
    observer.takeRecords(); // our own changes
  });

  /** Shows everything again, for example after learning about the library. */
  function refresh() {
    results.clear();
    if (!document.body) return;
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    const changed = [];
    let node;
    while ((node = walker.nextNode())) {
      const record = nodes.get(node);
      if (record && record.shown === node.nodeValue) changed.push([node, record.source]);
    }
    for (const [text, source] of changed) {
      const shown = convertCached(source, (_, near) => languageAround(text.parentElement, near));
      if (shown === source) nodes.delete(text); else nodes.set(text, { source, shown });
      if (text.nodeValue !== shown) text.nodeValue = shown;
    }
    walk(document.body);
    observer.takeRecords();
  }

  /** The text of an element as it is stored, not as it is shown. */
  api.sourceText = function (element) {
    if (!element) return '';
    let out = '';
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
    let node;
    while ((node = walker.nextNode())) {
      const record = nodes.get(node);
      out += record && record.shown === node.nodeValue ? record.source : node.nodeValue;
    }
    return out;
  };

  /** Learns without holding up the player. */
  let learning = 0;
  api.learnSoon = function (tracks) {
    clearTimeout(learning);
    const run = () => { learn(tracks); refresh(); };
    learning = setTimeout(() => (root.requestIdleCallback ? root.requestIdleCallback(run, { timeout: 1500 }) : run()), 60);
  };
  api.refresh = refresh;

  for (const name of ['alert', 'confirm']) {
    const native = root[name];
    if (typeof native === 'function') root[name] = (message) => native.call(root, message === undefined ? '' : convert(String(message)));
  }

  const start = () => {
    walk(document.body);
    observer.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ATTRIBUTES });
  };
  if (document.body) start(); else document.addEventListener('DOMContentLoaded', start);
})(typeof window !== 'undefined' ? window : globalThis);
