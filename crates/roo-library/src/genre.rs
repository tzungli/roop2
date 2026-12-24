// Shared Roon-aligned 21 Music Genres classification engine.
// Mirrors and supersedes frontend/genre-utils.js rules in native Rust.

pub const CANONICAL_GENRES: [&str; 21] = [
    "Pop/Rock",
    "Classical",
    "Jazz",
    "R&B",
    "Stage & Screen",
    "International",
    "Vocal",
    "Country",
    "Folk",
    "Latin",
    "Blues",
    "New Age",
    "Easy Listening",
    "Holiday",
    "Electronic",
    "Children's",
    "Rap",
    "Avant-Garde",
    "Religious",
    "Reggae",
    "Comedy/Spoken",
];

/// Albums whose genre nothing tells. Not one of the 21 genres, and never used to recommend music.
pub const UNCLASSIFIED: &str = "Unclassified";

#[inline]
fn is_ascii_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_ascii_word(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let hb = haystack_lower.as_bytes();
    let nb = needle_lower.as_bytes();
    let nlen = nb.len();
    let mut start = 0usize;
    while let Some(pos) = haystack_lower[start..].find(needle_lower) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_ascii_word_char(hb[abs - 1]);
        let after_idx = abs + nlen;
        let after_ok = after_idx >= hb.len() || !is_ascii_word_char(hb[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
        while start < hb.len() && !haystack_lower.is_char_boundary(start) {
            start += 1;
        }
    }
    false
}

pub(crate) fn any_ascii_word(hay: &str, words: &[&str]) -> bool {
    words.iter().any(|w| contains_ascii_word(hay, w))
}

pub(crate) fn any_substr(hay: &str, subs: &[&str]) -> bool {
    subs.iter().any(|s| hay.contains(s))
}

pub fn match_roon_genre_rules(text: &str, strict_meta: bool) -> Option<&'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();

    // 1. Holiday / Christmas
    if any_ascii_word(&lower, &["christmas", "xmas", "carols", "navidad", "weihnachten", "weihnachtslieder"])
        || any_substr(&lower, &["聖誕", "耶誕", "節日音樂", "節慶", "新年音樂會"])
        || (!strict_meta && any_ascii_word(&lower, &["holiday", "carol"]))
    {
        return Some("Holiday");
    }

    // 2. Children's
    if any_ascii_word(&lower, &["lullaby", "lullabies", "nursery"])
        || any_substr(&lower, &["kids music", "kid music", "兒童音樂", "兒歌", "童謠"])
        || (!strict_meta && any_ascii_word(&lower, &["children's", "childrens", "children"]))
    {
        return Some("Children's");
    }

    // 3. Comedy / Spoken Word
    if any_ascii_word(&lower, &["comedy", "audiobook", "standup", "stand-up"])
        || any_substr(&lower, &["spoken word", "有聲讀物", "喜劇", "口說", "相聲", "朗誦", "有聲書"])
    {
        return Some("Comedy/Spoken");
    }

    // 4. Religious / Sacred / Gospel
    if any_ascii_word(&lower, &["religious", "gospel", "sacred", "worship", "hymn", "hymns", "chant", "gregorian"])
        || any_substr(&lower, &["宗教", "聖歌", "聖樂", "福音", "基督教", "佛樂", "佛教", "禪樂"])
    {
        return Some("Religious");
    }

    // 5. Stage & Screen
    if any_ascii_word(&lower, &["soundtrack", "ost", "o.s.t", "cinematic", "broadway", "anime", "vocaloid"])
        || any_substr(&lower, &[
            "stage & screen", "stage and screen", "film score", "movie score", "game music",
            "bandes originales", "tvアニメ", "アニメ", "サウンドトラック", "イメージ・ソング",
            "オープニングテーマ", "エンディングテーマ", "ゲーム", "動畫", "電影音樂", "電玩",
            "原聲帶", "原聲碟", "配樂", "影視", "動漫", "舞台", "音樂劇", "highlights from",
            "sunset boulevard", "phantom of the opera", "jekyll & hyde", "jekyll and hyde", "zombie land saga",
            "ゾンビランドサガ", "franchouchou", "death musume", "myth & roid", "君の名は",
            "天気の子", "となりのトトロ", "仙劍奇俠傳", "イース", "symphony ys", "final fantasy",
            "studio ghibli", "久石譲", "久石讓", "澤野弘之", "梶浦由記", "菅野よう子",
            "hans zimmer", "john williams", "ennio morricone",
        ])
        || (!strict_meta && any_ascii_word(&lower, &["musical", "musicals", "score"]))
    {
        return Some("Stage & Screen");
    }

    // 6. Classical
    if any_ascii_word(&lower, &[
        "classical", "klassik", "classique", "orchestra", "orchestral", "symphony", "symphonic", "baroque", "opera",
        "philharmonic", "concerto", "sonata", "requiem", "nocturne", "mozart", "beethoven",
        "bach", "chopin", "tchaikovsky", "brahms", "handel", "vivaldi", "haydn", "schubert",
        "schumann", "mahler", "debussy", "ravel", "rachmaninoff", "prokofiev", "shostakovich", "orff", "paganini", "sibelius", "dvorak", "grieg", "bruckner", "liszt", "puccini", "verdi",
    ]) || any_substr(&lower, &[
        "chamber music", "string quartet", "cello suite", "carmina burana",
        "古典", "交響曲", "交響樂", "協奏曲", "奏鳴曲", "管弦樂", "室內樂", "歌劇",
        "進行曲", "弦樂四重奏", "愛樂管弦", "明尼蘇達管弦",
    ]) {
        return Some("Classical");
    }

    // 7. Jazz
    if any_ascii_word(&lower, &["jazz", "swing", "bebop", "dixieland"])
        || any_substr(&lower, &[
            "jazz fusion", "hard bop", "big band", "smooth jazz", "bossa nova", "blue bossa",
            "sheffield jazz", "miles davis", "john coltrane", "bill evans", "chet baker",
            "diana krall", "keith jarrett", "oscar peterson", "dave brubeck", "herbie hancock",
            "stan getz", "ella fitzgerald", "louis armstrong", "pat metheny", "norah jones",
            "jacintha", "stacey kent", "anne bisson", "爵士", "巴薩諾瓦",
        ])
    {
        return Some("Jazz");
    }

    // 8. Latin
    if any_ascii_word(&lower, &["latin", "salsa", "tango", "flamenco", "flamenca", "samba", "mambo", "bolero", "bachata", "reggaeton"])
        || any_substr(&lower, &["astor piazzolla", "buena vista social club", "拉丁", "探戈", "佛朗明哥", "tropical"])
    {
        return Some("Latin");
    }

    // 9. Reggae
    if any_ascii_word(&lower, &["reggae", "dub", "ska", "dancehall"])
        || any_substr(&lower, &["bob marley", "雷鬼"])
    {
        return Some("Reggae");
    }

    // 10. Blues
    if any_ascii_word(&lower, &["blues"])
        || any_substr(&lower, &[
            "delta blues", "chicago blues", "electric blues", "b.b. king", "b. b. king",
            "bb king", "stevie ray vaughan", "muddy waters", "robert johnson", "藍調",
        ])
    {
        return Some("Blues");
    }

    // 11. R&B / Soul / Funk
    if any_ascii_word(&lower, &["r&b", "rnb", "motown", "neo-soul", "neosoul", "funk"])
        || any_substr(&lower, &[
            "rhythm and blues", "marvin gaye", "stevie wonder", "aretha franklin",
            "alicia keys", "amy winehouse", "lisa stansfield", "節奏藍調", "靈魂樂",
        ])
        || (!strict_meta && contains_ascii_word(&lower, "soul"))
    {
        return Some("R&B");
    }

    // 12. Rap / Hip-Hop
    if any_ascii_word(&lower, &["hip-hop", "hiphop", "rap"])
        || any_substr(&lower, &[
            "hip hop", "trap music", "boom bap", "kendrick lamar", "kanye west",
            "eminem", "jay-z", "jay z", "notorious b.i.g", "tupac", "嘻哈", "饒舌",
        ])
    {
        return Some("Rap");
    }

    // 13. Country
    if any_ascii_word(&lower, &["bluegrass", "nashville", "americana"])
        || (!strict_meta && contains_ascii_word(&lower, "country"))
        || any_substr(&lower, &["dolly parton", "johnny cash", "willie nelson", "garth brooks", "鄉村"])
    {
        return Some("Country");
    }

    // 14. Folk
    if any_ascii_word(&lower, &["folk", "folklore", "singer-songwriter", "singer/songwriter"])
        || any_substr(&lower, &[
            "joan baez", "joan c. baez", "bob dylan", "simon & garfunkel", "joni mitchell",
            "nick drake", "james taylor", "leonard cohen", "indigo girls",
            "richard & linda thompson", "许巍", "許巍", "民謠", "民歌", "創作歌手",
        ])
    {
        return Some("Folk");
    }

    // 15. International / World / Ethnic / Traditional
    if any_ascii_word(&lower, &["celtic", "afrobeat", "chanson", "fado", "gamelan", "taiko", "enka", "ondekoza"])
        || any_substr(&lower, &[
            "world music", "演歌", "鬼太鼓座", "馬頭琴", "民樂", "國樂", "古箏", "二胡",
            "琵琶", "笛子", "國際音樂", "世界音樂", "民族音樂", "阿姐鼓", "朱哲琴",
        ])
        || (!strict_meta && any_ascii_word(&lower, &["international", "world", "worldwide", "ethnic", "native american"]))
    {
        return Some("International");
    }

    // 16. Avant-Garde / Experimental
    if any_ascii_word(&lower, &["avant-garde", "avantgarde", "experimental", "noise", "minimalism"])
        || any_substr(&lower, &["free jazz", "musique concr", "前衛", "實驗音樂"])
    {
        return Some("Avant-Garde");
    }

    // 17. New Age / Ambient
    if any_ascii_word(&lower, &["ambient", "newage", "meditation", "meditative", "drone", "atmospheric", "enya", "vangelis", "yanni"])
        || any_substr(&lower, &["new age", "contemporary instrumental", "喜多郎", "坂本龍一", "新世紀音樂", "氛圍", "冥想", "自然之聲"])
    {
        return Some("New Age");
    }

    // 18. Electronic
    if any_ascii_word(&lower, &[
        "electronic", "electronica", "techno", "trance", "synthwave", "synth-pop", "synthpop",
        "edm", "eurodance", "trip-hop", "downtempo", "chillout", "dubstep", "disco", "kraftwerk",
    ]) || any_substr(&lower, &[
        "deep house", "house music", "drum & bass", "drum and bass", "daft punk",
        "aphex twin", "massive attack", "portishead", "chemical brothers", "trip hop", "電子", "電音", "浩室", "舞曲",
    ]) || (!strict_meta && any_ascii_word(&lower, &["dance", "house", "club", "acid"]))
    {
        return Some("Electronic");
    }

    // 19. Vocal
    if any_ascii_word(&lower, &["acapella"])
        || any_substr(&lower, &[
            "vocal jazz", "audiophile vocal", "a cappella", "susan wong", "amanda mcbroom",
            "eva cassidy", "emi fujita", "藤田惠美", "蔡琴", "陳潔麗", "趙鵬", "童麗", "王聞",
            "玉置浩二", "tony bennett", "frank sinatra", "發燒人聲", "人聲", "美聲", "聲樂",
        ])
        || (!strict_meta && any_ascii_word(&lower, &["vocal", "vocals", "choral", "chorus", "choir"]))
    {
        return Some("Vocal");
    }

    // 20. Easy Listening
    if any_ascii_word(&lower, &["lounge", "exotica", "muzak", "audiophile", "binaural", "burmester", "stockfisch"])
        || any_substr(&lower, &[
            "easy listening", "instrumental pop", "bowers & wilkins", "chesky records", "chesky record",
            "sheffield lab", "reference recordings", "opus 3", "telarc sampler", "hi-end",
            "音響大展", "音響展", "展cd", "示範片", "測試片", "終極測試", "發燒試音",
            "試音碟", "發燒天碟", "輕音樂", "抒情演奏", "樂器獨奏", "演奏曲",
        ])
        || (!strict_meta && contains_ascii_word(&lower, "instrumental"))
    {
        return Some("Easy Listening");
    }

    // 21. Pop/Rock
    if any_ascii_word(&lower, &[
        "pop", "rock", "metal", "punk", "grunge", "alternative", "indie", "psychedelic",
        "britpop", "j-rock", "jrock", "j-pop", "jpop", "c-pop", "cpop", "k-pop", "kpop",
        "hk-pop", "cantopop", "mandopop", "kayokyoku", "ballad", "coldplay",
        "radiohead", "nirvana", "radwimps", "aimer", "aiko",
        "daoko", "reol", "majiko", "garnidelia", "egoist", "junna", "adele",
    ]) || any_substr(&lower, &[
        "hard rock", "classic rock", "prog rock", "progressive rock", "asian music",
        "pink floyd", "led zeppelin", "the beatles", "rolling stones", "dire straits",
        "fleetwood mac", "deep purple", "ac/dc", "linkin park", "tears for fears",
        "king gnu", "back number", "one ok rock", "carole king", "まじ娘", "浜崎あゆみ",
        "熊木杏里", "西村知美", "周杰倫", "張學友", "王菲", "陳奕迅", "林俊傑", "鄧麗君",
        "黃舒駿", "shu jun huang", "飛兒樂團", "f.i.r", "自然捲", "五月天", "伍佰",
        "老歌", "流行", "搖滾", "重金屬", "華語", "另類", "當代成人", "new wave", "卡拉 ok",
    ]) {
        return Some("Pop/Rock");
    }

    None
}

