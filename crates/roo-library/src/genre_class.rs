//! Decides the genre and sub-genre of every album in the library.
//!
//! The strongest answer wins: what the person chose, the tag in the file, an online source, the
//! composers, what the other albums of the artist are, and last the names. Whatever none of them
//! tells stays `Unclassified` instead of being called Pop/Rock.
//!
//! Uses rows of the existing `metadata_kv_cache` table, so no database upgrade is needed:
//! `file_genre` (the genre text of a file, per track) and `manual_genre` (what a person chose).

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::catalog::{is_unknown_artist_label, CatalogAlbum, LibraryCatalog};
use crate::credits::now_unix_secs;
use crate::db::{LibraryDatabase, TrackRecord};
use crate::genre::{any_ascii_word, any_substr, genre_of_tag, match_roon_genre_rules, UNCLASSIFIED};
use crate::links::AlbumLanguage;
use crate::matching::clean_album_title_for_search;

pub const NS_FILE_GENRE: &str = "file_genre";
pub const NS_MANUAL_GENRE: &str = "manual_genre";
const NS_ONLINE_GENRE: &str = "online_genre";
const NS_STATE: &str = "genre_state";

pub struct SubGenre {
    pub genre: &'static str,
    pub key: &'static str,
    pub zh: &'static str,
    pub en: &'static str,
    /// Whole words, and parts of words in Chinese or Japanese, that name it.
    words: &'static [&'static str],
    parts: &'static [&'static str],
}

const fn sub(
    genre: &'static str,
    key: &'static str,
    zh: &'static str,
    en: &'static str,
    words: &'static [&'static str],
    parts: &'static [&'static str],
) -> SubGenre {
    SubGenre { genre, key, zh, en, words, parts }
}

