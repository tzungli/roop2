/**
 * CJK-aware TIDAL Credit Matching & Local Album Enrichment Helpers
 * Pure, dependency-injected helpers usable in both browser/Tauri UI and Node tests.
 */
(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.RooCreditsMatcher = api;
    // Expose global convenience helpers so app.js callers have a single source of truth
    root.cleanAlbumTitleForSearch = api.cleanAlbumTitleForSearch;
  }
})(typeof window !== 'undefined' ? window : globalThis, function () {
  'use strict';

  const DEEP_CREDIT_ROLES = new Set([
    'producer',
    'composer',
    'lyricist',
    'arranger',
    'musician',
    'engineer',
  ]);

  // Compact, verified Traditional -> Simplified Chinese folding map for CJK artist/album/track matching.
  // Explicit key-value map avoids string-offset bugs and covers common CJK music titles & names.
  const T2S_CHAR_MAP = {
    '臺': '台', '裏': '里', '裡': '里', '麼': '么', '眾': '众', '夥': '伙', '麵': '面', '隻': '只', '採': '采',
    '遊': '游', '餘': '余', '鍾': '钟', '鐘': '钟', '葉': '叶', '蘇': '苏', '範': '范', '蕭': '萧',
    '蔣': '蒋', '藍': '蓝', '盧': '卢', '龐': '庞', '龔': '龚', '齊': '齐', '龍': '龙', '龜': '龟',
    '嚴': '严', '麗': '丽', '樂': '乐', '亞': '亚', '儀': '仪', '優': '优', '儲': '储', '傑': '杰',
    '傳': '传', '傷': '伤', '傾': '倾', '僅': '仅', '億': '亿', '倫': '伦', '偽': '伪', '價': '价',
    '兒': '儿', '兩': '两', '冊': '册', '寫': '写', '軍': '军', '農': '农', '準': '准', '涼': '凉',
    '減': '减', '幾': '几', '鳳': '凤', '凱': '凯', '別': '别', '刪': '删', '創': '创', '劇': '剧',
    '劉': '刘', '劍': '剑', '動': '动', '務': '务', '勝': '胜', '勞': '劳', '勢': '势', '勸': '劝',
    '區': '区', '醫': '医', '華': '华', '協': '协', '單': '单', '賣': '卖', '衛': '卫', '卻': '却',
    '廠': '厂', '歷': '历', '壓': '压', '厭': '厌', '厲': '厉', '參': '参', '雙': '双', '發': '发',
    '變': '变', '叢': '丛', '號': '号', '嘆': '叹', '聽': '听', '響': '响', '喚': '唤', '問': '问',
    '啟': '启', '噴': '喷', '國': '国', '圓': '圆', '圖': '图', '團': '团', '聖': '圣', '場': '场',
    '塊': '块', '堅': '坚', '塵': '尘', '壞': '坏', '聲': '声', '處': '处', '備': '备', '夠': '够',
    '夢': '梦', '奪': '夺', '奮': '奋', '獎': '奖', '奧': '奥', '裝': '装', '媽': '妈', '婦': '妇',
    '娛': '娱', '嬰': '婴', '學': '学', '寧': '宁', '實': '实', '寬': '宽', '寵': '宠', '寶': '宝',
    '對': '对', '導': '导', '尋': '寻', '將': '将', '專': '专', '爾': '尔', '屬': '属', '層': '层',
    '歲': '岁', '島': '岛', '嶺': '岭', '嵐': '岚', '巔': '巅', '幣': '币', '師': '师', '帶': '带',
    '幫': '帮', '廣': '广', '慶': '庆', '廳': '厅', '開': '开', '異': '异', '張': '张', '強': '强',
    '彈': '弹', '歸': '归', '當': '当', '錄': '录', '徹': '彻', '徑': '径', '從': '从', '復': '复',
    '憶': '忆', '懷': '怀', '態': '态', '總': '总', '戀': '恋', '恆': '恒', '惡': '恶', '驚': '惊',
    '愛': '爱', '憂': '忧', '應': '应', '戰': '战', '戲': '戏', '戶': '户', '掃': '扫', '揚': '扬',
    '換': '换', '揮': '挥', '損': '损', '搖': '摇', '擁': '拥', '擇': '择', '擊': '击', '擔': '担',
    '據': '据', '擠': '挤', '擬': '拟', '擴': '扩', '攝': '摄', '擺': '摆', '攜': '携', '敘': '叙',
    '敗': '败', '數': '数', '敵': '敌', '斷': '断', '無': '无', '舊': '旧', '時': '时', '曠': '旷',
    '書': '书', '會': '会', '東': '东', '極': '极', '構': '构', '標': '标', '樣': '样', '樹': '树',
    '橋': '桥', '機': '机', '權': '权', '歡': '欢', '歐': '欧', '殘': '残', '毀': '毁', '氣': '气',
    '漢': '汉', '湯': '汤', '溝': '沟', '溫': '温', '測': '测', '滅': '灭', '滿': '满', '潔': '洁',
    '潛': '潜', '澤': '泽', '濟': '济', '濤': '涛', '濃': '浓', '濱': '滨', '燈': '灯', '靈': '灵',
    '燦': '灿', '點': '点', '熱': '热', '燒': '烧', '營': '营', '爛': '烂', '爭': '争', '獨': '独',
    '獄': '狱', '獅': '狮', '現': '现', '環': '环', '電': '电', '畫': '画', '暢': '畅', '畢': '毕',
    '療': '疗', '盤': '盘', '盡': '尽', '監': '监', '睜': '睁', '確': '确', '碼': '码', '禮': '礼',
    '離': '离', '種': '种', '積': '积', '穩': '稳', '窮': '穷', '競': '竞', '筆': '笔', '簡': '简',
    '類': '类', '緊': '紧', '紅': '红', '純': '纯', '紛': '纷', '紙': '纸', '級': '级', '細': '细',
    '終': '终', '組': '组', '結': '结', '絕': '绝', '給': '给', '統': '统', '絲': '丝', '經': '经',
    '綠': '绿', '維': '维', '網': '网', '線': '线', '練': '练', '緣': '缘', '編': '编', '緩': '缓',
    '緬': '缅', '織': '织', '繞': '绕', '繪': '绘', '繼': '继', '續': '续', '羅': '罗', '義': '义',
    '習': '习', '聯': '联', '肅': '肃', '腦': '脑', '臉': '脸', '臨': '临', '與': '与', '興': '兴',
    '舉': '举', '艱': '艰', '藝': '艺', '藥': '药', '蘭': '兰', '虛': '虚', '虧': '亏', '術': '术',
    '補': '补', '製': '制', '複': '复', '見': '见', '規': '规', '視': '视', '覺': '觉', '覽': '览',
    '觀': '观', '觸': '触', '記': '记', '設': '设', '許': '许', '訴': '诉', '詞': '词', '試': '试',
    '詩': '诗', '話': '话', '該': '该', '詳': '详', '語': '语', '誤': '误', '說': '说', '誰': '谁',
    '調': '调', '談': '谈', '請': '请', '論': '论', '諸': '诸', '證': '证', '識': '识', '譜': '谱',
    '讓': '让', '讚': '赞', '負': '负', '財': '财', '貢': '贡', '貧': '贫', '貨': '货', '責': '责',
    '貴': '贵', '買': '买', '費': '费', '貼': '贴', '賀': '贺', '資': '资', '賞': '赏', '賠': '赔',
    '質': '质', '購': '购', '賽': '赛', '贊': '赞', '贏': '赢', '趕': '赶', '躍': '跃', '輕': '轻',
    '載': '载', '輪': '轮', '輸': '输', '轉': '转', '輝': '辉', '輩': '辈', '轟': '轰', '辭': '辞',
    '辯': '辩', '達': '达', '違': '违', '遙': '遥', '遠': '远', '適': '适', '遲': '迟', '選': '选',
    '遺': '遗', '還': '还', '邊': '边', '邏': '逻', '郵': '邮', '鄉': '乡', '針': '针', '銀': '银',
    '鋼': '钢', '錢': '钱', '錯': '错', '鎮': '镇', '鏡': '镜', '長': '长', '門': '门', '閉': '闭',
    '間': '间', '關': '关', '險': '险', '陰': '阴', '陳': '陈', '陸': '陆', '陽': '阳', '階': '阶',
    '際': '际', '隨': '随', '隱': '隐', '雖': '虽', '雜': '杂', '雞': '鸡', '難': '难', '雲': '云',
    '霧': '雾', '靜': '静', '頁': '页', '頂': '顶', '項': '项', '順': '顺', '須': '须', '頓': '顿',
    '預': '预', '領': '领', '題': '题', '顏': '颜', '願': '愿', '顧': '顾', '風': '风', '飛': '飞',
    '飯': '饭', '飲': '饮', '飾': '饰', '館': '馆', '馬': '马', '驅': '驱', '驗': '验', '體': '体',
    '髮': '发', '魚': '鱼', '鮮': '鲜', '鳥': '鸟', '鳴': '鸣', '點': '点',
    '鄧': '邓', '孫': '孙', '軒': '轩', '曉': '晓', '萬': '万', '趙': '赵', '黃': '黄', '費': '费',
    '謙': '谦', '嵩': '嵩', '瀧': '滝', '鬱': '郁', '韋': '韦', '楊': '杨', '緯': '纬', '嶽': '岳',
    '瑋': '玮', '騰': '腾', '賢': '贤', '謝': '谢', '鋒': '锋', '譚': '谭', '詠': '咏', '艷': '艳',
    '綺': '绮', '貞': '贞', '懸': '悬', '車': '车', '韻': '韵', '節': '节', '迴': '回', '繹': '绎',
    '單': '单', '虛': '虚', '櫻': '樱', '內': '内', '顯': '显', '閃': '闪', '爍': '烁', '蹟': '迹',
    '祕': '秘', '諾': '诺', '約': '约', '晝': '昼', '軌': '轨', '瑪': '玛', '貝': '贝', '頭': '头',
    '無': '无', '著': '着', '輯': '辑', '粵': '粤', '鐵': '铁', '淚': '泪', '喲': '哟', '嗎': '吗',
    '捲': '卷', '棲': '栖', '誇': '夸', '煩': '烦', '惱': '恼', '員': '员', '認': '认', '剛': '刚',
    '曖': '暧', '餓': '饿', '後': '后', '來': '来', '個': '个', '雙': '双', '節': '节',
  };

  const T2S_MAP = new Map(Object.entries(T2S_CHAR_MAP));

  function foldTraditionalToSimplified(str) {
    const s = String(str || '');
    if (!s || !/[\u4e00-\u9fff]/.test(s)) return s;
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const ch = s[i];
      out += T2S_MAP.get(ch) || ch;
    }
    return out;
  }

  function isGenericOrUnknownArtist(artist) {
    const s = String(artist || '').trim().toLowerCase();
    return (
      !s ||
      s === 'unknown' ||
      s === 'unknown artist' ||
      s === 'unknown artists' ||
      s === 'unknown album' ||
      s === 'various' ||
      s === 'various artists' ||
      s === 'va' ||
      s === '群星' ||
      s === '合輯' ||
      s === '未知藝術家' ||
      s === '未知演出者' ||
      s === '未知歌手' ||
      s === '未知' ||
      s === 'undefined' ||
      s === 'null'
    );
  }

  function stripTrailingDiscSuffix(title) {
    const trimmed = String(title || '').trim();
    if (!trimmed) return '';
    const noDisc = trimmed
      .replace(/(?:[-–—·:,]\s*|\s+)(?:cd|disc|disk|vol\.?|part|pt\.?)\s*0?\d{1,2}\s*$/i, '')
      .replace(/([\u4e00-\u9fff])\s*(?:cd|disc|disk)\s*0?\d{1,2}\s*$/i, '$1')
      .trim();
    return noDisc.length >= 2 ? noDisc : trimmed;
  }

  function cleanAlbumTitleForSearch(title) {
    const raw = String(title || '').trim();
    if (!raw) return '';
    let cleaned = raw
      .replace(/^\s*(?:19|20)\d{2}\s*[-–—·._]\s*/, '')
      .replace(/^\s*\d{2,4}\s*[.\-–—、]\s*(?=\S{2,})/, '')
      .replace(/^\s*\d{3}\s+(?=\S{2,})/, '')
      .replace(/(.{2,}?)(?:音響二十要|專測).*$/, '$1')
      .replace(/\s*[～~-]\s*\d+(?:st|nd|rd|th)?\s*anniversary[^～~-]*[～~-]?/gi, '')
      .replace(
        /\s*[\(\[【（](?:[^)\]】）]*(?:deluxe|remaster(?:ed)?|anniversary|special|expanded|live|mono|stereo|hi-?res|lossless|24\s*bit|16\s*bit|24[\/-]\d+|16[\/-]\d+|dsd\d*|sacd|xrcd|hdcd|hqcd|flac|wav|aiff|alac|ape|dsf|dff|mqa|disc\s*\d+|cd\s*\d+|edition|bonus|\d{4}\s*mix|\barr(?:\.|anged)?\b|初回|限定|通常|豪華|精裝|台壓|台版|港版|日版|預購|慶功|影音|限量|\d{4}\s*[A-Z]{2,3})[^)\]】）]*)[\)\]】）]/gi,
        ''
      )
      .replace(/\s*\(\d{1,2}\)\s*$/, '')
      .replace(/\s+[A-Z]{2,5}-\d{3,6}\b/g, '')
      .replace(/\s*[-–—]\s*(?:(?:\d{4}\s*)?(?:deluxe|remaster(?:ed)?|anniversary|expanded|special\s+edition|ep|single))\b.*$/i, '')
      .replace(/\(\s*\)|\[\s*\]|【\s*】|（\s*）/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    cleaned = stripTrailingDiscSuffix(cleaned);
    return cleaned || raw;
  }

  function stripLeadingArtistPrefixFromTitle(title, artist) {
    const t = String(title || '').trim();
    const a = String(artist || '').trim();
    if (!t || !a || t.length < 4 || a.length < 2) return '';
    if (!t.toLowerCase().startsWith(a.toLowerCase()) || t.length <= a.length) return '';
    let rem = t.slice(a.length).replace(/^[\s\-–—:：·/]+/, '').trim();
    if (rem.startsWith('的') && rem.slice(1).trim().length >= 3) {
      rem = rem.slice(1).trim();
    }
    const isGeneric = /^(專輯|专辑|精選|精选|合輯|合集|精選集|精选集|精選輯|精选辑|歌集)$/.test(rem);
    return (rem.length >= 2 && !isGeneric) ? rem : '';
  }

  function normalizeCjkNumeralsForMatch(str) {
    return String(str || '')
      .replace(/二十[週周]年/g, '20周年')
      .replace(/二十年/g, '20年')
      .replace(/廿[週周]年/g, '20周年')
      .replace(/廿年/g, '20年')
      .replace(/十五[週周]年/g, '15周年')
      .replace(/十五年/g, '15年')
      .replace(/十[週周]年/g, '10周年')
      .replace(/十年/g, '10年')
      .replace(/五[週周]年/g, '5周年')
      .replace(/五年/g, '5年')
      .replace(/([精選精选])\s*(?:iii|三)\b/gi, '$13')
      .replace(/([精選精选])\s*(?:ii|二)\b/gi, '$12')
      .replace(/([精選精选])\s*(?:i|一)\b/gi, '$11');
  }

  function extractCoreWorkTitle(cleanTitle) {
    const t = String(cleanTitle || '').trim();
    if (!t) return '';
    // Classical / folder format fallback: "Mussorgsky - Pictures at an Exhibition" or "Artist: WorkTitle (Year)"
    let stripped = t.replace(/\s*\((?:19|20)\d{2}\)\s*$/, '').trim();
    const colonOrDash = stripped.match(/^[^:–—-]{2,40}[:：]\s*(.+)$/) || stripped.match(/^[^–—-]{2,36}\s+[-–—]\s+(.+)$/);
    if (colonOrDash && colonOrDash[1]) {
      const cand = colonOrDash[1].trim();
      if (cand.length >= 3) return cand;
    }
    return stripped !== t ? stripped : '';
  }

  function normalizeCreditMatchKey(str, opts = {}) {
    const { stripParens = true, foldCjk = true } = opts;
    let s = String(str || '').normalize('NFKC');
    if (stripParens) {
      s = s
        .replace(/\([^)]*\)|\[[^\]]*\]|【[^】]*】|（[^）]*）/g, ' ')
        .replace(
          /\s*[-–—]\s*(?:(?:\d{4}\s*)?(?:deluxe|remaster(?:ed)?|anniversary|expanded|special\s+edition|ep|single))\b.*$/i,
          ''
        );
      s = stripTrailingDiscSuffix(s);
    }
    s = s
      .normalize('NFKD')
      .replace(/[\u0300-\u036f]/g, '')
      .toLowerCase();
    if (foldCjk) {
      s = foldTraditionalToSimplified(normalizeCjkNumeralsForMatch(s));
    }
    return s
      .replace(/[^\p{L}\p{N}\s]+/gu, ' ')
      .replace(/\s+/g, ' ')
      .trim();
  }

  function normalizeTrackMatchKey(title) {
    let s = String(title || '').normalize('NFKC');
    s = s
      .normalize('NFKD')
      .replace(/[\u0300-\u036f]/g, '')
      .toLowerCase()
      .replace(/\([^)]*\)|\[[^\]]*\]|【[^】]*】|（[^）]*）/g, ' ')
      .replace(/\b(feat\.?|ft\.?|featuring|with|vs\.?|pres\.?)\b.*$/i, '')
      .replace(
        /\s*[-–—]\s*(\d{4}\s*)?(remaster\w*|remix\w*|mix|edit|version|live|acoustic|mono|stereo|single|radio edit|deluxe|bonus\w*|instrumental|demo|karaoke|cover)\b.*$/i,
        ''
      );
    s = foldTraditionalToSimplified(s);
    return s
      .replace(/[^\p{L}\p{N}]+/gu, ' ')
      .replace(/\s+/g, ' ')
      .trim();
  }

  function splitArtistTokens(rawArtist) {
    const raw = String(rawArtist || '').trim();
    if (!raw || isGenericOrUnknownArtist(raw)) return [];
    const tokens = [];
    const seen = new Set();
    const pushToken = (tok) => {
      const n = normalizeCreditMatchKey(tok, { stripParens: false });
      if (!n || isGenericOrUnknownArtist(n) || seen.has(n)) return;
      seen.add(n);
      tokens.push(n);
    };
    pushToken(raw);
    const parts = raw.split(/\s*(?:[,;&\/、|｜]|[-–—](?=\s)|\bfeat\.?|\bft\.?|\bfeaturing|\bwith\b|\bvs\.?)\s*/i);
    for (const p of parts) pushToken(p);
    return tokens;
  }

  function collectAlbumLocalArtists(album) {
    const rawList = [];
    if (album && album.albumArtist && !isGenericOrUnknownArtist(album.albumArtist)) {
      rawList.push(album.albumArtist);
    }
    if (album && album.artist && !isGenericOrUnknownArtist(album.artist)) {
      rawList.push(album.artist);
    }
    if (album && Array.isArray(album.tracks)) {
      const seen = new Set();
      for (const tr of album.tracks) {
        if (!tr) continue;
        for (const field of [tr.albumArtist, tr.artist]) {
          const v = String(field || '').trim();
          if (v && !isGenericOrUnknownArtist(v) && !seen.has(v)) {
            seen.add(v);
            rawList.push(v);
          }
          if (seen.size >= 6) break;
        }
        if (seen.size >= 6) break;
      }
    }
    const tokens = [];
    const seenTok = new Set();
    for (const raw of rawList) {
      for (const t of splitArtistTokens(raw)) {
        if (!seenTok.has(t)) {
          seenTok.add(t);
          tokens.push(t);
        }
      }
    }
    return { rawList, tokens };
  }

  function artistNamesCompatible(candArtist, album) {
    const candTokens = splitArtistTokens(candArtist);
    const { tokens: localTokens } = collectAlbumLocalArtists(album);
    if (localTokens.length === 0) {
      return { matched: false, exact: false, hasLocalArtist: false };
    }
    if (candTokens.length === 0) {
      return { matched: false, exact: false, hasLocalArtist: true };
    }

    const candJoined = normalizeCreditMatchKey(candArtist, { stripParens: false });
    const candNoSpace = candJoined.replace(/\s+/g, '');
    let partialMatch = false;

    for (const lt of localTokens) {
      const ltNoSpace = lt.replace(/\s+/g, '');
      for (const ct of candTokens) {
        const ctNoSpace = ct.replace(/\s+/g, '');
        if (lt === ct || (ltNoSpace && ltNoSpace === ctNoSpace)) {
          return { matched: true, exact: true, hasLocalArtist: true };
        }
        const shorter = lt.length <= ct.length ? lt : ct;
        const longer = lt.length <= ct.length ? ct : lt;
        if (shorter.length >= 2) {
          // Word boundary match or full CJK token inclusion
          const hasCjk = /[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/.test(shorter);
          if (hasCjk && longer.includes(shorter)) {
            partialMatch = true;
          } else if (!hasCjk && (longer.startsWith(shorter + ' ') || longer.endsWith(' ' + shorter) || longer.includes(' ' + shorter + ' '))) {
            partialMatch = true;
          }
        }
      }
      if (candNoSpace && ltNoSpace && (candNoSpace === ltNoSpace)) {
        return { matched: true, exact: true, hasLocalArtist: true };
      }
    }

    return { matched: partialMatch, exact: false, hasLocalArtist: true };
  }

  function hasSpoofEditionKeyword(title) {
    return /\b(karaoke|tribute|instrumental version|made famous by|cover version|backing track)\b/i.test(String(title || ''));
  }

  function scoreTidalAlbumCandidate(cand, album) {
    if (!cand || !cand.tidalId || !album || !album.title) return null;

    const cleanSrcTitle = cleanAlbumTitleForSearch(album.title);
    const cleanCandTitle = cleanAlbumTitleForSearch(cand.title);

    const st = normalizeCreditMatchKey(cleanSrcTitle);
    const ct = normalizeCreditMatchKey(cleanCandTitle);
    if (!st || !ct) return null;

    const stCompact = st.replace(/\s+/g, '');
    const ctCompact = ct.replace(/\s+/g, '');

    let titleScore = 0;
    if (st === ct) {
      titleScore = 100;
    } else if (stCompact && stCompact === ctCompact) {
      titleScore = 94;
    } else if (ct.includes(st) || st.includes(ct)) {
      const ratio = Math.min(ct.length, st.length) / Math.max(ct.length, st.length);
      if (ratio >= 0.45) titleScore = Math.round(60 + ratio * 30);
    } else if (ctCompact.includes(stCompact) || stCompact.includes(ctCompact)) {
      const ratio = Math.min(ctCompact.length, stCompact.length) / Math.max(ctCompact.length, stCompact.length);
      if (ratio >= 0.5) titleScore = Math.round(58 + ratio * 28);
    }

    if (titleScore === 0) return null;

    // Penalize karaoke/tribute/cover albums when source album is not one
    if (hasSpoofEditionKeyword(cand.title) && !hasSpoofEditionKeyword(album.title)) {
      titleScore -= 55;
    }
    if (titleScore < 45) return null;

    const artistCheck = artistNamesCompatible(cand.artist, album);
    let artistScore = 0;
    if (artistCheck.exact) {
      artistScore = 80;
    } else if (artistCheck.matched) {
      artistScore = 58;
    } else if (!artistCheck.hasLocalArtist) {
      artistScore = 15;
    }

    const srcTrackCount = Array.isArray(album.tracks) ? album.tracks.length : 0;
    const candTrackCount = Number(cand.numberOfTracks) || 0;
    const countDiff = (srcTrackCount > 0 && candTrackCount > 0) ? Math.abs(srcTrackCount - candTrackCount) : 0;
    let countScore = 0;
    if (srcTrackCount > 0 && candTrackCount > 0) {
      if (countDiff === 0) countScore = 35;
      else if (countDiff <= 2) countScore = 24;
      else if (candTrackCount > srcTrackCount && countDiff <= 12) countScore = 8;
      else if (srcTrackCount > candTrackCount && countDiff <= 12) countScore = 4;
      else countScore = -12;
    }

    let typeBonus = 0;
    if (srcTrackCount >= 4 && String(cand.type || '').toUpperCase() === 'SINGLE') {
      typeBonus = -25;
    }

    // Prefer exact uncleaned edition match slightly when multiple editions exist
    const rawSrcNorm = normalizeCreditMatchKey(album.title, { stripParens: false });
    const rawCandNorm = normalizeCreditMatchKey(cand.title, { stripParens: false });
    const editionBonus = (rawSrcNorm && rawSrcNorm === rawCandNorm) ? 10 : 0;

    return {
      cand,
      score: titleScore + artistScore + countScore + typeBonus + editionBonus,
      titleScore,
      artistMatched: artistCheck.matched,
      hasLocalArtist: artistCheck.hasLocalArtist,
      countDiff,
      needsTrackVerification: !artistCheck.matched || countDiff > 2,
    };
  }

  function computeTracklistOverlapCount(tidalTracks, localTracks) {
    if (!Array.isArray(tidalTracks) || !tidalTracks.length || !Array.isArray(localTracks) || !localTracks.length) {
      return 0;
    }
    const localKeys = new Set();
    const localCompacts = [];
    for (const lt of localTracks) {
      if (!lt) continue;
      const k = normalizeTrackMatchKey(lt.title);
      if (k) {
        localKeys.add(k);
        localCompacts.push(k.replace(/\s+/g, ''));
      }
    }
    if (localKeys.size === 0) return 0;

    let overlap = 0;
    const matchedLocal = new Set();
    for (const tt of tidalTracks) {
      if (!tt) continue;
      const tk = normalizeTrackMatchKey(tt.title);
      if (!tk) continue;
      if (localKeys.has(tk)) {
        if (!matchedLocal.has(tk)) {
          matchedLocal.add(tk);
          overlap++;
        }
        continue;
      }
      const tkCompact = tk.replace(/\s+/g, '');
      if (tkCompact.length >= 2) {
        const hit = localCompacts.find(lk => lk === tkCompact || (lk.length >= 3 && (lk.includes(tkCompact) || tkCompact.includes(lk))));
        if (hit && !matchedLocal.has(hit)) {
          matchedLocal.add(hit);
          overlap++;
        }
      }
    }
    return overlap;
  }

  function mapRemoteCreditsToLocalTracks(remoteCredits, remoteAlbumTracks, localTracks, albumKey, defaultSource = 'tidal') {
    const remoteTrackIdToLocalId = new Map();
    const locals = Array.isArray(localTracks) ? localTracks : [];
    const remotes = Array.isArray(remoteAlbumTracks) ? remoteAlbumTracks : [];

    // Pre-index local tracks by folded title & (disc, track)
    const localByKey = new Map();
    const localByCompact = new Map();
    const localByDiscTrack = new Map();
    const usedLocalIds = new Set();

    locals.forEach((lt, idx) => {
      if (!lt || !lt.id) return;
      const k = normalizeTrackMatchKey(lt.title);
      if (k) {
        if (!localByKey.has(k)) localByKey.set(k, []);
        localByKey.get(k).push(lt);
        const c = k.replace(/\s+/g, '');
        if (c && !localByCompact.has(c)) localByCompact.set(c, []);
        if (c) localByCompact.get(c).push(lt);
      }
      const disc = Number(lt.discNumber || lt.diskNumber || 1) || 1;
      const tnum = Number(lt.trackNumber || (idx + 1)) || (idx + 1);
      const dtKey = `${disc}:${tnum}`;
      if (!localByDiscTrack.has(dtKey)) localByDiscTrack.set(dtKey, lt);
    });

    const pickUnused = (list) => {
      if (!list || !list.length) return null;
      return list.find(lt => !usedLocalIds.has(String(lt.id))) || list[0];
    };

    const sameLength = remotes.length > 0 && remotes.length === locals.length;
    const unmatchedRemotes = [];

    // Pass 1: exact / compact title matching so bonus tracks never steal track numbers
    remotes.forEach((tt, i) => {
      if (!tt || tt.id === undefined || tt.id === null) return;
      const tk = normalizeTrackMatchKey(tt.title);
      let matchedLocal = tk ? pickUnused(localByKey.get(tk)) : null;

      if (!matchedLocal && tk) {
        const tkComp = tk.replace(/\s+/g, '');
        if (tkComp.length >= 2) {
          matchedLocal = pickUnused(localByCompact.get(tkComp));
          if (!matchedLocal && tkComp.length >= 3) {
            for (const [lc, list] of localByCompact.entries()) {
              if (lc.length >= 3 && (lc.includes(tkComp) || tkComp.includes(lc))) {
                matchedLocal = pickUnused(list);
                if (matchedLocal) break;
              }
            }
          }
        }
      }

      if (matchedLocal && matchedLocal.id) {
        usedLocalIds.add(String(matchedLocal.id));
        remoteTrackIdToLocalId.set(String(tt.id), String(matchedLocal.id));
      } else {
        unmatchedRemotes.push({ tt, i });
      }
    });

    // Pass 2: (disc, trackNumber) / index fallback only for remaining unmatched tracks
    for (const { tt, i } of unmatchedRemotes) {
      const disc = Number(tt.discNumber || tt.volumeNumber || 1) || 1;
      const tnum = Number(tt.trackNumber || (i + 1)) || (i + 1);
      const dtHit = localByDiscTrack.get(`${disc}:${tnum}`);
      let fallbackLocal = null;
      if (dtHit && !usedLocalIds.has(String(dtHit.id)) && (sameLength || locals.some(lt => Number(lt.discNumber || lt.diskNumber || 1) === disc))) {
        fallbackLocal = dtHit;
      } else if (sameLength && locals[i] && locals[i].id && !usedLocalIds.has(String(locals[i].id))) {
        fallbackLocal = locals[i];
      }
      if (fallbackLocal && fallbackLocal.id) {
        usedLocalIds.add(String(fallbackLocal.id));
        remoteTrackIdToLocalId.set(String(tt.id), String(fallbackLocal.id));
      }
    }

    const seen = new Set();
    const remapped = [];
    for (const c of (remoteCredits || [])) {
      if (!c || !c.personName || !c.role) continue;
      const localTrackId = c.trackId ? (remoteTrackIdToLocalId.get(String(c.trackId)) || '') : '';
      const src = c.source || defaultSource;
      const key = `${localTrackId}||${normalizeCreditMatchKey(c.personName, { stripParens: false, foldCjk: false })}||${c.role}||${src}`;
      if (seen.has(key)) continue;
      seen.add(key);
      remapped.push({
        trackId: localTrackId,
        albumKey,
        personName: c.personName,
        role: c.role,
        roleRaw: c.roleRaw || '',
        source: src,
      });
    }
    return remapped;
  }

  function mapTidalCreditsToLocalTracks(tidalCredits, tidalAlbumTracks, localTracks, albumKey) {
    return mapRemoteCreditsToLocalTracks(tidalCredits, tidalAlbumTracks, localTracks, albumKey, 'tidal');
  }

  function hasDeepCreditRole(list) {
    return (list || []).some(c => c && DEEP_CREDIT_ROLES.has(c.role));
  }

  function hasTidalDeepCredit(list) {
    return (list || []).some(c => c && c.source === 'tidal' && DEEP_CREDIT_ROLES.has(c.role));
  }

  function hasExternalDeepCredit(list) {
    return (list || []).some(c =>
      c
      && (c.source === 'tidal' || c.source === 'wikipedia' || c.source === 'musicbrainz' || c.source === 'baidu' || c.source === 'netease')
      && DEEP_CREDIT_ROLES.has(c.role)
    );
  }

  function isFatalRateLimitError(err) {
    const msg = String((err && err.message) || err || '');
    return /\b(401|429|503)\b|rate[\s_-]?limit|too many requests|expired|unauthorized|busy|timeout|abort|failed to fetch|network/i.test(msg);
  }

  function buildSearchQueriesForAlbum(album, simplifiedFn = null) {
    const cleanTitle = cleanAlbumTitleForSearch(album.title);
    const coreTitle = extractCoreWorkTitle(cleanTitle);
    const { rawList } = collectAlbumLocalArtists(album);
    const rawPrimary = rawList[0] ? String(rawList[0]).split(/\s*(?:[,;&\/、|｜]|[-–—](?=\s)|\bfeat\.?|\bft\.?|\bfeaturing)\s*/i)[0].trim() : '';
    const primaryArtist = isGenericOrUnknownArtist(rawPrimary) ? '' : rawPrimary;

    const queries = [];
    const seenQ = new Set();
    const pushQ = (q) => {
      const t = String(q || '').replace(/\s+/g, ' ').trim();
      if (!t || seenQ.has(t.toLowerCase())) return;
      seenQ.add(t.toLowerCase());
      queries.push(t);
    };

    if (cleanTitle && primaryArtist) {
      pushQ(`${cleanTitle} ${primaryArtist}`);
    }
    if (cleanTitle) {
      pushQ(cleanTitle);
    }

    const strippedArtistTitle = stripLeadingArtistPrefixFromTitle(cleanTitle, primaryArtist);
    if (strippedArtistTitle) {
      if (primaryArtist) pushQ(`${strippedArtistTitle} ${primaryArtist}`);
      pushQ(strippedArtistTitle);
      const simpStripped = foldTraditionalToSimplified(strippedArtistTitle);
      if (simpStripped && primaryArtist) pushQ(`${simpStripped} ${foldTraditionalToSimplified(primaryArtist)}`);
      if (simpStripped) pushQ(simpStripped);
    }

    // Bilingual split title variants (e.g. "Bach Mania「發燒巴哈」", "紅 Rouge")
    if (cleanTitle) {
      const bracketMatch = cleanTitle.match(/^([^「《]*)[「《]([^」》]+)[」》](.*)$/);
      if (bracketMatch) {
        const outer = `${bracketMatch[1]} ${bracketMatch[3]}`.trim();
        const inner = bracketMatch[2].trim();
        if (outer.length >= 2) {
          if (primaryArtist) pushQ(`${outer} ${primaryArtist}`);
          pushQ(outer);
        }
        if (inner) {
          if (primaryArtist) pushQ(`${inner} ${primaryArtist}`);
          pushQ(inner);
        }
      }
      if (/[\u4e00-\u9fff]/.test(cleanTitle) && /[a-zA-Z]/.test(cleanTitle)) {
        const toks = cleanTitle.split(/\s+/);
        const cjkPart = toks.filter(tk => /[\u4e00-\u9fff]/.test(tk) && !/[a-zA-Z]/.test(tk)).join(' ');
        const latPart = toks.filter(tk => /[a-zA-Z]/.test(tk) && !/[\u4e00-\u9fff]/.test(tk)).join(' ');
        if (cjkPart) {
          if (primaryArtist) pushQ(`${cjkPart} ${primaryArtist}`);
          pushQ(cjkPart);
        }
        if (latPart.length >= 3) {
          if (primaryArtist) pushQ(`${latPart} ${primaryArtist}`);
          pushQ(latPart);
        }
      }
    }

    // Immediate offline Traditional -> Simplified variants for local CJK tags
    const simpTitle = foldTraditionalToSimplified(cleanTitle);
    const simpArtist = foldTraditionalToSimplified(primaryArtist);
    if (simpTitle && simpArtist) {
      pushQ(`${simpTitle} ${simpArtist}`);
    }
    if (simpTitle) {
      pushQ(simpTitle);
    }
    if (coreTitle) {
      if (primaryArtist) pushQ(`${coreTitle} ${primaryArtist}`);
      pushQ(coreTitle);
    }

    return { cleanTitle, coreTitle, primaryArtist, baseQueries: queries, convertToSimplifiedForSearch: simplifiedFn };
  }

  async function enrichLocalAlbumFromTidalCredits(album, deps = {}) {
    const tidalService = deps.tidalService || (typeof window !== 'undefined' ? window.tidalService : null);
    if (!album || !album.title || !tidalService || !tidalService.isLoggedIn) {
      return { credits: [], hit: null, transientError: false, rateLimited: false };
    }

    const albumKey = deps.albumKey || '';
    const convertCn = deps.convertToSimplifiedForSearch
      || (typeof window !== 'undefined' && typeof window.convertToSimplifiedForSearch === 'function' ? window.convertToSimplifiedForSearch : null);
    const saveCreditsNative = deps.saveCreditsNative
      || (typeof window !== 'undefined' && window.electronAPI && window.electronAPI.saveCreditsNative);
    const buildStatus = deps.buildAlbumStatusPayload
      || (typeof window !== 'undefined' && typeof window.buildAlbumStatusPayload === 'function' ? window.buildAlbumStatusPayload : null);

    const plan = buildSearchQueriesForAlbum(album, convertCn);
    const triedTidalIds = new Set();
    const localTracks = Array.isArray(album.tracks) ? album.tracks : [];
    let transientError = false;
    let rateLimited = false;
    let bestArtistOnlyFallback = null;

    const tryQueryString = async (q) => {
      let searchRes;
      try {
        searchRes = await tidalService.search(q, 10);
      } catch (err) {
        transientError = true;
        if (isFatalRateLimitError(err)) rateLimited = true;
        return null;
      }
      const rawCandidates = (searchRes && Array.isArray(searchRes.albums)) ? searchRes.albums : [];
      if (!rawCandidates.length) return null;

      const scored = rawCandidates
        .map(cand => scoreTidalAlbumCandidate(cand, album))
        .filter(Boolean)
        .sort((a, b) => b.score - a.score);

      for (const item of scored.slice(0, 3)) {
        const tid = String(item.cand.tidalId);
        if (triedTidalIds.has(tid)) continue;
        triedTidalIds.add(tid);

        let full = null;
        try {
          full = await tidalService.getAlbum(item.cand.tidalId);
        } catch (err) {
          if (isFatalRateLimitError(err)) {
            transientError = true;
            rateLimited = true;
            return null;
          }
          if (item.needsTrackVerification) continue;
        }
        const tidalAlbumTracks = (full && Array.isArray(full.tracks)) ? full.tracks : [];

        if (item.needsTrackVerification && localTracks.length > 0) {
          if (!tidalAlbumTracks.length) continue;
          const overlap = computeTracklistOverlapCount(tidalAlbumTracks, localTracks);
          const minNeeded = (!item.artistMatched)
            ? (localTracks.length <= 2 ? 1 : Math.min(2, localTracks.length))
            : 1;
          if (overlap < minNeeded) continue;
          if (!item.artistMatched && localTracks.length <= 2 && item.titleScore < 85) continue;
        }

        let tidalRes = null;
        try {
          tidalRes = await tidalService.getAlbumCredits(item.cand.tidalId, item.cand);
        } catch (err) {
          if (isFatalRateLimitError(err)) {
            transientError = true;
            rateLimited = true;
            return null;
          }
          continue;
        }
        const tidalCredits = (tidalRes && Array.isArray(tidalRes.credits)) ? tidalRes.credits : [];
        if (!tidalCredits.length) continue;

        const remapped = mapRemoteCreditsToLocalTracks(tidalCredits, tidalAlbumTracks, localTracks, albumKey, 'tidal');
        if (hasDeepCreditRole(remapped)) {
          return {
            credits: remapped,
            hit: (full && full.album) ? Object.assign({}, item.cand, full.album) : item.cand,
          };
        }
        if (!bestArtistOnlyFallback && remapped.length > 0) {
          bestArtistOnlyFallback = {
            credits: remapped,
            hit: (full && full.album) ? Object.assign({}, item.cand, full.album) : item.cand,
          };
        }
      }
      return null;
    };

    for (const q of plan.baseQueries) {
      const found = await tryQueryString(q);
      if (rateLimited) break;
      if (found) {
        if (found.credits.length > 0 && saveCreditsNative && albumKey) {
          const status = buildStatus ? buildStatus(album, albumKey, 'tidal', found.credits.length) : null;
          await saveCreditsNative(found.credits, status ? [status] : []).catch(() => {});
        }
        return { credits: found.credits, hit: found.hit, transientError: false, rateLimited: false };
      }
    }

    // Async Traditional -> Simplified API fallback (covers rare chars outside offline folding table)
    const hasCjk = /[\u4e00-\u9fff]/.test(`${plan.cleanTitle} ${plan.primaryArtist}`);
    if (!rateLimited && hasCjk && typeof convertCn === 'function' && !bestArtistOnlyFallback) {
      try {
        const cnTitle = await convertCn(plan.cleanTitle);
        const cnArtist = plan.primaryArtist ? await convertCn(plan.primaryArtist) : '';
        const extraQueries = [];
        if (cnTitle && cnArtist) extraQueries.push(`${cnTitle} ${cnArtist}`.trim());
        if (cnTitle) extraQueries.push(cnTitle.trim());
        for (const eq of extraQueries) {
          if (!eq || plan.baseQueries.some(bq => bq.toLowerCase() === eq.toLowerCase())) continue;
          const found = await tryQueryString(eq);
          if (rateLimited) break;
          if (found) {
            if (found.credits.length > 0 && saveCreditsNative && albumKey) {
              const status = buildStatus ? buildStatus(album, albumKey, 'tidal', found.credits.length) : null;
              await saveCreditsNative(found.credits, status ? [status] : []).catch(() => {});
            }
            return { credits: found.credits, hit: found.hit, transientError: false, rateLimited: false };
          }
        }
      } catch (_) {}
    }

    return {
      credits: bestArtistOnlyFallback ? bestArtistOnlyFallback.credits : [],
      hit: bestArtistOnlyFallback ? bestArtistOnlyFallback.hit : null,
      transientError,
      rateLimited,
    };
  }

  // =========================================================================
  // MusicBrainz WS/2 Fallback Credits Engine (Work + Recording + Release Rels)
  // =========================================================================
  const MB_USER_AGENT = 'rooPlayer/0.2.7 (https://github.com/tzungli/roop2)';
  let _mbLastRequestAt = 0;

  function normalizeMusicBrainzCreditRoles(rawType, attributes = []) {
    const t = String(rawType || '').trim().toLowerCase();
    if (!t) return [];
    if (
      t.includes('photograph')
      || t.includes('artwork')
      || t.includes('design')
      || t.includes('liner notes')
      || t.includes('copyright')
      || t.includes('publish')
      || t.includes('license')
      || t.includes('tribute')
      || t.includes('compiler')
      || t === 'performance'
    ) {
      return [];
    }

    const attrLower = (Array.isArray(attributes) ? attributes : []).map(a => String(a || '').toLowerCase()).join(' ');
    if (t === 'composer' || t.includes('compos') || t === 'writer' || t.includes('songwriter')) return ['composer'];
    if (t === 'lyricist' || t.includes('lyric') || t === 'librettist' || t === 'translator') return ['lyricist'];
    if (t.includes('arrang') || t.includes('orchestrat')) return ['arranger'];
    if (t.includes('produc')) return ['producer'];
    if (
      t.includes('mix')
      || t.includes('master')
      || t.includes('engineer')
      || t === 'recording'
      || t === 'audio'
      || t === 'balance'
      || t === 'sound'
      || t === 'editing'
    ) {
      return ['engineer'];
    }
    if (t === 'vocal' || t === 'lead vocals') {
      return attrLower.includes('background') || attrLower.includes('choir') ? ['musician'] : ['artist'];
    }
    if (
      t.includes('instrument')
      || t.includes('performer')
      || t.includes('conductor')
      || t.includes('chorus master')
      || t === 'programming'
      || t === 'remixer'
    ) {
      return ['musician'];
    }
    return [];
  }

  function extractMusicBrainzReleaseCredits(mbRelease, albumKey, localTracks = []) {
    if (!mbRelease || typeof mbRelease !== 'object') return { credits: [], remoteTracks: [] };
    const remoteTracks = [];
    const rawCredits = [];

    const pushRel = (rel, trackId) => {
      if (!rel || !rel.artist || !rel.artist.name) return;
      const attrs = Array.isArray(rel.attributes) ? rel.attributes : [];
      const roles = normalizeMusicBrainzCreditRoles(rel.type, attrs);
      if (!roles.length) return;
      const attrText = attrs.filter(Boolean).join(', ');
      const roleRaw = attrText ? `${rel.type || ''} (${attrText})`.trim() : String(rel.type || '');
      for (const role of roles) {
        rawCredits.push({
          trackId,
          personName: String(rel.artist.name).trim(),
          role,
          roleRaw,
          source: 'musicbrainz',
        });
      }
    };

    // 1. Release-level relations (Producer, Mastering, Executive Producer, Orchestra, Conductor...)
    if (Array.isArray(mbRelease.relations)) {
      for (const rel of mbRelease.relations) {
        pushRel(rel, '');
      }
    }

    // 2. Flatten all media discs and gather Recording + Work relations
    const mediaList = Array.isArray(mbRelease.media) ? mbRelease.media : [];
    mediaList.forEach((med, mIdx) => {
      const discNumber = Number(med && med.position) || (mIdx + 1);
      const tracks = (med && Array.isArray(med.tracks)) ? med.tracks : [];
      tracks.forEach((tr, tIdx) => {
        if (!tr) return;
        const trackId = `mb_${tr.id || `${discNumber}_${tr.position || (tIdx + 1)}`}`;
        const title = tr.title || (tr.recording && tr.recording.title) || '';
        const trackNumber = Number(tr.position) || (tIdx + 1);
        remoteTracks.push({ id: trackId, title, trackNumber, discNumber });

        const recRels = (tr.recording && Array.isArray(tr.recording.relations)) ? tr.recording.relations : [];
        for (const rr of recRels) {
          if (rr.artist) pushRel(rr, trackId);
          if (rr.work && Array.isArray(rr.work.relations)) {
            for (const wr of rr.work.relations) {
              if (wr.artist) pushRel(wr, trackId);
            }
          }
        }
      });
    });

    const remapped = mapRemoteCreditsToLocalTracks(rawCredits, remoteTracks, localTracks, albumKey, 'musicbrainz');
    return { credits: remapped, remoteTracks };
  }

  function escapeLuceneTerm(str) {
    return String(str || '')
      .replace(/[+\-&|!(){}[\]^"~*?:\\/]/g, ' ')
      .replace(/\s+/g, ' ')
      .trim();
  }

  async function enrichLocalAlbumFromMusicBrainzCredits(album, deps = {}) {
    if (!album || !album.title) {
      return { credits: [], hit: null, transientError: false, rateLimited: false };
    }

    const albumKey = deps.albumKey || '';
    const saveCreditsNative = deps.saveCreditsNative
      || (typeof window !== 'undefined' && window.electronAPI && window.electronAPI.saveCreditsNative);
    const buildStatus = deps.buildAlbumStatusPayload
      || (typeof window !== 'undefined' && typeof window.buildAlbumStatusPayload === 'function' ? window.buildAlbumStatusPayload : null);
    const minIntervalMs = typeof deps.minIntervalMs === 'number' ? deps.minIntervalMs : 1150;
    const retryDelayMs = typeof deps.retryDelayMs === 'number' ? deps.retryDelayMs : 1800;

    const defaultFetchMbJson = async (url) => {
      if (typeof window !== 'undefined' && window.electronAPI && typeof window.electronAPI.nativeHttpRequest === 'function') {
        const res = await window.electronAPI.nativeHttpRequest({
          url,
          method: 'GET',
          headers: { 'User-Agent': MB_USER_AGENT, 'Accept': 'application/json' },
          timeout_ms: 9500,
        });
        let data = null;
        try { data = res && res.body ? JSON.parse(res.body) : null; } catch (_) {}
        return { ok: Boolean(res && res.ok), status: (res && res.status) || 0, data };
      }
      const r = await fetch(url, { headers: { 'User-Agent': MB_USER_AGENT, 'Accept': 'application/json' } });
      const data = await r.json().catch(() => null);
      return { ok: r.ok, status: r.status, data };
    };
    const fetchMbJson = deps.fetchMbJson || defaultFetchMbJson;

    const politeMbRequest = async (url) => {
      for (let attempt = 0; attempt < 2; attempt++) {
        const waitMs = Math.max(0, minIntervalMs - (Date.now() - _mbLastRequestAt));
        if (waitMs > 0) await new Promise(r => setTimeout(r, waitMs));
        _mbLastRequestAt = Date.now();

        let res;
        try {
          res = await fetchMbJson(url);
        } catch (err) {
          if (attempt === 0) {
            await new Promise(r => setTimeout(r, retryDelayMs));
            continue;
          }
          return { busy: true, data: null };
        }
        const errMsg = String((res && res.data && res.data.error) || '');
        const isBusy = res && (res.status === 503 || res.status === 429 || /busy|rate limit|exceeding/i.test(errMsg));
        if (isBusy) {
          if (attempt === 0) {
            await new Promise(r => setTimeout(r, retryDelayMs));
            continue;
          }
          return { busy: true, data: null };
        }
        if (!res || !res.ok || !res.data) {
          return { busy: false, data: null };
        }
        return { busy: false, data: res.data };
      }
      return { busy: true, data: null };
    };

    const plan = buildSearchQueriesForAlbum(album);
    const localTracks = Array.isArray(album.tracks) ? album.tracks : [];
    const safeTitle = escapeLuceneTerm(plan.cleanTitle);
    const safeArtist = escapeLuceneTerm(plan.primaryArtist);
    if (!safeTitle) return { credits: [], hit: null, transientError: false, rateLimited: false };

    const luceneQueries = [];
    if (safeArtist) {
      luceneQueries.push(`release:"${safeTitle}" AND artist:"${safeArtist}"`);
    }
    luceneQueries.push(`release:"${safeTitle}"`);

    const triedReleaseIds = new Set();
    let hitRateLimit = false;

    let bestMetadataHit = null;
    const inspectCandidateReleases = async (scoredList) => {
      for (const item of scoredList.slice(0, 2)) {
        const mbid = String(item.mbRelease.id);
        if (triedReleaseIds.has(mbid)) continue;
        triedReleaseIds.add(mbid);

        const detailUrl = `https://musicbrainz.org/ws/2/release/${encodeURIComponent(mbid)}?inc=recordings+artist-rels+work-rels+recording-level-rels+work-level-rels+labels&fmt=json`;
        const dRes = await politeMbRequest(detailUrl);
        if (dRes.busy) {
          hitRateLimit = true;
          return 'rate_limited';
        }
        if (!dRes.data) continue;

        const extracted = extractMusicBrainzReleaseCredits(dRes.data, albumKey, localTracks);
        if (!extracted || !extracted.remoteTracks.length) continue;

        if (item.needsTrackVerification && localTracks.length > 0) {
          const overlap = computeTracklistOverlapCount(extracted.remoteTracks, localTracks);
          const minNeeded = (!item.artistMatched)
            ? (localTracks.length <= 2 ? 1 : Math.min(2, localTracks.length))
            : (localTracks.length >= 3 && item.forceTrackMinTwo ? 2 : 1);
          if (overlap < minNeeded) continue;
          if (!item.artistMatched && localTracks.length <= 2 && item.titleScore < 85) continue;
        }

        const labelInfos = Array.isArray(dRes.data['label-info']) ? dRes.data['label-info'] : [];
        const labelName = labelInfos.map(li => li && li.label && li.label.name).filter(Boolean).slice(0, 2).join(', ');
        const rawDate = String(dRes.data.date || item.mbRelease.date || '').trim();
        const yearMatch = /^(\d{4})/.exec(rawDate);
        const hitMeta = {
          mbid,
          title: dRes.data.title || item.cand.title,
          artist: item.relArtist,
          label: labelName || '',
          year: yearMatch ? Number(yearMatch[1]) : '',
        };
        if (!bestMetadataHit && (hitMeta.label || hitMeta.year)) {
          bestMetadataHit = hitMeta;
        }

        if (hasDeepCreditRole(extracted.credits)) {
          if (saveCreditsNative && albumKey) {
            const status = buildStatus ? buildStatus(album, albumKey, 'musicbrainz', extracted.credits.length) : null;
            await saveCreditsNative(extracted.credits, status ? [status] : []).catch(() => {});
          }
          return hitMeta ? { found: extracted.credits, hit: hitMeta } : null;
        }
      }
      return null;
    };

    for (const lq of luceneQueries) {
      const searchUrl = `https://musicbrainz.org/ws/2/release/?query=${encodeURIComponent(lq)}&fmt=json&limit=8`;
      const sRes = await politeMbRequest(searchUrl);
      if (sRes.busy) {
        hitRateLimit = true;
        break;
      }
      const rawRels = (sRes.data && Array.isArray(sRes.data.releases)) ? sRes.data.releases : [];
      if (!rawRels.length) continue;

      const scored = rawRels
        .map(rel => {
          if (!rel || !rel.id || Number(rel['track-count'] || 0) === 0) return null;
          if (/bootleg|pseudo-release/i.test(String(rel.status || ''))) return null;
          const relArtist = Array.isArray(rel['artist-credit'])
            ? rel['artist-credit'].map(ac => ac && (ac.name || (ac.artist && ac.artist.name))).filter(Boolean).join(', ')
            : '';
          const pseudoCand = {
            tidalId: rel.id,
            title: rel.title || '',
            artist: relArtist,
            numberOfTracks: Number(rel['track-count']) || 0,
            type: 'ALBUM',
          };
          const s = scoreTidalAlbumCandidate(pseudoCand, album);
          if (!s) return null;
          s.mbRelease = rel;
          s.relArtist = relArtist;
          s.score += Math.round(Number(rel.score || 0) * 0.15);
          return s;
        })
        .filter(Boolean)
        .sort((a, b) => b.score - a.score);

      const inspected = await inspectCandidateReleases(scored);
      if (inspected === 'rate_limited') break;
      if (inspected && inspected.found) {
        return { credits: inspected.found, hit: inspected.hit, transientError: false, rateLimited: false };
      }
    }

    // Track-based recording reverse lookup when release title queries miss (e.g. CJK compilation shorthand)
    if (!hitRateLimit && localTracks.length > 0 && !triedReleaseIds.size) {
      const cleanTr0 = normalizeTrackMatchKey(localTracks[0] && localTracks[0].title);
      const rawTr0 = String((localTracks[0] && localTracks[0].title) || '').trim();
      const recTerm = escapeLuceneTerm(rawTr0 || cleanTr0);
      if (recTerm && recTerm.length >= 2) {
        const recQueries = safeArtist
          ? [`recording:"${recTerm}" AND artist:"${safeArtist}"`]
          : [`recording:"${recTerm}"`];
        for (const rq of recQueries) {
          const recUrl = `https://musicbrainz.org/ws/2/recording/?query=${encodeURIComponent(rq)}&fmt=json&limit=6`;
          const rRes = await politeMbRequest(recUrl);
          if (rRes.busy) {
            hitRateLimit = true;
            break;
          }
          const recs = (rRes.data && Array.isArray(rRes.data.recordings)) ? rRes.data.recordings : [];
          const candMap = new Map();
          for (const rec of recs) {
            const rels = Array.isArray(rec.releases) ? rec.releases : [];
            for (const rel of rels) {
              if (!rel || !rel.id || !rel.title) continue;
              if (/bootleg|pseudo-release/i.test(String(rel.status || ''))) continue;
              const prev = candMap.get(rel.id);
              if (prev) {
                prev.score += 15;
              } else {
                const relArtist = Array.isArray(rel['artist-credit'])
                  ? rel['artist-credit'].map(ac => ac && (ac.name || (ac.artist && ac.artist.name))).filter(Boolean).join(', ')
                  : safeArtist;
                candMap.set(rel.id, {
                  cand: { tidalId: rel.id, title: rel.title, artist: relArtist, numberOfTracks: Number(rel['track-count']) || 0 },
                  mbRelease: rel,
                  relArtist,
                  score: 50,
                  titleScore: 60,
                  artistMatched: true,
                  hasLocalArtist: Boolean(safeArtist),
                  needsTrackVerification: true,
                  forceTrackMinTwo: localTracks.length >= 3,
                });
              }
            }
          }
          const revScored = Array.from(candMap.values()).sort((a, b) => b.score - a.score);
          const revOut = await inspectCandidateReleases(revScored);
          if (revOut === 'rate_limited') break;
          if (revOut && revOut.found) {
            return { credits: revOut.found, hit: revOut.hit, transientError: false, rateLimited: false };
          }
        }
      }
    }

    return {
      credits: [],
      hit: bestMetadataHit,
      transientError: hitRateLimit,
      rateLimited: hitRateLimit,
    };
  }

  async function enrichLocalAlbumFromWikiCredits(album, deps = {}) {
    if (!album || !album.title) {
      return { credits: [], hit: null, transientError: false, rateLimited: false };
    }
    const fetchWikiFn = deps.fetchWikiAlbumCreditsNative
      || (typeof window !== 'undefined' && window.electronAPI && typeof window.electronAPI.fetchWikiAlbumCreditsNative === 'function'
        ? window.electronAPI.fetchWikiAlbumCreditsNative.bind(window.electronAPI)
        : null);
    if (!fetchWikiFn) {
      return { credits: [], hit: null, transientError: false, rateLimited: false };
    }

    const albumKey = deps.albumKey || '';
    const saveCreditsNative = deps.saveCreditsNative
      || (typeof window !== 'undefined' && window.electronAPI && window.electronAPI.saveCreditsNative);
    const buildStatus = deps.buildAlbumStatusPayload
      || (typeof window !== 'undefined' && typeof window.buildAlbumStatusPayload === 'function' ? window.buildAlbumStatusPayload : null);
    const localTracks = Array.isArray(album.tracks) ? album.tracks : [];

    let res;
    try {
      res = await fetchWikiFn(String(album.title || ''), String(album.artist || ''));
    } catch (_) {
      return { credits: [], hit: null, transientError: true, rateLimited: false };
    }
    if (res && res.rateLimited) {
      return { credits: [], hit: null, transientError: true, rateLimited: true };
    }
    if (!res || !res.found || !Array.isArray(res.credits) || !res.credits.length) {
      return { credits: [], hit: null, transientError: false, rateLimited: false };
    }

    const remoteTracks = Array.isArray(res.tracks) ? res.tracks : [];
    if (localTracks.length > 0 && remoteTracks.length > 0) {
      const overlap = computeTracklistOverlapCount(remoteTracks, localTracks);
      if (overlap < 1 && localTracks.length > 1) {
        return { credits: [], hit: null, transientError: false, rateLimited: false };
      }
    }

    const remapped = mapRemoteCreditsToLocalTracks(res.credits, remoteTracks, localTracks, albumKey, 'wikipedia');
    if (!hasDeepCreditRole(remapped)) {
      return { credits: [], hit: null, transientError: false, rateLimited: false };
    }

    const hitMeta = {
      wikiTitle: res.wikiTitle || '',
      label: res.label || '',
      year: res.year || '',
    };
    if (saveCreditsNative && albumKey) {
      const status = buildStatus ? buildStatus(album, albumKey, 'wikipedia', remapped.length) : null;
      await saveCreditsNative(remapped, status ? [status] : []).catch(() => {});
    }
    return { credits: remapped, hit: hitMeta, transientError: false, rateLimited: false };
  }

  async function enrichLocalAlbumFromTrackCreditsFallback(album, deps = {}) {
    if (!album || !album.title || !Array.isArray(album.tracks) || !album.tracks.length) {
      return { credits: [], hit: null, transientError: false, rateLimited: false, source: null };
    }
    const fetchFn = deps.fetchCompilationTrackCreditsNative
      || (typeof window !== 'undefined' && window.electronAPI && typeof window.electronAPI.fetchCompilationTrackCreditsNative === 'function'
        ? window.electronAPI.fetchCompilationTrackCreditsNative.bind(window.electronAPI)
        : null);
    if (!fetchFn) {
      return { credits: [], hit: null, transientError: false, rateLimited: false, source: null };
    }

    const albumKey = deps.albumKey || '';
    const saveCreditsNative = deps.saveCreditsNative
      || (typeof window !== 'undefined' && window.electronAPI && window.electronAPI.saveCreditsNative);
    const buildStatus = deps.buildAlbumStatusPayload
      || (typeof window !== 'undefined' && typeof window.buildAlbumStatusPayload === 'function' ? window.buildAlbumStatusPayload : null);

    const reqTracks = album.tracks
      .filter(t => t && t.id && t.title)
      .slice(0, deps.maxTracks || 14)
      .map(t => ({
        id: String(t.id),
        title: String(t.title),
        artist: String(t.artist || album.artist || ''),
      }));
    if (!reqTracks.length) {
      return { credits: [], hit: null, transientError: false, rateLimited: false, source: null };
    }

    let res;
    try {
      res = await fetchFn({
        albumTitle: String(album.title || ''),
        albumArtist: String(album.artist || ''),
        tracks: reqTracks,
        maxTracks: deps.maxTracks || 14,
      });
    } catch (_) {
      return { credits: [], hit: null, transientError: true, rateLimited: false, source: null };
    }

    const rateLimited = Boolean(res && res.rateLimited);
    const rawList = (res && Array.isArray(res.credits)) ? res.credits : [];
    const mapped = rawList
      .filter(c => c && c.trackId && c.personName && c.role)
      .map(c => ({
        trackId: String(c.trackId),
        albumKey,
        personName: String(c.personName),
        role: String(c.role),
        roleRaw: String(c.roleRaw || ''),
        source: String(c.source || 'baidu'),
      }));

    if (!hasDeepCreditRole(mapped)) {
      return { credits: [], hit: null, transientError: rateLimited, rateLimited, source: null };
    }

    const domSource = mapped.find(c => DEEP_CREDIT_ROLES.has(c.role))?.source || 'baidu';
    if (saveCreditsNative && albumKey) {
      const status = buildStatus ? buildStatus(album, albumKey, domSource, mapped.length) : null;
      await saveCreditsNative(mapped, status ? [status] : []).catch(() => {});
    }
    return { credits: mapped, hit: null, transientError: false, rateLimited, source: domSource };
  }

  return {
    DEEP_CREDIT_ROLES,
    foldTraditionalToSimplified,
    isGenericOrUnknownArtist,
    stripTrailingDiscSuffix,
    stripLeadingArtistPrefixFromTitle,
    normalizeCjkNumeralsForMatch,
    cleanAlbumTitleForSearch,
    extractCoreWorkTitle,
    normalizeCreditMatchKey,
    normalizeTrackMatchKey,
    splitArtistTokens,
    collectAlbumLocalArtists,
    artistNamesCompatible,
    scoreTidalAlbumCandidate,
    computeTracklistOverlapCount,
    mapRemoteCreditsToLocalTracks,
    mapTidalCreditsToLocalTracks,
    hasDeepCreditRole,
    hasTidalDeepCredit,
    hasExternalDeepCredit,
    isFatalRateLimitError,
    buildSearchQueriesForAlbum,
    enrichLocalAlbumFromTidalCredits,
    normalizeMusicBrainzCreditRoles,
    extractMusicBrainzReleaseCredits,
    enrichLocalAlbumFromMusicBrainzCredits,
    enrichLocalAlbumFromWikiCredits,
    enrichLocalAlbumFromTrackCreditsFallback,
  };
});