/// The genre a tag of a file or an online source names, `None` when it says nothing.
pub fn genre_of_tag(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() || lower == "unclassified" {
        return None;
    }
    if let Some(exact) = find_canonical_exact(&lower).or_else(|| map_legacy_genre(&lower)) {
        return Some(exact);
    }
    if is_generic_or_legacy(&lower) {
        return None;
    }
    // "Jazz; Vocal": the first one that says something counts
    let whole = one_tag(&lower);
    if lower.contains([';', ',', '|', '\0']) {
        return lower.split([';', ',', '|', '\0']).find_map(genre_of_tag).or(whole);
    }
    if any_ascii_word(&lower, &["anime", "singer/songwriter", "r&b"]) || !lower.contains('/') {
        return whole;
    }
    lower.split('/').find_map(genre_of_tag).or(whole)
}

/// Names in the Taiwanese iTunes shop that the general rules do not know or read as something else.
const SHOP_NAMES: [(&str, &[&str]); 12] = [
    ("Stage & Screen", &["外國電影", "電子遊戲"]),
    ("Holiday", &["復活節", "萬聖節", "感恩節", "光明節"]),
    ("Religious", &["詩歌敬拜", "聖詠", "伊斯蘭"]),
    ("Jazz", &["搖擺樂", "大樂團", "波普", "狄克西蘭", "拉格泰姆"]),
    ("Latin", &["曼波", "騷莎", "瓜希拉", "廷巴", "佛朗明哥", "波麗露", "森巴", "探戈"]),
    ("Country", &["藍草", "鄉村搖滾"]),
    ("R&B", &["迪斯可", "嘟哇", "放克", "摩城", "寧靜風暴"]),
    ("Pop/Rock", &["前衛搖滾", "龐克", "新浪潮", "英倫入侵", "金屬", "迷幻搖滾", "成人當代", "日本歌謠曲", "韓國音樂", "獨立音樂", "情感核", "衝浪音樂"]),
    ("Electronic", &["碎拍", "車庫音樂", "鼓打貝斯", "緩拍", "迴響貝斯", "工業音樂"]),
    ("Easy Listening", &["沙發"]),
    ("Classical", &["巴洛克", "清唱劇", "大提琴曲", "小提琴曲", "鋼琴曲", "文藝復興", "浪漫主義", "浪漫樂派", "印象派", "中世紀", "現代樂派", "藝術歌曲"]),
    ("International", &[
        "非洲", "阿拉伯", "印度", "中國笛簫", "中國弦樂", "中國古典音樂", "國劇", "藏族", "巴西", "土耳其", "法朵", "塞爾特", "波斯",
        "夏威夷", "卡里普索", "克列茲姆", "波卡", "以色列", "韓國傳統", "南美洲",
    ]),
];

