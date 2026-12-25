use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use serde::{Deserialize, Serialize};
use crate::credits::normalize_person_name;

/// (Traditional, Simplified) CJK character folding pairs for music title/artist matching.
const T2S_RAW_PAIRS: &[(char, char)] = &[
    ('亞', '亚'), ('偽', '伪'), ('傾', '倾'), ('僅', '仅'), ('儀', '仪'), ('億', '亿'),
    ('價', '价'), ('優', '优'), ('儲', '储'), ('兒', '儿'), ('兩', '两'), ('冊', '册'),
    ('寫', '写'), ('軍', '军'), ('農', '农'), ('準', '准'), ('涼', '凉'), ('減', '减'),
    ('幾', '几'), ('鳳', '凤'), ('凱', '凯'), ('別', '别'), ('刪', '删'), ('創', '创'),
    ('劇', '剧'), ('劉', '刘'), ('劍', '剑'), ('動', '动'), ('務', '务'), ('勝', '胜'),
    ('勞', '劳'), ('勢', '势'), ('勸', '劝'), ('區', '区'), ('醫', '医'), ('華', '华'),
    ('協', '协'), ('單', '单'), ('賣', '卖'), ('衛', '卫'), ('卻', '却'), ('廠', '厂'),
    ('歷', '历'), ('壓', '压'), ('厭', '厌'), ('厲', '厉'), ('參', '参'), ('雙', '双'),
    ('發', '发'), ('變', '变'), ('叢', '丛'), ('號', '号'), ('嘆', '叹'), ('聽', '听'),
    ('響', '响'), ('喚', '唤'), ('問', '问'), ('啟', '启'), ('噴', '喷'), ('國', '国'),
    ('圓', '圆'), ('圖', '图'), ('團', '团'), ('聖', '圣'), ('場', '场'), ('塊', '块'),
    ('堅', '坚'), ('塵', '尘'), ('壞', '坏'), ('聲', '声'), ('處', '处'), ('備', '备'),
    ('夠', '够'), ('夢', '梦'), ('奪', '夺'), ('奮', '奋'), ('獎', '奖'), ('奧', '奥'),
    ('裝', '装'), ('媽', '妈'), ('婦', '妇'), ('娛', '娱'), ('嬰', '婴'), ('學', '学'),
    ('寧', '宁'), ('實', '实'), ('寬', '宽'), ('寵', '宠'), ('寶', '宝'), ('對', '对'),
    ('導', '导'), ('尋', '寻'), ('將', '将'), ('專', '专'), ('爾', '尔'), ('屬', '属'),
    ('層', '层'), ('歲', '岁'), ('島', '岛'), ('嶺', '岭'), ('嵐', '岚'), ('巔', '巅'),
    ('幣', '币'), ('師', '师'), ('帶', '带'), ('幫', '帮'), ('廣', '广'), ('慶', '庆'),
    ('廳', '厅'), ('開', '开'), ('異', '异'), ('張', '张'), ('強', '强'), ('彈', '弹'),
    ('歸', '归'), ('當', '当'), ('錄', '录'), ('徹', '彻'), ('徑', '径'), ('從', '从'),
    ('復', '复'), ('憶', '忆'), ('懷', '怀'), ('態', '态'), ('總', '总'), ('戀', '恋'),
    ('恆', '恒'), ('惡', '恶'), ('驚', '惊'), ('愛', '爱'), ('憂', '忧'), ('應', '应'),
    ('戰', '战'), ('戲', '戏'), ('戶', '户'), ('掃', '扫'), ('揚', '扬'), ('換', '换'),
    ('揮', '挥'), ('損', '损'), ('搖', '摇'), ('擁', '拥'), ('擇', '择'), ('擊', '击'),
    ('擔', '担'), ('據', '据'), ('擠', '挤'), ('擬', '拟'), ('擴', '扩'), ('攝', '摄'),
    ('擺', '摆'), ('攜', '携'), ('敘', '叙'), ('敗', '败'), ('數', '数'), ('敵', '敌'),
    ('斷', '断'), ('無', '无'), ('舊', '旧'), ('時', '时'), ('曠', '旷'), ('書', '书'),
    ('會', '会'), ('東', '东'), ('極', '极'), ('構', '构'), ('標', '标'), ('樣', '样'),
    ('樹', '树'), ('橋', '桥'), ('機', '机'), ('權', '权'), ('歡', '欢'), ('歐', '欧'),
    ('殘', '残'), ('毀', '毁'), ('氣', '气'), ('漢', '汉'), ('湯', '汤'), ('溝', '沟'),
    ('溫', '温'), ('測', '测'), ('滅', '灭'), ('滿', '满'), ('潔', '洁'), ('潛', '潜'),
    ('澤', '泽'), ('濟', '济'), ('濤', '涛'), ('濃', '浓'), ('濱', '滨'), ('燈', '灯'),
    ('靈', '灵'), ('燦', '灿'), ('點', '点'), ('熱', '热'), ('燒', '烧'), ('營', '营'),
    ('爛', '烂'), ('爭', '争'), ('獨', '独'), ('獄', '狱'), ('獅', '狮'), ('現', '现'),
    ('環', '环'), ('電', '电'), ('畫', '画'), ('暢', '畅'), ('畢', '毕'), ('療', '疗'),
    ('盤', '盘'), ('盡', '尽'), ('監', '监'), ('睜', '睁'), ('確', '确'), ('碼', '码'),
    ('禮', '礼'), ('離', '离'), ('種', '种'), ('積', '积'), ('穩', '稳'), ('窮', '穷'),
    ('競', '竞'), ('筆', '笔'), ('簡', '简'), ('類', '类'), ('緊', '紧'), ('紅', '红'),
    ('純', '纯'), ('紛', '纷'), ('紙', '纸'), ('級', '级'), ('細', '细'), ('終', '终'),
    ('組', '组'), ('結', '结'), ('絕', '绝'), ('給', '给'), ('統', '统'), ('絲', '丝'),
    ('經', '经'), ('綠', '绿'), ('維', '维'), ('網', '网'), ('線', '线'), ('練', '练'),
    ('緣', '缘'), ('編', '编'), ('緩', '缓'), ('緬', '缅'), ('織', '织'), ('繞', '绕'),
    ('繪', '绘'), ('繼', '继'), ('續', '续'), ('羅', '罗'), ('義', '义'), ('習', '习'),
    ('聯', '联'), ('肅', '肃'), ('腦', '脑'), ('臉', '脸'), ('臨', '临'), ('與', '与'),
    ('興', '兴'), ('舉', '举'), ('艱', '艰'), ('藝', '艺'), ('藥', '药'), ('蘭', '兰'),
    ('虛', '虚'), ('虧', '亏'), ('術', '术'), ('補', '补'), ('製', '制'), ('複', '复'),
    ('見', '见'), ('規', '规'), ('視', '视'), ('覺', '觉'), ('覽', '览'), ('觀', '观'),
    ('觸', '触'), ('記', '记'), ('設', '设'), ('許', '许'), ('訴', '诉'), ('詞', '词'),
    ('試', '试'), ('詩', '诗'), ('話', '话'), ('該', '该'), ('詳', '详'), ('語', '语'),
    ('誤', '误'), ('說', '说'), ('誰', '谁'), ('調', '调'), ('談', '谈'), ('請', '请'),
    ('論', '论'), ('諸', '诸'), ('證', '证'), ('識', '识'), ('譜', '谱'), ('讓', '让'),
    ('讚', '赞'), ('負', '负'), ('財', '财'), ('貢', '贡'), ('貧', '贫'), ('貨', '货'),
    ('責', '责'), ('貴', '贵'), ('買', '买'), ('費', '费'), ('貼', '贴'), ('賀', '贺'),
    ('資', '资'), ('賞', '赏'), ('賠', '赔'), ('質', '质'), ('購', '购'), ('賽', '赛'),
    ('贊', '赞'), ('贏', '赢'), ('趕', '赶'), ('躍', '跃'), ('輕', '轻'), ('載', '载'),
    ('輪', '轮'), ('輸', '输'), ('轉', '转'), ('輝', '辉'), ('輩', '辈'), ('轟', '轰'),
    ('辭', '辞'), ('辯', '辩'), ('達', '达'), ('違', '违'), ('遙', '遥'), ('遠', '远'),
    ('適', '适'), ('遲', '迟'), ('選', '选'), ('遺', '遗'), ('還', '还'), ('邊', '边'),
    ('邏', '逻'), ('郵', '邮'), ('鄉', '乡'), ('針', '针'), ('銀', '银'), ('鋼', '钢'),
    ('錢', '钱'), ('錯', '错'), ('鎮', '镇'), ('鏡', '镜'), ('長', '长'), ('門', '门'),
    ('閉', '闭'), ('間', '间'), ('關', '关'), ('險', '险'), ('陰', '阴'), ('陳', '陈'),
    ('陸', '陆'), ('陽', '阳'), ('階', '阶'), ('際', '际'), ('隨', '随'), ('隱', '隐'),
    ('雖', '虽'), ('雜', '杂'), ('雞', '鸡'), ('難', '难'), ('雲', '云'), ('霧', '雾'),
    ('靜', '静'), ('頁', '页'), ('頂', '顶'), ('項', '项'), ('順', '顺'), ('須', '须'),
    ('頓', '顿'), ('預', '预'), ('領', '领'), ('題', '题'), ('顏', '颜'), ('願', '愿'),
    ('顧', '顾'), ('風', '风'), ('飛', '飞'), ('飯', '饭'), ('飲', '饮'), ('飾', '饰'),
    ('館', '馆'), ('馬', '马'), ('驅', '驱'), ('驗', '验'), ('體', '体'), ('髮', '发'),
    ('魚', '鱼'), ('鮮', '鲜'), ('鳥', '鸟'), ('鳴', '鸣'), ('鄧', '邓'), ('孫', '孙'),
    ('軒', '轩'), ('曉', '晓'), ('萬', '万'), ('趙', '赵'), ('黃', '黄'), ('謙', '谦'),
    ('瀧', '滝'), ('鬱', '郁'), ('韋', '韦'), ('楊', '杨'), ('緯', '纬'), ('嶽', '岳'),
    ('瑋', '玮'), ('騰', '腾'), ('賢', '贤'), ('謝', '谢'), ('鋒', '锋'), ('譚', '谭'),
    ('詠', '咏'), ('艷', '艳'), ('綺', '绮'), ('貞', '贞'), ('懸', '悬'), ('車', '车'),
    ('韻', '韵'), ('節', '节'), ('迴', '回'), ('繹', '绎'), ('櫻', '樱'), ('內', '内'),
    ('顯', '显'), ('閃', '闪'), ('爍', '烁'), ('蹟', '迹'), ('祕', '秘'), ('諾', '诺'),
    ('約', '约'), ('晝', '昼'), ('軌', '轨'), ('瑪', '玛'), ('貝', '贝'), ('頭', '头'),
    ('著', '着'), ('輯', '辑'), ('粵', '粤'), ('鐵', '铁'), ('淚', '泪'), ('喲', '哟'),
    ('嗎', '吗'), ('捲', '卷'), ('棲', '栖'), ('誇', '夸'), ('煩', '烦'), ('惱', '恼'),
    ('員', '员'), ('認', '认'), ('剛', '刚'), ('曖', '暧'), ('餓', '饿'), ('後', '后'),
    ('來', '来'), ('個', '个'), ('臺', '台'), ('裏', '里'), ('裡', '里'), ('麼', '么'),
    ('眾', '众'), ('夥', '伙'), ('麵', '面'), ('隻', '只'), ('採', '采'), ('遊', '游'),
    ('餘', '余'), ('鍾', '钟'), ('鐘', '钟'), ('葉', '叶'), ('蘇', '苏'), ('範', '范'),
    ('蕭', '萧'), ('蔣', '蒋'), ('藍', '蓝'), ('盧', '卢'), ('龐', '庞'), ('龔', '龚'),
    ('齊', '齐'), ('龍', '龙'), ('龜', '龟'), ('嚴', '严'), ('麗', '丽'), ('樂', '乐'),
    ('倫', '伦'), ('傳', '传'), ('傷', '伤'), ('傑', '杰'), ('榮', '荣'),
];