/// `frontend/genre-utils.js` has the same keys and names. Within a genre the first match counts.
pub const SUB_GENRES: [SubGenre; 52] = [
    sub("Pop/Rock", "metal", "金屬", "Metal", &["metal", "heavy metal"], &["金屬"]),
    sub("Pop/Rock", "taiwanese-pop", "台語流行", "Taiwanese Pop", &["taiwanese", "hokkien", "taiwanese pop"], &["台語", "臺語", "閩南"]),
    sub("Pop/Rock", "cantopop", "粵語流行", "Cantopop", &["cantopop", "hk-pop", "cantonese"], &["粵語", "廣東歌"]),
    sub("Pop/Rock", "mandopop", "華語流行", "Mandopop", &["mandopop", "c-pop", "cpop", "chinese pop"], &["國語流行", "華語"]),
    sub("Pop/Rock", "j-pop", "日本流行", "J-Pop", &["j-pop", "jpop", "j-rock", "jrock", "kayokyoku"], &["日本流行", "日本搖滾", "歌謡曲"]),
    sub("Pop/Rock", "k-pop", "韓國流行", "K-Pop", &["k-pop", "kpop"], &["韓國流行", "韓語"]),
    sub("Pop/Rock", "alternative", "另類與獨立", "Alternative & Indie", &["alternative", "indie", "grunge", "punk", "new wave", "britpop"], &["另類", "獨立音樂"]),
    sub("Pop/Rock", "rock", "搖滾", "Rock", &["rock", "rock & roll", "rock and roll"], &["搖滾"]),
    sub("Pop/Rock", "western-pop", "西洋流行", "Western Pop", &[], &["西洋"]),
    sub("Classical", "opera", "歌劇與聲樂", "Opera & Vocal", &["opera", "operas", "operatic", "aria", "arias", "lieder", "tenor", "tenors", "soprano", "callas", "pavarotti", "puccini", "verdi", "tosca", "la bohème", "carmen"], &["歌劇", "聲樂", "詠嘆調", "女高音", "男高音", "藝術歌曲"]),
    sub("Classical", "choral", "合唱與聖樂", "Choral & Sacred", &["requiem", "mass", "missa", "messiah", "choral", "chorale", "choir", "cantata", "cantatas", "cantate", "motet", "motets", "oratorio", "passion", "magnificat", "king's singers"], &["合唱", "安魂曲", "彌撒", "清唱劇", "神劇"]),
    sub("Classical", "concerto", "協奏曲", "Concerto", &["concerto", "concertos", "concerti", "konzert", "konzerte", "concertante", "four seasons", "quattro stagioni"], &["協奏曲", "四季"]),
    sub("Classical", "symphony", "交響曲", "Symphony", &["symphony", "symphonies", "symphonie", "sinfonie", "sinfonia"], &["交響曲"]),
    sub("Classical", "chamber", "室內樂", "Chamber Music", &["quartet", "quartets", "quintet", "quintets", "trio", "trios", "sextet", "octet", "chamber", "chamber music", "violin sonata", "violin sonatas", "cello sonata", "cello sonatas", "violin and piano", "cello and piano", "cello suite", "cello suites", "solo violin", "partitas for solo", "sonatas & partitas"], &["四重奏", "五重奏", "三重奏", "室內樂", "小提琴奏鳴曲", "大提琴奏鳴曲", "無伴奏"]),
    sub("Classical", "piano", "鋼琴獨奏", "Solo Piano", &["piano sonata", "piano sonatas", "klaviersonaten", "piano solo", "solo piano", "nocturne", "nocturnes", "etudes", "études", "preludes", "préludes", "mazurkas", "waltzes", "ballades", "goldberg variations", "piano music", "piano works", "piano recital"], &["鋼琴奏鳴曲", "鋼琴獨奏", "夜曲", "練習曲", "郭德堡", "ピアノソロ"]),
    sub("Classical", "orchestral", "管弦樂", "Orchestral", &["orchestral", "orchestra", "overture", "overtures", "ballet", "swan lake", "nutcracker", "suite", "suites", "philharmonic", "symphonic", "tone poem", "marches", "wind symphony"], &["管弦樂", "交響樂", "序曲", "芭蕾", "組曲", "交響詩", "進行曲"]),
    sub("Jazz", "bossa-nova", "巴薩諾瓦", "Bossa Nova", &["bossa nova", "bossa", "ipanema", "lisa ono", "joao gilberto", "joão gilberto", "jobim", "antonio carlos jobim"], &["巴薩諾瓦", "小野麗莎"]),
    sub("Jazz", "fusion", "融合爵士", "Jazz Fusion", &["fusion", "jazz fusion", "jazz-funk", "jazz+funk", "smooth jazz", "weather report", "casiopea", "t-square", "fourplay"], &["融合爵士"]),
    sub("Jazz", "vocal-jazz", "爵士人聲", "Vocal Jazz", &["vocal jazz", "jazz vocal", "jazz vocals", "jazz/vocal", "vocal", "vocals", "diana krall", "ella fitzgerald", "billie holiday", "sarah vaughan", "norah jones", "jacintha", "stacey kent", "anne bisson", "melody gardot", "jane monheit", "carol kidd", "laura fygi", "sophie milman", "halie loren", "chet baker sings"], &["爵士人聲", "爵士女聲", "爵士女伶"]),
    sub("Jazz", "big-band", "大樂團與搖擺", "Big Band & Swing", &["big band", "swing", "count basie", "duke ellington", "glenn miller", "benny goodman", "jazz orchestra"], &["大樂團", "搖擺"]),
    sub("Stage & Screen", "anime", "動畫音樂", "Anime", &["anime", "studio ghibli", "ghibli", "myth & roid", "franchouchou", "zombie land saga"], &["動畫", "アニメ", "劇場版", "君の名は", "天気の子", "となりのトトロ", "久石譲", "久石讓", "澤野弘之", "ゾンビランドサガ", "進撃の巨人"]),
    sub("Stage & Screen", "game", "遊戲音樂", "Game Music", &["game", "video game", "game music", "final fantasy", "ys", "nier", "falcom", "square enix"], &["遊戲", "電玩", "ゲーム", "イース", "仙劍"]),
    sub("Stage & Screen", "musical", "音樂劇", "Musicals", &["musical", "musicals", "broadway", "phantom of the opera", "les misérables", "les miserables", "cats", "sound of music", "sunset boulevard", "jekyll & hyde", "andrew lloyd webber"], &["音樂劇", "歌舞劇"]),
    sub("Stage & Screen", "tv", "電視劇原聲帶", "TV Soundtracks", &["tv", "tv soundtrack", "television", "original tv series"], &["電視", "連續劇", "韓劇", "日劇", "步步驚心"]),
    sub("Stage & Screen", "film", "電影原聲帶", "Film Scores", &["film", "movie", "motion picture", "film score", "original score", "cinema", "hans zimmer", "john williams", "ennio morricone"], &["電影", "映画"]),
    sub("International", "enka", "演歌", "Enka", &["enka"], &["演歌"]),
    sub("International", "chinese-traditional", "國樂", "Chinese Traditional", &["chinese traditional", "erhu", "guzheng", "pipa", "guqin"], &["國樂", "国乐", "民樂", "民乐", "古箏", "古筝", "古琴", "琴歌", "二胡", "琵琶", "笛子", "葫蘆絲", "馬頭琴"]),
    sub("International", "celtic", "凱爾特音樂", "Celtic", &["celtic", "irish", "scottish"], &["凱爾特", "愛爾蘭"]),
    sub("International", "chanson", "法國香頌", "French Chanson", &["chanson", "chansons", "edith piaf", "édith piaf", "hélène", "helene segara"], &["香頌"]),
    sub("International", "fado", "法朵", "Fado", &["fado", "mísia", "misia", "amália rodrigues", "mariza"], &["法朵"]),
    sub("Folk", "folk-rock", "民謠搖滾", "Folk Rock", &["folk rock", "folk-rock", "folk/rock"], &["民謠搖滾"]),
    sub("Folk", "chinese-folk", "華語民歌", "Chinese Folk", &[], &["民歌", "校園民歌", "台灣民謠"]),
    sub("Folk", "singer-songwriter", "創作歌手", "Singer-Songwriter", &["singer/songwriter", "singer-songwriter", "singer & songwriter"], &["創作歌手"]),
    sub("Electronic", "synthpop", "合成器流行", "Synth-Pop", &["synthpop", "synth-pop", "synthwave", "kraftwerk", "yello"], &[]),
    sub("Electronic", "house", "浩室", "House", &["house", "deep house", "house music"], &["浩室"]),
    sub("Electronic", "techno-trance", "鐵克諾與出神音樂", "Techno & Trance", &["techno", "trance", "drum and bass", "drum & bass", "dubstep"], &[]),
    sub("Electronic", "downtempo", "緩拍電子", "Downtempo", &["downtempo", "chillout", "trip-hop", "trip hop", "massive attack", "portishead", "lounge"], &[]),
    sub("Electronic", "dance", "舞曲", "Dance", &["dance", "eurodance", "edm", "disco", "club"], &["舞曲"]),
    sub("R&B", "funk", "放克", "Funk", &["funk"], &["放克"]),
    sub("R&B", "soul", "靈魂樂", "Soul", &["soul", "neo-soul", "motown", "marvin gaye", "stevie wonder", "aretha franklin"], &["靈魂樂"]),
    sub("Latin", "tango", "探戈", "Tango", &["tango", "astor piazzolla", "piazzolla"], &["探戈"]),
    sub("Latin", "flamenco", "佛朗明哥", "Flamenco", &["flamenco", "flamenca", "paco de lucia", "paco pena"], &["佛朗明哥"]),
    sub("Latin", "salsa", "騷莎與古巴音樂", "Salsa & Cuban", &["salsa", "mambo", "cuban", "buena vista social club", "son cubano"], &["古巴", "騷莎"]),
    sub("New Age", "ambient", "氛圍音樂", "Ambient", &["ambient", "drone", "brian eno"], &["氛圍"]),
    sub("New Age", "nature", "自然與冥想", "Nature & Meditation", &["nature", "meditation", "meditative", "healing"], &["自然", "冥想", "療癒"]),
    sub("Easy Listening", "audiophile-demo", "音響示範片", "Audiophile Demo", &["audiophile", "hi-end", "high end", "hi-fi", "test cd", "demo", "test", "sampler", "burmester", "stockfisch", "tacet", "bowers & wilkins", "sheffield lab"], &["音響", "發燒", "發烧", "试音", "試音", "測試", "示範"]),
    sub("Vocal", "a-cappella", "無伴奏合唱", "A Cappella", &["a cappella", "acapella", "swingle singers", "king's singers"], &["無伴奏"]),
    sub("Vocal", "chinese-vocal", "華語人聲", "Chinese Vocal", &[], &["蔡琴", "趙鵬", "赵鹏", "童麗", "童丽", "陳潔麗"]),
    sub("Religious", "gospel", "福音", "Gospel", &["gospel"], &["福音"]),
    sub("Religious", "chant", "聖歌", "Chant & Hymns", &["chant", "gregorian", "hymn", "hymns"], &["聖歌", "聖詩"]),
    sub("Country", "bluegrass", "藍草", "Bluegrass", &["bluegrass"], &["藍草"]),
    sub("Reggae", "dub", "Dub", "Dub", &["dub"], &[]),
];