fn one_tag(lower: &str) -> Option<&'static str> {
    let is_pop = lower.contains("流行") || lower.contains("嘻哈") || lower.contains("饒舌") || lower.contains("雷鬼");
    let shop = SHOP_NAMES.iter().find(|(_, names)| any_substr(lower, names)).map(|(genre, _)| *genre);
    if let Some(genre) = shop.filter(|_| !is_pop) {
        return Some(genre);
    }
    if any_ascii_word(lower, &["free jazz", "free improvisation"]) {
        return Some("Avant-Garde");
    }
    if any_ascii_word(lower, &["fusion", "jazz"]) {
        return Some("Jazz");
    }
    let rock = any_ascii_word(lower, &["rock", "metal", "punk", "new wave"]) && !any_ascii_word(lower, &["folk", "latin", "blues", "christian"]);
    if rock {
        return Some("Pop/Rock");
    }
    match_roon_genre_rules(lower, false)
}

fn find_canonical_exact(lower: &str) -> Option<&'static str> {
    CANONICAL_GENRES
        .iter()
        .copied()
        .chain([UNCLASSIFIED])
        .find(|c| c.eq_ignore_ascii_case(lower))
}

fn map_legacy_genre(lower: &str) -> Option<&'static str> {
    match lower {
        "pop" | "rock" | "metal" => Some("Pop/Rock"),
        "soundtrack" => Some("Stage & Screen"),
        "soul / r&b" => Some("R&B"),
        "ambient" | "新世紀" => Some("New Age"),
        "hip hop" => Some("Rap"),
        "audiophile" => Some("Easy Listening"),
        _ => None,
    }
}