static T2S_SORTED: LazyLock<Vec<(char, char)>> = LazyLock::new(|| {
    let mut v = T2S_RAW_PAIRS.to_vec();
    v.sort_unstable_by_key(|&(trad, _)| trad);
    v.dedup_by_key(|pair| pair.0);
    v
});

/// Fold a single Traditional CJK char to Simplified in O(log N) with zero allocation.
#[inline]
pub fn fold_t2s_char(ch: char) -> char {
    if !('\u{4e00}'..='\u{9fff}').contains(&ch) {
        return ch;
    }
    let slice = &*T2S_SORTED;
    match slice.binary_search_by_key(&ch, |&(trad, _)| trad) {
        Ok(idx) => slice[idx].1,
        Err(_) => ch,
    }
}

/// Fold Traditional Chinese characters to Simplified for CJK search/matching.
pub fn fold_traditional_to_simplified(input: &str) -> String {
    if !input.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        return input.to_string();
    }
    input.chars().map(fold_t2s_char).collect()
}

/// Fold common Latin diacritics (e.g. Beyoncé -> beyonce, Sigur Rós -> sigur ros) and fullwidth ASCII.
#[inline]
pub fn fold_char_ascii_diacritic(ch: char) -> char {
    // Fullwidth ASCII variants (！..～ -> !..~)
    if ('\u{ff01}'..='\u{ff5e}').contains(&ch) {
        if let Some(c) = char::from_u32((ch as u32) - 0xfee0) {
            return c;
        }
    }
    if ch == '\u{3000}' {
        return ' ';
    }
    match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => 'A',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => 'C',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'Ð' | 'Ď' | 'Đ' => 'D',
        'ð' | 'ď' | 'đ' => 'd',
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => 'E',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => 'G',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'Ĥ' | 'Ħ' => 'H',
        'ĥ' | 'ħ' => 'h',
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => 'I',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'Ĵ' => 'J',
        'ĵ' => 'j',
        'Ķ' => 'K',
        'ķ' => 'k',
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => 'L',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => 'N',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => 'O',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'Ŕ' | 'Ŗ' | 'Ř' => 'R',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'Ś' | 'Ŝ' | 'Ş' | 'Š' => 'S',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ß' => 's',
        'Ţ' | 'Ť' | 'Ŧ' => 'T',
        'ţ' | 'ť' | 'ŧ' => 't',
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => 'U',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'Ŵ' => 'W',
        'ŵ' => 'w',
        'Ý' | 'Ÿ' | 'Ŷ' => 'Y',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'Ź' | 'Ż' | 'Ž' => 'Z',
        'ź' | 'ż' | 'ž' => 'z',
        // Ignore Unicode combining marks (NFKD leftovers)
        '\u{0300}'..='\u{036f}' => '\0',
        _ => ch,
    }
}