const ENKA_ARTISTS: [&str; 24] = [
    "演歌", "五木ひろし", "中村美律子", "吉幾三", "藤あや子", "大川栄策", "美空ひばり", "石川さゆり", "八代亜紀", "天童よしみ",
    "氷川きよし", "森進一", "北島三郎", "都はるみ", "細川たかし", "島津亜矢", "坂本冬美", "水森かおり", "伍代夏子", "香西かおり",
    "川中美幸", "小林幸子", "島倉千代子", "三波春夫",
];
const TAIWANESE_ARTISTS: [&str; 18] = [
    "江蕙", "陳盈潔", "葉啟田", "洪榮宏", "黃乙玲", "詹雅雯", "陳雷", "郭金發", "阿吉仔", "蔡秋鳳", "龍千玉", "沈文程", "文夏", "洪一峰",
    "張秀卿", "翁立友", "孫淑媚", "蔡小虎",
];

fn find_sub(genre: &str, text: &str) -> &'static str {
    let lower = text.to_lowercase();
    SUB_GENRES
        .iter()
        .find(|s| s.genre == genre && (any_ascii_word(&lower, s.words) || any_substr(&lower, s.parts)))
        .map_or("", |s| s.key)
}

/// What a person typed or picked: one of the genres, a sub-genre by any of its names, or any text.
pub fn parse_genre_choice(text: &str) -> (String, String) {
    let t = text.trim();
    if t.is_empty() {
        return (String::new(), String::new());
    }
    let last = t.rsplit(" > ").next().unwrap_or(t).trim();
    if let Some(s) = SUB_GENRES.iter().find(|s| [s.key, s.en, s.zh].iter().any(|n| n.eq_ignore_ascii_case(last))) {
        return (s.genre.to_string(), s.key.to_string());
    }
    let genre = crate::genre::CANONICAL_GENRES
        .into_iter()
        .find(|g| crate::genre::get_roon_genre_zh_name(g).replace(' ', "") == last.replace(' ', ""))
        .or_else(|| genre_of_tag(last));
    match genre {
        Some(g) => (g.to_string(), String::new()),
        None => (UNCLASSIFIED.to_string(), String::new()),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ManualGenre {
    genre: String,
    sub: String,
    manual: bool,
}

/// Everything known about genres besides the library itself.
#[derive(Default)]
pub struct GenreInputs {
    file: HashMap<String, String>,
    manual: HashMap<String, ManualGenre>,
    /// Genre and the text of the source, by cleaned title and artist.
    online: HashMap<String, (String, String)>,
    composers: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GenreSource {
    Manual,
    File,
    Online,
    Composer,
    Artist,
    Names,
    /// The file has not been read yet, so its album keeps the genre it had.
    Waiting,
    Nothing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumGenre {
    pub genre: String,
    pub sub_genre: String,
    pub source: GenreSource,
}

/// The key under which online answers are stored; empty when the title says nothing.
pub fn online_genre_key(title: &str, artist: &str) -> String {
    let title = clean_album_title_for_search(title).trim().to_lowercase();
    if title.is_empty() {
        return String::new();
    }
    let artist = if is_unknown_artist_label(artist) { String::new() } else { artist.trim().to_lowercase() };
    format!("{title}___{artist}")
}

/// The most frequent value; the first one of a tie.
fn most_frequent<'a>(values: impl Iterator<Item = &'a str>) -> Option<(&'a str, usize, usize)> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut total = 0;
    for v in values {
        total += 1;
        match counts.iter_mut().find(|(k, _)| *k == v) {
            Some((_, n)) => *n += 1,
            None => counts.push((v, 1)),
        }
    }
    let best = counts.iter().map(|(_, n)| *n).max()?;
    counts.into_iter().find(|(_, n)| *n == best).map(|(v, n)| (v, n, total))
}

pub(crate) fn is_composer_of_classical(name: &str) -> bool {
    const NAMES: [&str; 44] = [
        "bach", "mozart", "beethoven", "haydn", "handel", "händel", "vivaldi", "schubert", "schumann", "brahms", "mendelssohn", "chopin",
        "liszt", "tchaikovsky", "tschaikowsky", "dvorak", "dvořák", "smetana", "grieg", "sibelius", "mahler", "bruckner", "wagner", "verdi",
        "puccini", "rossini", "debussy", "ravel", "fauré", "satie", "rachmaninoff", "rachmaninov", "prokofiev", "shostakovich", "stravinsky",
        "bartok", "bartók", "paganini", "mussorgsky", "rimsky-korsakov", "elgar", "berlioz", "saint-saëns", "saint-saens",
    ];
    any_ascii_word(&name.to_lowercase(), &NAMES)
}

/// Discs of audio shows and tests; their names mention films, countries and much more.
fn is_demo_disc(lower: &str) -> bool {
    any_substr(lower, &["音響展", "音響大展", "音響影視", "影音大展", "音響暨影視", "試音碟", "測試片", "示範片", "音响展", "音箱大展"])
        || any_ascii_word(lower, &["av show", "hi-end show", "hi-end hi-fi show", "audio show", "high end show"])
        || (any_ascii_word(lower, &["show"]) && any_ascii_word(lower, &["hi-end", "hi-fi", "audio"]))
}

/// Album artists that only name a series or a collection ("100 test CDs"): many albums by different
/// performers who are never named there. Such a name tells nothing about the music.
const COLLECTION_PERFORMERS: usize = 8;

/// The artist that speaks for the genre of every album: its album artist, or the performer of the
/// tracks when the album artist only names a collection.
pub fn genre_artists(catalog: &LibraryCatalog, tracks: &[TrackRecord]) -> Vec<(String, bool)> {
    let albums = &catalog.payload.albums;
    let performer = |album: &CatalogAlbum| {
        let names: Vec<&str> =
            album.track_indices.iter().filter_map(|&t| tracks.get(t as usize)).map(|t| t.artist.trim()).filter(|a| !is_unknown_artist_label(a)).collect();
        most_frequent(names.into_iter()).filter(|(_, n, total)| n * 5 >= total * 4).map(|(a, _, _)| a.to_string())
    };
    let mut others: HashMap<String, (usize, HashSet<String>)> = HashMap::new();
    for (i, album) in albums.iter().enumerate() {
        let label = album.artist.trim().to_lowercase();
        if catalog.is_various_artists(i) || is_unknown_artist_label(&label) || is_composer_of_classical(&label) {
            continue;
        }
        let entry = others.entry(label.clone()).or_default();
        entry.0 += 1;
        if let Some(name) = performer(album).map(|p| p.to_lowercase()).filter(|p| !p.contains(&label) && !label.contains(p.as_str())) {
            entry.1.insert(name);
        }
    }
    albums
        .iter()
        .map(|album| {
            let collection = others
                .get(&album.artist.trim().to_lowercase())
                .is_some_and(|(total, names)| names.len() >= COLLECTION_PERFORMERS && names.len() * 2 >= *total);
            match collection {
                true => (performer(album).unwrap_or_else(|| "Various Artists".to_string()), true),
                false => (album.artist.clone(), false),
            }
        })
        .collect()
}

fn genre_from_names(title: &str, artist: &str) -> Option<&'static str> {
    if ENKA_ARTISTS.iter().any(|a| artist.contains(a) || (title.contains(a) && title.contains("演歌"))) || title.contains("演歌") {
        return Some("International");
    }
    let lower = format!("{title} {artist}").to_lowercase();
    if is_demo_disc(&lower) {
        return Some("Easy Listening");
    }
    match_roon_genre_rules(&lower, true).or_else(|| TAIWANESE_ARTISTS.iter().any(|a| artist.contains(a)).then_some("Pop/Rock"))
}

/// Titles of a collection also say what each disc is good for ("human voice test"), not what it plays.
fn genre_in_collection(title: &str, artist: &str) -> Option<&'static str> {
    let classical = is_composer_of_classical(title) || any_substr(title, &["女高音", "女中音", "男高音", "男中音", "提琴", "管風琴"]);
    genre_from_names(&title.replace("測試片", "").replace("人聲", ""), artist).or(classical.then_some("Classical"))
}

struct AlbumFacts<'a> {
    album: &'a CatalogAlbum,
    artist: &'a str,
    raw: Option<&'a str>,
    online_raw: Option<&'a str>,
    language: AlbumLanguage,
    titles: Vec<&'a str>,
}