fn is_generic_or_legacy(lower: &str) -> bool {
    matches!(
        lower,
        "" | "unknown" | "various" | "other" | "music" | "none" | "test" | "misc" | "miscellaneous" | "compilation" | "unclassifiable" | "音樂"
    ) || find_canonical_exact(lower).is_some()
        || map_legacy_genre(lower).is_some()
}

pub fn canonicalize_genre(
    raw_genre: &str,
    track_raw_genre: &str,
    online_genre: &str,
    title: &str,
    album: &str,
    artist: &str,
    album_artist: &str,
) -> &'static str {
    let g = raw_genre.trim();
    let track_raw = track_raw_genre.trim();
    let online_raw = online_genre.trim();
    let g_lower = g.to_lowercase();
    let track_raw_lower = track_raw.to_lowercase();

    let explicit_raw = if !is_generic_or_legacy(&track_raw_lower) {
        track_raw
    } else if !is_generic_or_legacy(&g_lower) {
        g
    } else {
        ""
    };

    // Priority 1: Explicit non-canonical file genre tag
    if !explicit_raw.is_empty() {
        if let Some(m) = genre_of_tag(explicit_raw) {
            return m;
        }
    }

    // Priority 1b: Already-valid specific canonical genre (non-Pop/Rock default)
    if !g.is_empty() && g_lower != "pop/rock" && g_lower != "unclassified" {
        if let Some(exact) = find_canonical_exact(&g_lower) {
            return exact;
        }
    }

    // Priority 2: Online structured genre tag
    if !online_raw.is_empty() {
        let ol = online_raw.to_lowercase();
        if let Some(exact) = find_canonical_exact(&ol) {
            return exact;
        }
        if let Some(m) = genre_of_tag(online_raw) {
            return m;
        }
    }

    // Priority 3: Existing canonical genre. It is an answer, not a guess, so names never beat it
    if !g.is_empty() {
        if let Some(exact) = find_canonical_exact(&g_lower) {
            return exact;
        }
    }

    // Priority 4: Strict metadata inference from album/title + artist (never file path)
    let title_part = if album.trim().is_empty() { title } else { album };
    let meta_text = format!("{} {} {}", title_part, album_artist, artist);
    if let Some(m) = match_roon_genre_rules(&meta_text, true) {
        return m;
    }

    // Priority 5: Legacy bucket
    if let Some(leg) = map_legacy_genre(&g_lower) {
        return leg;
    }

    // Priority 6: Loose fallback
    if !g.is_empty() {
        if let Some(loose) = match_roon_genre_rules(g, false) {
            return loose;
        }
    }

    UNCLASSIFIED
}