pub fn fold_latin_and_fullwidth(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = fold_char_ascii_diacritic(ch);
        if mapped != '\0' {
            out.push(mapped);
        }
    }
    out
}

pub fn is_generic_or_unknown_artist(artist: &str) -> bool {
    let s = artist.trim().to_lowercase();
    matches!(
        s.as_str(),
        "" | "unknown"
            | "unknown artist"
            | "unknown artists"
            | "unknown album"
            | "various"
            | "various artists"
            | "va"
            | "群星"
            | "合輯"
            | "未知藝術家"
            | "未知演出者"
            | "未知歌手"
            | "未知"
            | "undefined"
            | "null"
    )
}

#[inline]
pub fn is_cjk_char(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
        || ('\u{3040}'..='\u{30ff}').contains(&ch)
        || ('\u{ac00}'..='\u{d7af}').contains(&ch)
}

#[inline]
pub fn is_han_char(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

pub fn strip_trailing_disc_suffix(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    for marker in ["disc", "disk", "vol.", "vol", "part", "pt.", "pt", "cd"] {
        if let Some(pos) = lower.rfind(marker) {
            let after = lower[pos + marker.len()..].trim();
            if !after.is_empty() && after.len() <= 2 && after.chars().all(|c| c.is_ascii_digit()) {
                let before = &trimmed[..pos];
                let valid_sep = pos == 0
                    || before.chars().last().is_some_and(|c| {
                        c.is_whitespace()
                            || matches!(c, '-' | '–' | '—' | '·' | ':' | ',')
                            || is_han_char(c)
                    });
                if valid_sep {
                    let stem = before
                        .trim_end_matches(|c: char| {
                            c.is_whitespace() || matches!(c, '-' | '–' | '—' | '·' | ':' | ',')
                        })
                        .trim();
                    if stem.chars().count() >= 2 {
                        return stem.to_string();
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

pub fn normalize_cjk_numerals_for_match(input: &str) -> String {
    let mut folded = String::with_capacity(input.len());
    for ch in input.chars() {
        let mapped = match ch {
            '０'..='９' => char::from_u32(('0' as u32) + (ch as u32 - '０' as u32)).unwrap_or(ch),
            _ => ch,
        };
        folded.push(mapped);
    }
    folded
        .replace("二十週年", "20周年")
        .replace("二十周年", "20周年")
        .replace("二十年", "20年")
        .replace("廿週年", "20周年")
        .replace("廿周年", "20周年")
        .replace("廿年", "20年")
        .replace("十五週年", "15周年")
        .replace("十五周年", "15周年")
        .replace("十五年", "15年")
        .replace("十週年", "10周年")
        .replace("十周年", "10周年")
        .replace("十年", "10年")
        .replace("五週年", "5周年")
        .replace("五周年", "5周年")
        .replace("五年", "5年")
        .replace("精選 III", "精選3")
        .replace("精選III", "精選3")
        .replace("精選三", "精選3")
        .replace("精选 III", "精选3")
        .replace("精选III", "精选3")
        .replace("精选三", "精选3")
        .replace("精選 II", "精選2")
        .replace("精選II", "精選2")
        .replace("精選二", "精選2")
        .replace("精选 II", "精选2")
        .replace("精选II", "精选2")
        .replace("精选二", "精选2")
        .replace("精選 I", "精選1")
        .replace("精選I", "精選1")
        .replace("精選一", "精選1")
        .replace("精选 I", "精选1")
        .replace("精选I", "精选1")
        .replace("精选一", "精选1")
}

fn strip_matched_brackets(input: &str, only_if_edition: bool) -> String {
    const EDITION_KEYWORDS: &[&str] = &[
        "deluxe", "remaster", "anniversary", "special", "expanded", "live", "mono", "stereo",
        "hi-res", "hires", "lossless", "24bit", "24 bit", "16bit", "16 bit", "dsd", "sacd",
        "xrcd", "hdcd", "hqcd", "flac", "wav", "aiff", "alac", "ape", "dsf", "dff", "mqa",
        "disc", "cd", "edition", "bonus", "mix", "arr.", "arranged", "初回", "限定", "通常",
        "豪華", "精裝", "台壓", "台版", "港版", "日版", "預購", "慶功", "影音", "限量",
    ];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_pos) = rest.find(['(', '[', '【', '（']) {
        out.push_str(&rest[..open_pos]);
        let open_ch = rest[open_pos..].chars().next().unwrap();
        let close_ch = match open_ch {
            '(' => ')',
            '[' => ']',
            '【' => '】',
            _ => '）',
        };
        let after_open = &rest[open_pos + open_ch.len_utf8()..];
        if let Some(close_pos) = after_open.find(close_ch) {
            let inner = &after_open[..close_pos];
            let inner_l = inner.trim().to_lowercase();
            let should_strip = if !only_if_edition {
                true
            } else {
                inner_l.is_empty()
                    || EDITION_KEYWORDS.iter().any(|k| inner_l.contains(k))
                    || (open_ch == '(' && inner_l.len() <= 2 && inner_l.chars().all(|c| c.is_ascii_digit()))
            };
            if should_strip {
                out.push(' ');
            } else {
                out.push(open_ch);
                out.push_str(inner);
                out.push(close_ch);
            }
            rest = &after_open[close_pos + close_ch.len_utf8()..];
        } else {
            out.push_str(&rest[open_pos..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn strip_dash_edition_tail(input: &str) -> String {
    let lower = input.to_lowercase();
    for sep in [" - ", " – ", " — ", "- ", " –", " —"] {
        let mut start = 0usize;
        while let Some(rel) = lower[start..].find(sep) {
            let abs = start + rel;
            let tail = lower[abs + sep.len()..].trim();
            let mut tail_words = tail.split_whitespace();
            let first = tail_words.next().unwrap_or("");
            let second = tail_words.next().unwrap_or("");
            let is_year_prefix = first.len() == 4 && first.chars().all(|c| c.is_ascii_digit());
            let target = if is_year_prefix { second } else { first };
            if matches!(
                target,
                "deluxe"
                    | "remaster"
                    | "remastered"
                    | "anniversary"
                    | "expanded"
                    | "ep"
                    | "single"
                    | "remix"
                    | "mix"
                    | "edit"
                    | "version"
                    | "live"
                    | "acoustic"
                    | "mono"
                    | "stereo"
                    | "radio"
                    | "instrumental"
                    | "demo"
                    | "karaoke"
                    | "cover"
            ) || target.starts_with("remaster")
                || target.starts_with("remix")
                || target.starts_with("bonus")
                || (first == "special" && second == "edition")
            {
                let stem = input[..abs].trim();
                if !stem.is_empty() {
                    return stem.to_string();
                }
            }
            start = abs + sep.len();
        }
    }
    input.to_string()
}

pub fn clean_album_title_for_search(title: &str) -> String {
    let raw = title.trim();
    if raw.is_empty() {
        return String::new();
    }
    let mut s = raw.to_string();
    // Strip leading year prefix "1999 - " or catalog prefix "019. " / "001 "
    let bytes = s.as_bytes();
    let mut digit_end = 0usize;
    while digit_end < bytes.len() && digit_end < 4 && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if (2..=4).contains(&digit_end) && digit_end < bytes.len() {
        let after = &s[digit_end..];
        let trimmed_after = after.trim_start();
        if let Some(first_ch) = trimmed_after.chars().next() {
            if matches!(first_ch, '.' | '-' | '–' | '—' | '·' | '_' | '、') {
                let rest = trimmed_after[first_ch.len_utf8()..]
                    .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '.' | '-' | '–' | '—' | '·' | '_' | '、'));
                if rest.chars().count() >= 2 {
                    s = rest.to_string();
                }
            } else if digit_end == 3 && after.starts_with(' ') {
                let rest = after.trim();
                if rest.chars().count() >= 2 {
                    s = rest.to_string();
                }
            }
        }
    }

    for marker in ["音響二十要", "專測"] {
        if let Some(idx) = s.find(marker) {
            let prefix = s[..idx].trim();
            if prefix.chars().count() >= 2 {
                s = prefix.to_string();
            }
        }
    }

    s = strip_matched_brackets(&s, true);
    s = strip_dash_edition_tail(&s);
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s = strip_trailing_disc_suffix(&s);
    if s.is_empty() {
        raw.to_string()
    } else {
        s
    }
}

pub fn strip_leading_artist_prefix_from_title(title: &str, artist: &str) -> String {
    let t = title.trim();
    let a = artist.trim();
    if t.is_empty() || a.is_empty() || t.chars().count() < 4 || a.chars().count() < 2 {
        return String::new();
    }
    let tl = t.to_lowercase();
    let al = a.to_lowercase();
    if !tl.starts_with(&al) || t.len() <= a.len() {
        return String::new();
    }
    // Slice safely by character count of prefix
    let a_chars = a.chars().count();
    let after: String = t.chars().skip(a_chars).collect();
    let mut rem = after
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '：' | '·' | '/'))
        .trim();
    if let Some(stripped) = rem.strip_prefix('的') {
        if stripped.trim().chars().count() >= 3 {
            rem = stripped.trim();
        }
    }
    let generic = matches!(
        rem,
        "專輯" | "专辑" | "精選" | "精选" | "合輯" | "合集" | "精選集" | "精选集" | "精選輯" | "精选辑" | "歌集"
    );
    if rem.chars().count() >= 2 && !generic {
        rem.to_string()
    } else {
        String::new()
    }
}

pub fn extract_core_work_title(clean_title: &str) -> String {
    let t = clean_title.trim();
    if t.is_empty() {
        return String::new();
    }
    let mut stripped = t.to_string();
    // A year in brackets at the end
    if let Some((name, inside)) = t.strip_suffix(')').and_then(|t| t.rsplit_once('(')) {
        if inside.len() == 4 && inside.chars().all(|c| c.is_ascii_digit()) {
            stripped = name.trim().to_string();
        }
    }
    for sep in [": ", "： ", "：", ":", " - ", " – ", " — "] {
        if let Some((lhs, rhs)) = stripped.split_once(sep) {
            let lhs_c = lhs.trim().chars().count();
            let rhs_t = rhs.trim();
            if (2..=40).contains(&lhs_c) && rhs_t.chars().count() >= 3 {
                return rhs_t.to_string();
            }
        }
    }
    if stripped != t {
        stripped
    } else {
        String::new()
    }
}

pub fn normalize_credit_match_key(input: &str, strip_parens: bool, fold_cjk: bool) -> String {
    let mut s = fold_latin_and_fullwidth(input);
    if strip_parens {
        s = strip_matched_brackets(&s, false);
        s = strip_dash_edition_tail(&s);
        s = strip_trailing_disc_suffix(&s);
    }
    s = s.to_lowercase();
    if fold_cjk {
        s = fold_traditional_to_simplified(&normalize_cjk_numerals_for_match(&s));
    }
    let mut cleaned = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            cleaned.push(ch);
            prev_space = false;
        } else if !prev_space {
            cleaned.push(' ');
            prev_space = true;
        }
    }
    cleaned.trim().to_string()
}

pub fn normalize_track_match_key(title: &str) -> String {
    let mut s = fold_latin_and_fullwidth(title).to_lowercase();
    s = strip_matched_brackets(&s, false);
    // Strip trailing feat./ft./featuring/with/vs./pres.
    for kw in [" feat.", " feat ", " ft.", " ft ", " featuring ", " with ", " vs.", " vs ", " pres.", " pres "] {
        if let Some(pos) = s.find(kw) {
            s.truncate(pos);
        }
    }
    s = strip_dash_edition_tail(&s);
    s = fold_traditional_to_simplified(&s);
    let mut cleaned = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            cleaned.push(ch);
            prev_space = false;
        } else if !prev_space {
            cleaned.push(' ');
            prev_space = true;
        }
    }
    cleaned.trim().to_string()
}

pub fn split_artist_tokens(raw_artist: &str) -> Vec<String> {
    let raw = raw_artist.trim();
    if raw.is_empty() || is_generic_or_unknown_artist(raw) {
        return Vec::new();
    }
    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    let mut push_tok = |tok: &str| {
        let n = normalize_credit_match_key(tok, false, true);
        if !n.is_empty() && !is_generic_or_unknown_artist(&n) && seen.insert(n.clone()) {
            tokens.push(n);
        }
    };
    push_tok(raw);

    let mut cur = String::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if matches!(ch, ',' | ';' | '&' | '/' | '、' | '|' | '｜' | '+' | '＆' | '／') {
            push_tok(&cur);
            cur.clear();
            i += 1;
            continue;
        }
        if matches!(ch, '-' | '–' | '—') && chars.get(i + 1).is_some_and(|c| c.is_whitespace()) {
            push_tok(&cur);
            cur.clear();
            i += 1;
            continue;
        }
        let rest: String = chars[i..].iter().collect();
        let rest_l = rest.to_lowercase();
        let sep_kw = ["feat.", "feat ", "ft.", "ft ", "featuring ", "with ", "vs.", "vs "]
            .iter()
            .find(|kw| {
                rest_l.starts_with(*kw)
                    && (i == 0 || chars[i - 1].is_whitespace())
            });
        if let Some(kw) = sep_kw {
            push_tok(&cur);
            cur.clear();
            i += kw.chars().count();
            continue;
        }
        cur.push(ch);
        i += 1;
    }
    push_tok(&cur);
    tokens
}

pub fn artist_tokens_compatible(cand_artist: &str, local_artists: &[String]) -> (bool, bool, bool) {
    let cand_tokens = split_artist_tokens(cand_artist);
    let mut local_tokens = Vec::new();
    let mut seen_tok = HashSet::new();
    for raw in local_artists {
        for tok in split_artist_tokens(raw) {
            if seen_tok.insert(tok.clone()) {
                local_tokens.push(tok);
            }
        }
    }
    if local_tokens.is_empty() {
        return (false, false, false);
    }
    if cand_tokens.is_empty() {
        return (false, false, true);
    }

    let cand_joined = normalize_credit_match_key(cand_artist, false, true);
    let cand_no_space: String = cand_joined.chars().filter(|c| !c.is_whitespace()).collect();
    let mut partial_match = false;

    for lt in &local_tokens {
        let lt_no_space: String = lt.chars().filter(|c| !c.is_whitespace()).collect();
        for ct in &cand_tokens {
            let ct_no_space: String = ct.chars().filter(|c| !c.is_whitespace()).collect();
            if lt == ct || (!lt_no_space.is_empty() && lt_no_space == ct_no_space) {
                return (true, true, true);
            }
            let (shorter, longer) = if lt.len() <= ct.len() { (lt, ct) } else { (ct, lt) };
            if shorter.chars().count() >= 2 {
                let has_cjk = shorter.chars().any(is_cjk_char);
                if has_cjk && longer.contains(shorter.as_str()) {
                    partial_match = true;
                } else if !has_cjk
                    && (longer.starts_with(&format!("{} ", shorter))
                        || longer.ends_with(&format!(" {}", shorter))
                        || longer.contains(&format!(" {} ", shorter)))
                {
                    partial_match = true;
                }
            }
        }
        if !cand_no_space.is_empty() && cand_no_space == lt_no_space {
            return (true, true, true);
        }
    }

    (partial_match, false, true)
}

pub fn has_spoof_edition_keyword(title: &str) -> bool {
    let lower = title.to_lowercase();
    [
        "karaoke",
        "tribute",
        "instrumental version",
        "made famous by",
        "cover version",
        "backing track",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

#[derive(Debug, Clone)]
pub struct AlbumCandidateStub {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub number_of_tracks: usize,
    pub album_type: String,
}

#[derive(Debug, Clone)]
pub struct AlbumCandidateScore {
    pub score: i32,
    pub title_score: i32,
    pub artist_matched: bool,
    pub has_local_artist: bool,
    pub count_diff: usize,
    pub needs_track_verification: bool,
}

pub fn score_album_candidate(
    cand: &AlbumCandidateStub,
    album_title: &str,
    local_artists: &[String],
    src_track_count: usize,
) -> Option<AlbumCandidateScore> {
    if cand.id.trim().is_empty() || album_title.trim().is_empty() {
        return None;
    }

    let clean_src = clean_album_title_for_search(album_title);
    let clean_cand = clean_album_title_for_search(&cand.title);
    let st = normalize_credit_match_key(&clean_src, true, true);
    let ct = normalize_credit_match_key(&clean_cand, true, true);
    if st.is_empty() || ct.is_empty() {
        return None;
    }
    let st_compact: String = st.chars().filter(|c| !c.is_whitespace()).collect();
    let ct_compact: String = ct.chars().filter(|c| !c.is_whitespace()).collect();

    let mut title_score: i32 = 0;
    if st == ct {
        title_score = 100;
    } else if !st_compact.is_empty() && st_compact == ct_compact {
        title_score = 94;
    } else if ct.contains(&st) || st.contains(&ct) {
        let min_l = ct.chars().count().min(st.chars().count()) as f64;
        let max_l = ct.chars().count().max(st.chars().count()) as f64;
        let ratio = min_l / max_l.max(1.0);
        if ratio >= 0.45 {
            title_score = (60.0 + ratio * 30.0).round() as i32;
        }
    } else if ct_compact.contains(&st_compact) || st_compact.contains(&ct_compact) {
        let min_l = ct_compact.chars().count().min(st_compact.chars().count()) as f64;
        let max_l = ct_compact.chars().count().max(st_compact.chars().count()) as f64;
        let ratio = min_l / max_l.max(1.0);
        if ratio >= 0.50 {
            title_score = (58.0 + ratio * 28.0).round() as i32;
        }
    }

    if title_score == 0 {
        return None;
    }

    if has_spoof_edition_keyword(&cand.title) && !has_spoof_edition_keyword(album_title) {
        title_score -= 55;
    }
    if title_score < 45 {
        return None;
    }

    let (artist_matched, artist_exact, has_local_artist) =
        artist_tokens_compatible(&cand.artist, local_artists);
    let artist_score = if artist_exact {
        80
    } else if artist_matched {
        58
    } else if !has_local_artist {
        15
    } else {
        0
    };

    let cand_track_count = cand.number_of_tracks;
    let count_diff = if src_track_count > 0 && cand_track_count > 0 {
        src_track_count.abs_diff(cand_track_count)
    } else {
        0
    };
    let count_score = if src_track_count > 0 && cand_track_count > 0 {
        if count_diff == 0 {
            35
        } else if count_diff <= 2 {
            24
        } else if cand_track_count > src_track_count && count_diff <= 12 {
            8
        } else if src_track_count > cand_track_count && count_diff <= 12 {
            4
        } else {
            -12
        }
    } else {
        0
    };

    let type_bonus = if src_track_count >= 4 && cand.album_type.eq_ignore_ascii_case("SINGLE") {
        -25
    } else {
        0
    };

    let raw_src_norm = normalize_credit_match_key(album_title, false, true);
    let raw_cand_norm = normalize_credit_match_key(&cand.title, false, true);
    let edition_bonus = if !raw_src_norm.is_empty() && raw_src_norm == raw_cand_norm {
        10
    } else {
        0
    };

    Some(AlbumCandidateScore {
        score: title_score + artist_score + count_score + type_bonus + edition_bonus,
        title_score,
        artist_matched,
        has_local_artist,
        count_diff,
        needs_track_verification: !artist_matched || count_diff > 2,
    })
}

#[derive(Debug, Clone)]
pub struct MatchTrackRef {
    pub id: String,
    pub title: String,
    pub track_number: u32,
    pub disc_number: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawRemoteCredit {
    #[serde(default)]
    pub track_id: String,
    pub person_name: String,
    pub role: String,
    #[serde(default)]
    pub role_raw: String,
    #[serde(default)]
    pub source: String,
}

pub fn compute_tracklist_overlap_count(
    remote_titles: &[String],
    local_titles: &[String],
) -> usize {
    if remote_titles.is_empty() || local_titles.is_empty() {
        return 0;
    }
    let mut local_keys = HashSet::new();
    let mut local_compacts = Vec::new();
    for lt in local_titles {
        let k = normalize_track_match_key(lt);
        if !k.is_empty() {
            let compact: String = k.chars().filter(|c| !c.is_whitespace()).collect();
            local_keys.insert(k);
            local_compacts.push(compact);
        }
    }
    if local_keys.is_empty() {
        return 0;
    }

    let mut overlap = 0usize;
    let mut matched_local = HashSet::new();
    for rt in remote_titles {
        let tk = normalize_track_match_key(rt);
        if tk.is_empty() {
            continue;
        }
        if local_keys.contains(&tk) {
            if matched_local.insert(tk) {
                overlap += 1;
            }
            continue;
        }
        let tk_compact: String = tk.chars().filter(|c| !c.is_whitespace()).collect();
        if tk_compact.chars().count() >= 2 {
            if let Some(hit) = local_compacts.iter().find(|lk| {
                *lk == &tk_compact
                    || (lk.chars().count() >= 3
                        && (lk.contains(&tk_compact) || tk_compact.contains(lk.as_str())))
            }) {
                if matched_local.insert(hit.clone()) {
                    overlap += 1;
                }
            }
        }
    }
    overlap
}

pub fn map_remote_credits_to_local_tracks(
    remote_credits: &[RawRemoteCredit],
    remote_tracks: &[MatchTrackRef],
    local_tracks: &[MatchTrackRef],
    album_key: &str,
    default_source: &str,
) -> Vec<crate::credits::CreditRecord> {
    let mut remote_to_local: HashMap<String, String> = HashMap::new();
    let mut local_by_key: HashMap<String, Vec<&MatchTrackRef>> = HashMap::new();
    let mut local_by_compact: HashMap<String, Vec<&MatchTrackRef>> = HashMap::new();
    let mut local_by_disc_track: HashMap<(u32, u32), &MatchTrackRef> = HashMap::new();
    let mut used_local_ids: HashSet<String> = HashSet::new();

    for (idx, lt) in local_tracks.iter().enumerate() {
        if lt.id.is_empty() {
            continue;
        }
        let k = normalize_track_match_key(&lt.title);
        if !k.is_empty() {
            local_by_key.entry(k.clone()).or_default().push(lt);
            let compact: String = k.chars().filter(|c| !c.is_whitespace()).collect();
            if !compact.is_empty() {
                local_by_compact.entry(compact).or_default().push(lt);
            }
        }
        let disc = if lt.disc_number > 0 { lt.disc_number } else { 1 };
        let tnum = if lt.track_number > 0 {
            lt.track_number
        } else {
            (idx + 1) as u32
        };
        local_by_disc_track.entry((disc, tnum)).or_insert(lt);
    }

    let pick_unused = |list: Option<&Vec<&MatchTrackRef>>, used: &HashSet<String>| -> Option<String> {
        let list = list?;
        list.iter()
            .find(|lt| !used.contains(&lt.id))
            .or_else(|| list.first())
            .map(|lt| lt.id.clone())
    };

    let same_length = !remote_tracks.is_empty() && remote_tracks.len() == local_tracks.len();
    let mut unmatched_remotes: Vec<(usize, &MatchTrackRef)> = Vec::new();

    for (i, tt) in remote_tracks.iter().enumerate() {
        if tt.id.is_empty() {
            continue;
        }
        let tk = normalize_track_match_key(&tt.title);
        let mut matched_id = if !tk.is_empty() {
            pick_unused(local_by_key.get(&tk), &used_local_ids)
        } else {
            None
        };

        if matched_id.is_none() && !tk.is_empty() {
            let tk_compact: String = tk.chars().filter(|c| !c.is_whitespace()).collect();
            if tk_compact.chars().count() >= 2 {
                matched_id = pick_unused(local_by_compact.get(&tk_compact), &used_local_ids);
                if matched_id.is_none() && tk_compact.chars().count() >= 3 {
                    for (lc, list) in &local_by_compact {
                        if lc.chars().count() >= 3
                            && (lc.contains(&tk_compact) || tk_compact.contains(lc.as_str()))
                        {
                            matched_id = pick_unused(Some(list), &used_local_ids);
                            if matched_id.is_some() {
                                break;
                            }
                        }
                    }
                }
            }
        }

        if let Some(lid) = matched_id {
            used_local_ids.insert(lid.clone());
            remote_to_local.insert(tt.id.clone(), lid);
        } else {
            unmatched_remotes.push((i, tt));
        }
    }

    for (i, tt) in unmatched_remotes {
        let disc = if tt.disc_number > 0 { tt.disc_number } else { 1 };
        let tnum = if tt.track_number > 0 {
            tt.track_number
        } else {
            (i + 1) as u32
        };
        let dt_hit = local_by_disc_track.get(&(disc, tnum)).copied();
        let fallback_id = if let Some(hit) = dt_hit {
            if !used_local_ids.contains(&hit.id)
                && (same_length
                    || local_tracks
                        .iter()
                        .any(|lt| (if lt.disc_number > 0 { lt.disc_number } else { 1 }) == disc))
            {
                Some(hit.id.clone())
            } else {
                None
            }
        } else {
            None
        }
        .or_else(|| {
            if same_length {
                local_tracks
                    .get(i)
                    .filter(|lt| !lt.id.is_empty() && !used_local_ids.contains(&lt.id))
                    .map(|lt| lt.id.clone())
            } else {
                None
            }
        });

        if let Some(lid) = fallback_id {
            used_local_ids.insert(lid.clone());
            remote_to_local.insert(tt.id.clone(), lid);
        }
    }

    let now = crate::credits::now_unix_secs();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in remote_credits {
        if c.person_name.trim().is_empty() || c.role.trim().is_empty() {
            continue;
        }
        let person_norm = normalize_person_name(&c.person_name);
        if person_norm.is_empty() {
            continue;
        }
        let local_track_id = if !c.track_id.is_empty() {
            remote_to_local.get(&c.track_id).cloned().unwrap_or_default()
        } else {
            String::new()
        };
        let src = if c.source.trim().is_empty() {
            default_source.to_string()
        } else {
            c.source.trim().to_string()
        };
        let key = format!(
            "{}||{}||{}||{}",
            local_track_id,
            normalize_credit_match_key(&c.person_name, false, false),
            c.role,
            src
        );
        if !seen.insert(key) {
            continue;
        }
        out.push(crate::credits::CreditRecord {
            track_id: local_track_id,
            album_key: album_key.to_string(),
            person_name: c.person_name.trim().to_string(),
            person_norm,
            role: c.role.trim().to_string(),
            role_raw: c.role_raw.trim().to_string(),
            source: src,
            updated_at: now,
        });
    }
    out
}

pub fn build_search_queries_for_album(album_title: &str, primary_artist_raw: &str) -> (String, String, Vec<String>) {
    let clean_title = clean_album_title_for_search(album_title);
    let core_title = extract_core_work_title(&clean_title);
    let primary_artist = split_artist_tokens(primary_artist_raw)
        .into_iter()
        .next()
        .and_then(|_| {
            // Keep original casing of the first artist clause before separators
            let first = primary_artist_raw
                .split([',', ';', '&', '/', '、', '|', '｜'])
                .next()
                .unwrap_or("")
                .trim();
            if first.is_empty() || is_generic_or_unknown_artist(first) {
                None
            } else {
                Some(first.to_string())
            }
        })
        .unwrap_or_default();

    let mut queries = Vec::new();
    let mut seen = HashSet::new();
    let mut push_q = |q: &str| {
        let t = q.split_whitespace().collect::<Vec<_>>().join(" ");
        if !t.is_empty() && seen.insert(t.to_lowercase()) {
            queries.push(t);
        }
    };

    if !clean_title.is_empty() && !primary_artist.is_empty() {
        push_q(&format!("{} {}", clean_title, primary_artist));
    }
    if !clean_title.is_empty() {
        push_q(&clean_title);
    }

    let stripped_artist_title = strip_leading_artist_prefix_from_title(&clean_title, &primary_artist);
    if !stripped_artist_title.is_empty() {
        if !primary_artist.is_empty() {
            push_q(&format!("{} {}", stripped_artist_title, primary_artist));
        }
        push_q(&stripped_artist_title);
        let simp_stripped = fold_traditional_to_simplified(&stripped_artist_title);
        if !simp_stripped.is_empty() {
            if !primary_artist.is_empty() {
                push_q(&format!("{} {}", simp_stripped, fold_traditional_to_simplified(&primary_artist)));
            }
            push_q(&simp_stripped);
        }
    }

    // Bilingual split title variants (e.g. "Bach Mania「發燒巴哈」")
    if let Some(open) = clean_title.find(['「', '《']) {
        let open_ch = clean_title[open..].chars().next().unwrap();
        let close_ch = if open_ch == '「' { '」' } else { '》' };
        let after = &clean_title[open + open_ch.len_utf8()..];
        if let Some(close_rel) = after.find(close_ch) {
            let inner = after[..close_rel].trim();
            let outer = format!(
                "{} {}",
                clean_title[..open].trim(),
                after[close_rel + close_ch.len_utf8()..].trim()
            )
            .trim()
            .to_string();
            if outer.chars().count() >= 2 {
                if !primary_artist.is_empty() {
                    push_q(&format!("{} {}", outer, primary_artist));
                }
                push_q(&outer);
            }
            if !inner.is_empty() {
                if !primary_artist.is_empty() {
                    push_q(&format!("{} {}", inner, primary_artist));
                }
                push_q(inner);
            }
        }
    }

    if clean_title.chars().any(is_han_char) && clean_title.chars().any(|c| c.is_ascii_alphabetic()) {
        let mut cjk_parts = Vec::new();
        let mut lat_parts = Vec::new();
        for tok in clean_title.split_whitespace() {
            let has_han = tok.chars().any(is_han_char);
            let has_lat = tok.chars().any(|c| c.is_ascii_alphabetic());
            if has_han && !has_lat {
                cjk_parts.push(tok);
            } else if has_lat && !has_han {
                lat_parts.push(tok);
            }
        }
        let cjk_part = cjk_parts.join(" ");
        let lat_part = lat_parts.join(" ");
        if !cjk_part.is_empty() {
            if !primary_artist.is_empty() {
                push_q(&format!("{} {}", cjk_part, primary_artist));
            }
            push_q(&cjk_part);
        }
        if lat_part.chars().count() >= 3 {
            if !primary_artist.is_empty() {
                push_q(&format!("{} {}", lat_part, primary_artist));
            }
            push_q(&lat_part);
        }
    }

    let simp_title = fold_traditional_to_simplified(&clean_title);
    let simp_artist = fold_traditional_to_simplified(&primary_artist);
    if !simp_title.is_empty() && !simp_artist.is_empty() {
        push_q(&format!("{} {}", simp_title, simp_artist));
    }
    if !simp_title.is_empty() {
        push_q(&simp_title);
    }
    if !core_title.is_empty() {
        if !primary_artist.is_empty() {
            push_q(&format!("{} {}", core_title, primary_artist));
        }
        push_q(&core_title);
    }

    (clean_title, primary_artist, queries)
}

pub fn normalize_musicbrainz_credit_roles(raw_type: &str, attributes: &[String]) -> Vec<&'static str> {
    let t = raw_type.trim().to_lowercase();
    if t.is_empty()
        || t.contains("photograph")
        || t.contains("artwork")
        || t.contains("design")
        || t.contains("liner notes")
        || t.contains("copyright")
        || t.contains("publish")
        || t.contains("license")
        || t.contains("tribute")
        || t.contains("compiler")
        || t == "performance"
    {
        return Vec::new();
    }

    let attr_lower = attributes
        .iter()
        .map(|a| a.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    if t == "composer" || t.contains("compos") || t == "writer" || t.contains("songwriter") {
        return vec!["composer"];
    }
    if t == "lyricist" || t.contains("lyric") || t == "librettist" || t == "translator" {
        return vec!["lyricist"];
    }
    if t.contains("arrang") || t.contains("orchestrat") {
        return vec!["arranger"];
    }
    if t.contains("produc") {
        return vec!["producer"];
    }
    if t.contains("mix")
        || t.contains("master")
        || t.contains("engineer")
        || matches!(t.as_str(), "recording" | "audio" | "balance" | "sound" | "editing")
    {
        return vec!["engineer"];
    }
    if t == "vocal" || t == "lead vocals" {
        return if attr_lower.contains("background") || attr_lower.contains("choir") {
            vec!["musician"]
        } else {
            vec!["artist"]
        };
    }
    if t.contains("instrument")
        || t.contains("performer")
        || t.contains("conductor")
        || t.contains("orchestra")
        || t.contains("chorus master")
        || t == "programming"
        || t == "remixer"
    {
        return vec!["musician"];
    }
    Vec::new()
}

pub fn extract_musicbrainz_release_credits(
    mb_release: &serde_json::Value,
    album_key: &str,
    local_tracks: &[MatchTrackRef],
) -> (Vec<crate::credits::CreditRecord>, Vec<MatchTrackRef>) {
    let mut remote_tracks = Vec::new();
    let mut raw_credits = Vec::new();

    let mut push_rel = |rel: &serde_json::Value, track_id: &str| {
        let Some(person_name) = rel
            .get("artist")
            .and_then(|a| a.get("name"))
            .and_then(|n| n.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let raw_type = rel.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let attrs: Vec<String> = rel
            .get("attributes")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(str::to_string))
            .collect();
        let roles = normalize_musicbrainz_credit_roles(raw_type, &attrs);
        if roles.is_empty() {
            return;
        }
        let attr_text = attrs
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let role_raw = if attr_text.is_empty() {
            raw_type.to_string()
        } else {
            format!("{} ({})", raw_type, attr_text).trim().to_string()
        };
        for role in roles {
            raw_credits.push(RawRemoteCredit {
                track_id: track_id.to_string(),
                person_name: person_name.to_string(),
                role: role.to_string(),
                role_raw: role_raw.clone(),
                source: "musicbrainz".to_string(),
            });
        }
    };

    if let Some(rels) = mb_release.get("relations").and_then(|v| v.as_array()) {
        for rel in rels {
            push_rel(rel, "");
        }
    }

    if let Some(media_list) = mb_release.get("media").and_then(|v| v.as_array()) {
        for (m_idx, med) in media_list.iter().enumerate() {
            let disc_number = med
                .get("position")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .unwrap_or((m_idx + 1) as u32);
            if let Some(tracks) = med.get("tracks").and_then(|v| v.as_array()) {
                for (t_idx, tr) in tracks.iter().enumerate() {
                    let tr_id_part = tr
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            format!(
                                "{}_{}",
                                disc_number,
                                tr.get("position").and_then(|v| v.as_u64()).unwrap_or((t_idx + 1) as u64)
                            )
                        });
                    let track_id = format!("mb_{}", tr_id_part);
                    let title = tr
                        .get("title")
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            tr.get("recording")
                                .and_then(|r| r.get("title"))
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("")
                        .to_string();
                    let track_number = tr
                        .get("position")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as u32)
                        .unwrap_or((t_idx + 1) as u32);
                    remote_tracks.push(MatchTrackRef {
                        id: track_id.clone(),
                        title,
                        track_number,
                        disc_number,
                    });

                    if let Some(rec_rels) = tr
                        .get("recording")
                        .and_then(|r| r.get("relations"))
                        .and_then(|v| v.as_array())
                    {
                        for rr in rec_rels {
                            if rr.get("artist").is_some() {
                                push_rel(rr, &track_id);
                            }
                            if let Some(work_rels) = rr
                                .get("work")
                                .and_then(|w| w.get("relations"))
                                .and_then(|v| v.as_array())
                            {
                                for wr in work_rels {
                                    if wr.get("artist").is_some() {
                                        push_rel(wr, &track_id);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let remapped = map_remote_credits_to_local_tracks(
        &raw_credits,
        &remote_tracks,
        local_tracks,
        album_key,
        "musicbrainz",
    );
    (remapped, remote_tracks)
}

pub fn escape_lucene_term(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if matches!(
            ch,
            '+' | '-' | '&' | '|' | '!' | '(' | ')' | '{' | '}' | '[' | ']' | '^' | '"' | '~' | '*' | '?' | ':' | '\\' | '/'
        ) || ch.is_whitespace()
        {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

pub fn has_deep_credit_role(credits: &[crate::credits::CreditRecord]) -> bool {
    credits.iter().any(|c| {
        matches!(
            c.role.as_str(),
            "producer" | "composer" | "lyricist" | "arranger" | "musician" | "engineer"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_t2s_and_diacritics_folding() {
        assert_eq!(fold_traditional_to_simplified("張國榮 精選輯"), "张国荣 精选辑");
        assert_eq!(fold_latin_and_fullwidth("Beyoncé & Sigur Rós"), "Beyonce & Sigur Ros");
        assert_eq!(
            clean_album_title_for_search("001. 魔杰座 (Deluxe Edition) CD1"),
            "魔杰座"
        );
        assert_eq!(
            strip_leading_artist_prefix_from_title("張學友 - 吻別", "張學友"),
            "吻別"
        );
    }

    #[test]
    fn test_score_candidate_and_track_mapping() {
        let local_artists = vec!["周杰倫".to_string()];
        let cand = AlbumCandidateStub {
            id: "12345".into(),
            title: "魔杰座".into(),
            artist: "周杰伦".into(),
            number_of_tracks: 11,
            album_type: "ALBUM".into(),
        };
        let scored = score_album_candidate(&cand, "魔杰座 (台壓豪華版)", &local_artists, 11).unwrap();
        assert!(scored.artist_matched);
        assert!(scored.score >= 200);

        let remote_tracks = vec![
            MatchTrackRef { id: "r1".into(), title: "稻香 (Live)".into(), track_number: 1, disc_number: 1 },
            MatchTrackRef { id: "r2".into(), title: "給我一首歌的時間".into(), track_number: 2, disc_number: 1 },
        ];
        let local_tracks = vec![
            MatchTrackRef { id: "l1".into(), title: "稻香".into(), track_number: 1, disc_number: 1 },
            MatchTrackRef { id: "l2".into(), title: "给我一首歌的时间".into(), track_number: 2, disc_number: 1 },
        ];
        let raw_creds = vec![
            RawRemoteCredit { track_id: "r1".into(), person_name: "周杰倫".into(), role: "composer".into(), role_raw: "Composer".into(), source: "tidal".into() },
            RawRemoteCredit { track_id: "r2".into(), person_name: "林邁可".into(), role: "arranger".into(), role_raw: "Arranger".into(), source: "tidal".into() },
        ];
        let mapped = map_remote_credits_to_local_tracks(&raw_creds, &remote_tracks, &local_tracks, "local:魔杰座||周杰倫", "tidal");
        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped[0].track_id, "l1");
        assert_eq!(mapped[1].track_id, "l2");
    }

    #[test]
    fn test_t2s_table_has_no_duplicate_keys() {
        let mut seen = HashSet::new();
        for &(k, v) in T2S_RAW_PAIRS {
            assert!(seen.insert(k), "Duplicate Traditional key: {}", k);
            assert_ne!(k, v, "No-op T2S mapping for {}", k);
        }
    }

    #[test]
    fn test_core_work_title_with_other_scripts() {
        assert_eq!(extract_core_work_title("人生如歌 (翻唱)"), "");
        assert_eq!(extract_core_work_title("歌 (2019)"), "歌");
        assert_eq!(extract_core_work_title("(翻)"), "");
    }
}