fn sub_from_facts(genre: &str, f: &AlbumFacts, named_by_tag: bool) -> &'static str {
    let tags = [f.raw, f.online_raw];
    let from_tag = tags.iter().flatten().map(|t| find_sub(genre, t)).find(|k| !k.is_empty()).unwrap_or("");
    let names = format!("{} {}", f.album.title, f.artist);
    if genre == "Pop/Rock" {
        // The language tells more than "rock" or "alternative" for music from Asia
        if matches!(from_tag, "metal" | "taiwanese-pop" | "cantopop" | "mandopop" | "j-pop" | "k-pop") {
            return from_tag;
        }
        if TAIWANESE_ARTISTS.iter().any(|a| f.artist.contains(a)) || any_substr(&names, &["台語", "臺語"]) {
            return "taiwanese-pop";
        }
        let l = f.language;
        return match () {
            _ if l.is_japanese() => "j-pop",
            _ if l.is_chinese() => "mandopop",
            _ if l.is_korean() => "k-pop",
            _ if !from_tag.is_empty() => from_tag,
            _ if l.is_western() && named_by_tag => "western-pop",
            _ => "",
        };
    }
    if genre == "International" && (ENKA_ARTISTS.iter().any(|a| names.contains(a))) {
        return "enka";
    }
    if genre == "Folk" && from_tag.is_empty() && f.language.is_chinese() {
        return "chinese-folk";
    }
    let from_names = find_sub(genre, &names);
    // Titles are precise for classical music, where the tag is often only "Orchestral"
    let first = if genre == "Classical" && !from_names.is_empty() { from_names } else { from_tag };
    if !first.is_empty() {
        return first;
    }
    if !from_names.is_empty() {
        return from_names;
    }
    if genre == "Classical" {
        let keys = f.titles.iter().map(|t| find_sub(genre, t));
        if let Some((key, n, total)) = most_frequent(keys) {
            if !key.is_empty() && n * 2 >= total {
                return key;
            }
        }
    }
    ""
}