pub fn get_roon_genre_zh_name(genre: &str) -> &'static str {
    let canon = if let Some(exact) = find_canonical_exact(&genre.trim().to_lowercase()) {
        exact
    } else {
        canonicalize_genre(genre, "", "", "", "", "", "")
    };
    match canon {
        "Pop/Rock" => "流行 / 搖滾",
        "Classical" => "古典樂",
        "Jazz" => "爵士樂",
        "R&B" => "節奏藍調",
        "Stage & Screen" => "舞台與影視",
        "International" => "國際音樂",
        "Vocal" => "人聲",
        "Country" => "鄉村音樂",
        "Folk" => "民謠",
        "Latin" => "拉丁音樂",
        "Blues" => "藍調",
        "New Age" => "新世紀音樂",
        "Easy Listening" => "輕音樂",
        "Holiday" => "節日音樂",
        "Electronic" => "電子音樂",
        "Children's" => "兒童音樂",
        "Rap" => "饒舌",
        "Avant-Garde" => "前衛音樂",
        "Religious" => "宗教",
        "Reggae" => "雷鬼",
        "Comedy/Spoken" => "喜劇 / 口說藝術",
        _ => "未分類",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_canonical_genre_count_and_zh_names() {
        assert_eq!(CANONICAL_GENRES.len(), 21);
        for g in CANONICAL_GENRES {
            let zh = get_roon_genre_zh_name(g);
            assert!(!zh.is_empty());
        }
    }

    #[test]
    fn test_a_known_genre_is_never_guessed_away() {
        for (genre, album) in [("Pop/Rock", "Symphony of Love"), ("Pop/Rock", "KL International AV Show"), ("Vocal", "Holiday")] {
            assert_eq!(canonicalize_genre(genre, genre, "", album, album, "Someone", ""), genre);
        }
        assert_eq!(canonicalize_genre("Other", "", "", "My Country", "My Country", "Someone", ""), UNCLASSIFIED);
        assert_eq!(canonicalize_genre("Unclassified", "", "Jazz", "", "", "", ""), "Jazz");
    }

    #[test]
    fn test_genre_names_in_both_languages() {
        for (raw, genre) in [
            ("基督教音樂", "Religious"), ("動畫", "Stage & Screen"), ("節慶", "Holiday"), ("浩室", "Electronic"),
            ("舞曲", "Electronic"), ("自然之聲", "New Age"), ("創作歌手", "Folk"), ("Klassik", "Classical"),
            ("Trip-Hop", "Electronic"), ("New Wave", "Pop/Rock"), ("Fusion", "Jazz"), ("Symphonic Rock", "Pop/Rock"),
            ("Instrumental Rock", "Pop/Rock"), ("Folk-Rock", "Folk"), ("Free Jazz", "Avant-Garde"), ("Jazz/Vocal/Classical", "Jazz"),
            ("J-Pop/Anime", "Stage & Screen"), ("Singer/Songwriter", "Folk"), ("Hip-Hop/Rap", "Rap"), ("R&B/Soul", "R&B"),
            ("Christian & Gospel", "Religious"), ("Pop", "Pop/Rock"), ("Progressive Metal", "Pop/Rock"), ("Contemporary R&B", "R&B"),
            ("前衛搖滾/藝術搖滾", "Pop/Rock"), ("中國古典音樂", "International"), ("電子遊戲", "Stage & Screen"), ("韓國音樂", "Pop/Rock"),
            ("巴洛克音樂", "Classical"), ("日本歌謠曲", "Pop/Rock"), ("騷莎與熱帶舞曲", "Latin"), ("放克", "R&B"), ("新世紀", "New Age"),
        ] {
            assert_eq!(genre_of_tag(raw), Some(genre), "{raw}");
        }
        for raw in ["Other", "Compilation", "Unknown", "", "(255)", "音樂"] {
            assert_eq!(genre_of_tag(raw), None, "{raw}");
        }
    }

    #[test]
    fn test_canonicalize_priority_and_word_boundaries() {
        // Explicit file genre tag overrides Pop/Rock or generic defaults
        assert_eq!(
            canonicalize_genre("Unknown", "Jazz Fusion", "", "Some Track", "Some Album", "Some Artist", ""),
            "Jazz"
        );
        // Online structured genre overrides generic Pop/Rock when file tag is empty
        assert_eq!(
            canonicalize_genre("Pop/Rock", "", "Bossa Nova", "Track", "Album", "Artist", ""),
            "Jazz"
        );
        // Strict metadata inference from artist/album
        assert_eq!(
            canonicalize_genre("Unknown", "", "", "Kind of Blue", "Kind of Blue", "Miles Davis", ""),
            "Jazz"
        );
        assert_eq!(
            canonicalize_genre("Unknown", "", "", "Nocturne", "Nocturnes", "Chopin", ""),
            "Classical"
        );
        assert_eq!(
            canonicalize_genre("Unknown", "", "", "七里香", "七里香", "周杰倫", ""),
            "Pop/Rock"
        );
        // Word boundary: "Soul" must not falsely match inside "Seoul"
        assert_ne!(
            canonicalize_genre("Unknown", "", "", "Seoul Night", "Seoul Night", "Unknown", ""),
            "R&B"
        );
    }
}