/// One answer for every album of the catalog, in its order.
pub fn classify_library(catalog: &LibraryCatalog, tracks: &[TrackRecord], inputs: &GenreInputs) -> Vec<AlbumGenre> {
    let albums = &catalog.payload.albums;
    let artists = genre_artists(catalog, tracks);
    let mut found: Vec<Option<AlbumGenre>> = Vec::with_capacity(albums.len());
    let mut facts: Vec<AlbumFacts> = Vec::with_capacity(albums.len());
    let mut waiting: Vec<bool> = Vec::with_capacity(albums.len());

    for (i, album) in albums.iter().enumerate() {
        let own: Vec<&TrackRecord> = album.track_indices.iter().filter_map(|&t| tracks.get(t as usize)).collect();
        let raws: Vec<&str> = own.iter().filter_map(|t| inputs.file.get(&t.id)).map(String::as_str).collect();
        let tag_genre = most_frequent(raws.iter().filter_map(|r| genre_of_tag(r))).map(|(g, _, _)| g);
        let raw = raws.iter().copied().find(|r| tag_genre.is_some() && genre_of_tag(r) == tag_genre);
        let online = inputs.online.get(&online_genre_key(&album.title, &album.artist));
        let answer = |genre: &str, source| Some(AlbumGenre { genre: genre.to_string(), sub_genre: String::new(), source });

        let manual = most_frequent(own.iter().filter_map(|t| inputs.manual.get(&t.id)).map(|m| m.genre.as_str()));
        let mut result = manual.filter(|(g, _, _)| !g.is_empty()).and_then(|(genre, _, _)| {
            let chosen = own.iter().filter_map(|t| inputs.manual.get(&t.id)).find(|m| m.genre == genre)?;
            Some(AlbumGenre { genre: genre.to_string(), sub_genre: chosen.sub.clone(), source: GenreSource::Manual })
        });
        if result.is_none() {
            result = tag_genre.and_then(|g| answer(g, GenreSource::File));
        }
        if result.is_none() {
            result = online
                .and_then(|(g, raw)| genre_of_tag(raw).or_else(|| genre_of_tag(g)))
                .and_then(|g| answer(g, GenreSource::Online));
        }
        if result.is_none() {
            let with_composer = own.iter().filter_map(|t| inputs.composers.get(&t.id)).filter(|c| c.iter().any(|n| is_composer_of_classical(n))).count();
            if with_composer > 0 && with_composer * 2 >= own.len() {
                result = answer("Classical", GenreSource::Composer);
            }
        }
        waiting.push(!album.is_tidal && raws.is_empty() && !own.is_empty());
        facts.push(AlbumFacts {
            album,
            artist: &artists[i].0,
            raw,
            online_raw: online.map(|(_, r)| r.as_str()).filter(|r| !r.is_empty()),
            language: catalog.album_language(i),
            titles: own.iter().map(|t| t.title.as_str()).collect(),
        });
        found.push(result);
    }

    // An artist whose other albums agree answers for the ones without a genre
    let mut by_artist: HashMap<String, Vec<&str>> = HashMap::new();
    for (i, f) in found.iter().enumerate() {
        if let Some(f) = f {
            by_artist.entry(artists[i].0.trim().to_lowercase()).or_default().push(&f.genre);
        }
    }
    let artist_genre: HashMap<String, String> = by_artist
        .into_iter()
        .filter_map(|(artist, genres)| {
            let (genre, n, total) = most_frequent(genres.into_iter().filter(|g| !matches!(*g, "Holiday" | UNCLASSIFIED)))?;
            (n >= 2 && n * 5 >= total * 4).then(|| (artist, genre.to_string()))
        })
        .collect();

    found
        .into_iter()
        .enumerate()
        .map(|(i, result)| {
            let album = &albums[i];
            let (artist_name, collection) = &artists[i];
            let mut out = result.unwrap_or_else(|| {
                let names = match collection {
                    true => genre_in_collection(&album.title, artist_name),
                    false => genre_from_names(&album.title, artist_name),
                };
                let artist = (!catalog.is_various_artists(i) && !is_unknown_artist_label(artist_name))
                    .then(|| artist_genre.get(&artist_name.trim().to_lowercase()))
                    .flatten();
                let (genre, source) = match (artist, names) {
                    // Christmas albums and the like differ from what the artist usually does
                    (_, Some(g @ ("Holiday" | "Stage & Screen" | "International"))) => (g.to_string(), GenreSource::Names),
                    (Some(g), _) => (g.clone(), GenreSource::Artist),
                    (None, Some(g)) => (g.to_string(), GenreSource::Names),
                    // Nothing is certain before the file has been read, so the old answer stays
                    _ if waiting[i] && !album.genre.is_empty() => (album.genre.clone(), GenreSource::Waiting),
                    _ => (UNCLASSIFIED.to_string(), GenreSource::Nothing),
                };
                AlbumGenre { genre, sub_genre: String::new(), source }
            });
            // Enka is often tagged as plain J-Pop
            if out.genre == "Pop/Rock" && out.source != GenreSource::Manual && ENKA_ARTISTS.iter().any(|a| artist_name.contains(a)) {
                out.genre = "International".to_string();
            }
            if out.sub_genre.is_empty() && out.source != GenreSource::Manual {
                let named_by_tag = matches!(out.source, GenreSource::File | GenreSource::Online | GenreSource::Artist);
                out.sub_genre = sub_from_facts(&out.genre, &facts[i], named_by_tag).to_string();
            }
            out
        })
        .collect()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenreClasses {
    /// Albums whose genre in the library changed.
    pub changed: usize,
    /// First track, genre, sub-genre and source of every album.
    pub albums: Vec<(String, String, String, GenreSource)>,
}

pub(crate) fn save_manual_genre(conn: &Connection, track_id: &str, choice: &str) -> Result<()> {
    let (genre, sub) = parse_genre_choice(choice);
    if genre.is_empty() {
        conn.execute("DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2", params![NS_MANUAL_GENRE, track_id])?;
        return Ok(());
    }
    let value = serde_json::to_string(&ManualGenre { genre, sub, manual: true })?;
    conn.prepare_cached("INSERT OR REPLACE INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at) VALUES (?1, ?2, ?3, ?4)")?
        .execute(params![NS_MANUAL_GENRE, track_id, value, now_unix_secs() as i64])?;
    Ok(())
}

impl LibraryDatabase {
    /// Albums edited before genres were kept separately: whatever genre they show stays.
    /// Which field was edited is not known, so all of them are treated as the person's choice.
    pub fn keep_earlier_manual_genres(&self) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let done: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = 'manual_kept')",
            params![NS_STATE],
            |r| r.get(0),
        )?;
        if done {
            return Ok(0);
        }
        let ids = Self::load_manual_edited_track_ids_conn(&tx);
        let kept = keep_genres_of(&tx, &ids)?;
        tx.execute(
            "INSERT OR REPLACE INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at) VALUES (?1, 'manual_kept', 'true', ?2)",
            params![NS_STATE, now_unix_secs() as i64],
        )?;
        tx.commit()?;
        Ok(kept)
    }

    /// The same for the edited tracks of an imported backup that was made by an earlier version.
    pub fn keep_genres_as_manual(&self, track_ids: &[String]) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let kept = keep_genres_of(&tx, &track_ids.iter().cloned().collect())?;
        tx.commit()?;
        Ok(kept)
    }

    pub fn save_file_genres(&self, genres: &[(String, String)]) -> Result<usize> {
        let now = now_unix_secs() as i64;
        let rows = genres
            .iter()
            .map(|(id, raw)| Ok((id.clone(), serde_json::to_string(raw)?, now)))
            .collect::<Result<Vec<_>>>()?;
        self.kv_cache_set_batch(NS_FILE_GENRE, &rows)
    }

    pub fn genre_inputs(&self) -> Result<GenreInputs> {
        let text = |ns: &str| self.kv_cache_get_all(ns);
        let file = text(NS_FILE_GENRE)?.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_str(&v).ok()?))).collect();
        let manual = text(NS_MANUAL_GENRE)?.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_str(&v).ok()?))).collect();
        let online = text(NS_ONLINE_GENRE)?
            .into_iter()
            .filter_map(|(k, v)| {
                let v: serde_json::Value = serde_json::from_str(&v).ok()?;
                let genre = v["genre"].as_str().filter(|g| !g.is_empty())?.to_string();
                // These were typed by a person and are kept per track
                (v["source"] != "manual").then(|| (k, (genre, v["raw"].as_str().unwrap_or("").to_string())))
            })
            .collect();
        let mut composers: HashMap<String, Vec<String>> = HashMap::new();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT track_id, person_name FROM track_credits WHERE role = 'composer' AND track_id <> ''")?;
        for (id, name) in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.flatten() {
            composers.entry(id).or_default().push(name);
        }
        Ok(GenreInputs { file, manual, online, composers })
    }

    /// Classifies the whole library and stores the genres that changed.
    pub fn refresh_genres(&self) -> Result<GenreClasses> {
        self.keep_earlier_manual_genres()?;
        let mut tracks = self.get_all_tracks()?;
        let before: Vec<String> = tracks.iter().map(|t| t.genre.clone()).collect();
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let inputs = self.genre_inputs()?;
        let classes = classify_library(&catalog, &tracks, &inputs);

        let mut out = GenreClasses { changed: 0, albums: Vec::with_capacity(classes.len()) };
        let mut rows: Vec<(&str, &str)> = Vec::new();
        for (album, class) in catalog.payload.albums.iter().zip(&classes) {
            let mut changed = false;
            for &t in &album.track_indices {
                if before[t as usize] != class.genre && !inputs.manual.contains_key(&tracks[t as usize].id) {
                    rows.push((&tracks[t as usize].id, &class.genre));
                    changed = true;
                }
            }
            out.changed += usize::from(changed);
            if let Some(&first) = album.track_indices.first() {
                out.albums.push((tracks[first as usize].id.clone(), class.genre.clone(), class.sub_genre.clone(), class.source));
            }
        }
        if !rows.is_empty() {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            {
                // The person may have chosen a genre while this was being worked out
                let mut stmt = tx.prepare(
                    "UPDATE tracks SET genre = ?2 WHERE id = ?1
                     AND NOT EXISTS (SELECT 1 FROM metadata_kv_cache WHERE namespace = 'manual_genre' AND entry_key = ?1)",
                )?;
                for (id, genre) in rows {
                    stmt.execute(params![id, genre])?;
                }
            }
            tx.commit()?;
        }
        Ok(out)
    }

    /// Albums whose files have not been read for their genre text: one file, and all tracks it stands for.
    pub fn albums_without_file_genre(&self) -> Result<Vec<(String, Vec<String>)>> {
        let mut tracks = self.get_all_tracks()?;
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let known: HashSet<String> = self.kv_cache_get_all(NS_FILE_GENRE)?.into_keys().collect();
        Ok(catalog
            .payload
            .albums
            .iter()
            .filter(|a| !a.is_tidal)
            .filter_map(|a| {
                let own: Vec<&TrackRecord> = a.track_indices.iter().map(|&t| &tracks[t as usize]).filter(|t| !t.is_tidal).collect();
                let missing: Vec<String> = own.iter().filter(|t| !known.contains(&t.id)).map(|t| t.id.clone()).collect();
                let first = own.iter().find(|t| !known.contains(&t.id))?;
                Some((first.path.clone(), missing))
            })
            .collect())
    }
}

fn keep_genres_of(conn: &Connection, ids: &HashSet<String>) -> Result<usize> {
    let mut kept = 0;
    for id in ids {
        let genre: Option<String> = conn.query_row("SELECT genre FROM tracks WHERE id = ?1", params![id], |r| r.get(0)).ok();
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2)",
            params![NS_MANUAL_GENRE, id],
            |r| r.get(0),
        )?;
        let Some(genre) = genre.filter(|g| !exists && !g.trim().is_empty() && !g.eq_ignore_ascii_case("unknown") && g != UNCLASSIFIED) else { continue };
        save_manual_genre(conn, id, &genre)?;
        kept += 1;
    }
    Ok(kept)
}

/// The genre text of one audio file; empty when it has none.
pub fn read_file_genre(path: &std::path::Path) -> Result<String> {
    use lofty::file::TaggedFileExt;
    use lofty::tag::Accessor;
    let options = lofty::config::ParseOptions::new().read_properties(false).read_cover_art(false);
    let file = crate::tagged::read_tagged_file_with(path, options)?;
    let tag = file.primary_tag().or_else(|| file.first_tag());
    Ok(tag.and_then(|t| t.genre().map(|g| g.to_string())).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::album_edit::AlbumMetadataUpdate;
    use serde_json::json;

    fn track(id: &str, title: &str, album: &str, artist: &str, genre: &str) -> TrackRecord {
        TrackRecord::from_json_value(&json!({
            "id": id, "filePath": format!("D:/m/{artist}/{album}/{id}.flac"), "title": title, "album": album,
            "artist": artist, "albumArtist": artist, "genre": genre, "duration": 200.0
        }))
    }

    fn library(name: &str, tracks: &[TrackRecord]) -> LibraryDatabase {
        let dir = std::env::temp_dir().join(format!("roo_genre_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = LibraryDatabase::open(&dir.join("library.db")).unwrap();
        db.bulk_upsert_tracks(tracks).unwrap();
        db
    }

    fn genre_of(db: &LibraryDatabase, id: &str) -> (String, String) {
        let c = db.refresh_genres().unwrap();
        c.albums.into_iter().find(|a| a.0 == id).map(|a| (a.1, a.2)).unwrap()
    }

    fn file_tags(db: &LibraryDatabase, tags: &[(&str, &str)]) {
        db.save_file_genres(&tags.iter().map(|(i, g)| (i.to_string(), g.to_string())).collect::<Vec<_>>()).unwrap();
    }

    #[test]
    fn test_chosen_genre_survives_everything() {
        let t = track("a", "One", "Symphony of Love", "Someone", "Pop/Rock");
        let db = library("manual", &[t.clone()]);
        file_tags(&db, &[("a", "Classical")]);
        assert_eq!(genre_of(&db, "a").0, "Classical");
        for (typed, genre, sub) in [("Pop/Rock", "Pop/Rock", ""), ("演歌", "International", "enka"), ("Vocal Jazz", "Jazz", "vocal-jazz"), ("流行 / 搖滾", "Pop/Rock", "")] {
            db.update_album_metadata(&AlbumMetadataUpdate { track_ids: vec!["a".into()], genre: Some(typed.into()), ..Default::default() }).unwrap();
            db.bulk_upsert_tracks(&[t.clone()]).unwrap();
            db.update_tracks_partial(&[crate::db::TrackPatch { id: "a".into(), genre: Some("Jazz".into()), ..Default::default() }]).unwrap();
            db.kv_cache_set("online_genre", "symphony of love___someone", r#"{"genre":"Blues","raw":"Blues"}"#, 1).unwrap();
            assert_eq!(genre_of(&db, "a"), (genre.to_string(), sub.to_string()), "{typed}");
            let mut all = db.get_all_tracks().unwrap();
            LibraryCatalog::build_from_tracks(&mut all);
            assert_eq!(all[0].genre, genre);
        }
        // Emptying the field gives the album back to the automatic answer
        db.update_album_metadata(&AlbumMetadataUpdate { track_ids: vec!["a".into()], genre: Some(String::new()), ..Default::default() }).unwrap();
        assert_eq!(genre_of(&db, "a").0, "Classical");
    }

    #[test]
    fn test_genres_edited_in_an_earlier_version_stay() {
        let db = library("earlier", &[track("a", "One", "The Phantom of the Opera", "Someone", "Pop/Rock"), track("b", "Two", "Other", "B", "Pop/Rock")]);
        db.merge_manual_edited_track_ids(&["a".into()]).unwrap();
        file_tags(&db, &[("a", "Soundtrack"), ("b", "Soundtrack")]);
        assert_eq!(genre_of(&db, "a").0, "Pop/Rock");
        assert_eq!(genre_of(&db, "b").0, "Stage & Screen");
    }

    #[test]
    fn test_order_of_the_answers() {
        let db = library("order", &[
            track("tag", "X", "My Country", "Band", "Country"),
            track("web", "X", "Some Album", "Singer", "Pop/Rock"),
            track("none", "X", "Whatever", "Nobody", "Pop/Rock"),
            track("wait", "X", "Unread", "Nobody Else", "Folk"),
            track("s1", "X", "First", "Steady", "Pop/Rock"),
            track("s2", "X", "Second", "Steady", "Pop/Rock"),
            track("s3", "X", "Third", "Steady", "Pop/Rock"),
            track("show", "X", "第26屆台北音響影視大展", "Various Artists", "Stage & Screen"),
            track("intl", "X", "KL International AV Show 2014", "Various Artists", "International"),
        ]);
        file_tags(&db, &[("tag", "Rock"), ("web", "Other"), ("none", "Other"), ("s1", "Blues"), ("s2", "Blues"), ("s3", ""), ("show", ""), ("intl", "")]);
        db.kv_cache_set("online_genre", "some album___singer", r#"{"genre":"Pop/Rock","raw":"基督教音樂","source":"itunes"}"#, 1).unwrap();
        let c = db.refresh_genres().unwrap();
        let of = |id: &str| c.albums.iter().find(|a| a.0 == id).map(|a| (a.1.as_str(), a.3)).unwrap();
        assert_eq!(of("tag"), ("Pop/Rock", GenreSource::File));
        assert_eq!(of("web"), ("Religious", GenreSource::Online));
        assert_eq!(of("none"), (UNCLASSIFIED, GenreSource::Nothing));
        assert_eq!(of("wait"), ("Folk", GenreSource::Waiting));
        assert_eq!(of("s3"), ("Blues", GenreSource::Artist));
        assert_eq!(of("show").0, "Easy Listening");
        assert_eq!(of("intl").0, "Easy Listening");
        assert_eq!(db.refresh_genres().unwrap().changed, 0, "a second run finds nothing to do");
        assert_eq!(db.get_all_tracks().unwrap().iter().find(|t| t.id == "none").unwrap().genre, UNCLASSIFIED);
    }

    #[test]
    fn test_name_of_a_collection_is_not_an_artist() {
        let mut tracks = Vec::new();
        let mut tags = Vec::new();
        let performers = ["Solti", "Mutter", "Kliegel", "Accardo", "Heifetz", "Metallica", "阿吉仔", "The Eagles", "Tone Poets"];
        for (i, performer) in performers.iter().enumerate() {
            let id = format!("c{i}");
            let mut t = track(&id, "X", &format!("{i:03}.Disc {i}人聲綜合測試片"), "棒喝 CD 100", "Classical");
            t.artist = performer.to_string();
            tracks.push(t);
            tags.push((id, if i < 5 { "Classical" } else { "unknown" }));
        }
        // The other albums of the performer do count
        for id in ["e1", "e2"] {
            tracks.push(track(id, "X", id, "The Eagles", "Pop/Rock"));
            tags.push((id.to_string(), "Rock"));
        }
        // A pianist whose tracks name the composers stays an artist
        for (i, composer) in ["Bach", "Mozart", "Unheard Of"].iter().enumerate() {
            let id = format!("g{i}");
            let mut t = track(&id, "X", &format!("Volume {i}"), "Gulda", "Classical");
            t.artist = composer.to_string();
            tracks.push(t);
            tags.push((id, if i < 2 { "Classical" } else { "" }));
        }
        let db = library("collection", &tracks);
        file_tags(&db, &tags.iter().map(|(i, g)| (i.as_str(), *g)).collect::<Vec<_>>());
        assert_eq!(genre_of(&db, "c0").0, "Classical");
        assert_eq!(genre_of(&db, "c5").0, UNCLASSIFIED);
        assert_eq!(genre_of(&db, "c6"), ("Pop/Rock".into(), "taiwanese-pop".into()));
        assert_eq!(genre_of(&db, "c7").0, "Pop/Rock");
        assert_eq!(genre_of(&db, "c8").0, UNCLASSIFIED);
        assert_eq!(genre_of(&db, "g2").0, "Classical");
    }

    #[test]
    fn test_sub_genres() {
        let db = library("subs", &[
            track("zh", "家後", "家後", "江蕙", "Pop/Rock"),
            track("ma", "晴天", "葉惠美", "周杰倫", "Pop/Rock"),
            track("ja", "ひまわり", "DAWN", "Aimer", "Pop/Rock"),
            track("en", "Yellow", "Parachutes", "Coldplay", "Pop/Rock"),
            track("ek", "港", "全曲集", "五木ひろし", "Pop/Rock"),
            track("sy", "Allegro", "Symphony No. 5", "Berliner Philharmoniker", "Classical"),
            track("pf", "Allegro", "Piano Sonatas", "Friedrich Gulda", "Classical"),
        ]);
        file_tags(&db, &[("zh", "Pop"), ("ma", "Pop"), ("ja", "Pop"), ("en", "Pop"), ("ek", "J-Pop"), ("sy", "Classical"), ("pf", "Classical")]);
        for (id, genre, sub) in [
            ("zh", "Pop/Rock", "taiwanese-pop"), ("ma", "Pop/Rock", "mandopop"), ("ja", "Pop/Rock", "j-pop"), ("en", "Pop/Rock", "western-pop"),
            ("ek", "International", "enka"), ("sy", "Classical", "symphony"), ("pf", "Classical", "piano"),
        ] {
            assert_eq!(genre_of(&db, id), (genre.to_string(), sub.to_string()), "{id}");
        }
    }

    #[test]
    fn test_player_page_has_the_same_sub_genres() {
        let js = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../frontend/genre-utils.js")).unwrap();
        for s in &SUB_GENRES {
            assert!(crate::genre::CANONICAL_GENRES.contains(&s.genre) && SUB_GENRES.iter().filter(|x| x.key == s.key).count() == 1, "{}", s.key);
            assert!(js.contains(&format!("['{}', '{}', '{}']", s.key, s.zh, s.en)), "{} is missing in genre-utils.js", s.key);
        }
    }
}
