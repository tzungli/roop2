use std::collections::{HashMap, HashSet, VecDeque};
use serde::{Deserialize, Serialize};
use crate::analytics::normalize_song_key;
use crate::catalog::{is_unknown_artist_label, LibraryCatalog, RecommendContext};
use crate::credits::person_match_key;
use crate::db::TrackRecord;
use crate::genre::canonicalize_genre;
use crate::identity::is_collective_artist;
use crate::links::{edition_key, is_unnamed_album};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryHistoryItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub year: Option<u32>,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryRecentAlbumItem {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub genre: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryFavoriteAlbumRef {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub year: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryFavoriteTrackRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub duration: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryUserSignals {
    #[serde(default)]
    pub history: Vec<DiscoveryHistoryItem>,
    #[serde(default)]
    pub recent_albums: Vec<DiscoveryRecentAlbumItem>,
    #[serde(default)]
    pub fav_albums: Vec<DiscoveryFavoriteAlbumRef>,
    #[serde(default)]
    pub fav_tracks: Vec<DiscoveryFavoriteTrackRef>,
    #[serde(default)]
    pub fav_album_keys: Vec<String>,
    #[serde(default)]
    pub fav_track_keys: Vec<String>,
    #[serde(default)]
    pub fav_artists: Vec<String>,
    #[serde(default)]
    pub stats_tracks: HashMap<String, f64>,
    #[serde(default)]
    pub stats_albums: HashMap<String, f64>,
    #[serde(default)]
    pub seed: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredAlbumHit {
    pub album_index: u32,
    pub genre: String,
    pub reason_type: String,
    pub seed_album_title: Option<String>,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredTrackHit {
    pub track_index: u32,
    pub album_index: u32,
    pub genre: String,
    pub reason_type: String,
    pub seed_track_title: Option<String>,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredPoolsOutput {
    pub albums: Vec<UnderExploredAlbumHit>,
    pub tracks: Vec<UnderExploredTrackHit>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedMixOutput {
    pub id: String,
    pub name: String,
    pub artist_name: Option<String>,
    pub subtitle: String,
    pub track_indices: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverArtistsOutput {
    pub top_artists: Vec<String>,
    pub top_genres: Vec<String>,
    pub seed_names: Vec<String>,
    pub local_artist_indices: Vec<u32>,
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn from_seed(seed: Option<u64>) -> Self {
        let s = seed.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15)
                .unwrap_or(0x1234_5678_9ABC_DEF0)
        });
        Self(if s == 0 { 0x9E37_79B9_7F4A_7C15 } else { s })
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

#[inline]
fn norm_str(s: &str) -> String {
    s.trim().to_lowercase()
}

#[inline]
fn track_stat_key(t: &TrackRecord) -> String {
    if !t.id.is_empty() {
        t.id.clone()
    } else {
        format!("{}___{}", t.title, t.artist)
    }
}

#[inline]
fn track_identity_key(t: &TrackRecord) -> String {
    if !t.path.trim().is_empty() {
        format!("fp:{}", t.path.trim())
    } else {
        format!("{}___{}___{}", norm_str(&t.title), norm_str(&t.artist), norm_str(&t.album))
    }
}

/// The keys are the ones the page stores: `tidal_…`, `kkbox_…`, `local_…`, or title and artist.
fn is_track_fav(t: &TrackRecord, fav_tracks: &HashSet<String>) -> bool {
    if fav_tracks.is_empty() {
        return false;
    }
    if t.is_tidal {
        let id = t.tidal_id.as_deref().filter(|s| !s.is_empty()).unwrap_or(&t.id).to_lowercase();
        let id = id.strip_prefix("tidal_").unwrap_or(&id);
        if [format!("tidal_{id}"), format!("tidal_tidal_{id}"), format!("tidal:{id}")].iter().any(|k| fav_tracks.contains(k)) {
            return true;
        }
    }
    let path = t.path.trim().replace('\\', "/").to_lowercase();
    (!path.is_empty() && (fav_tracks.contains(&format!("local_{path}")) || fav_tracks.contains(&path)))
        || fav_tracks.contains(&format!("{}___{}", t.title.trim(), t.artist.trim()).to_lowercase())
}

fn build_fav_sets(signals: &DiscoveryUserSignals) -> (HashSet<String>, HashSet<String>, HashSet<String>) {
    let fav_albums: HashSet<String> = signals
        .fav_album_keys
        .iter()
        .map(|k| k.trim().to_lowercase())
        .collect();
    let fav_tracks: HashSet<String> = signals
        .fav_track_keys
        .iter()
        .map(|k| k.trim().replace('\\', "/").to_lowercase())
        .collect();
    let fav_artists: HashSet<String> = signals
        .fav_artists
        .iter()
        .map(|k| norm_str(k))
        .collect();
    (fav_albums, fav_tracks, fav_artists)
}

fn is_album_fav(alb: &crate::catalog::CatalogAlbum, fav_albums: &HashSet<String>) -> bool {
    if fav_albums.is_empty() {
        return false;
    }
    if alb.is_tidal {
        if let Some(ref tid) = alb.tidal_id {
            let k = format!("tidal:{}", tid.trim_start_matches("tidal_album_").trim_start_matches("tidal_")).to_lowercase();
            if fav_albums.contains(&k) {
                return true;
            }
        }
    }
    let k1 = format!("{}___{}", alb.title, alb.artist).to_lowercase();
    let k2 = format!("local:{}||{}", norm_str(&alb.title), norm_str(&alb.artist));
    fav_albums.contains(&k1) || fav_albums.contains(&k2) || fav_albums.contains(&alb.id.to_lowercase())
}

/// What the user listens to, worked out once for every list on the overview page.
struct Taste {
    plays: Vec<f64>,
    /// Interest in each track: plays, how recent they are, and favourites.
    weight: Vec<f64>,
    favourite: Vec<bool>,
    album_plays: Vec<f64>,
    /// Match key and name, strongest first. Compilations are not an artist.
    artists: Vec<(String, String)>,
    genres: Vec<String>,
    /// Albums that were really played, strongest first.
    albums: Vec<usize>,
    tracks_by_artist: HashMap<String, Vec<usize>>,
}

fn artist_key(name: &str) -> String {
    if is_unknown_artist_label(name) || is_collective_artist(name) {
        String::new()
    } else {
        person_match_key(name)
    }
}

/// The same for every copy of a song: album version, best-of, remaster.
fn song_key(t: &TrackRecord) -> (String, String) {
    let title = normalize_song_key(&t.title);
    (person_match_key(&t.artist), if title.is_empty() { norm_str(&t.title) } else { title })
}

fn is_real_genre(genre: &str) -> bool {
    !genre.is_empty() && genre != "Various" && genre != "Unknown"
}

/// Introductions, silence and sound effects do not belong in a playlist.
fn is_song(t: &TrackRecord) -> bool {
    !t.title.trim().is_empty() && !(t.duration > 0.0 && t.duration < 60.0)
}

fn ranked<K: Ord + Clone>(scores: HashMap<K, f64>) -> Vec<K> {
    let mut v: Vec<(K, f64)> = scores.into_iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().map(|(k, _)| k).collect()
}

impl Taste {
    fn new(catalog: &LibraryCatalog, signals: &DiscoveryUserSignals) -> Self {
        let tracks = &catalog.track_records;
        let albums = &catalog.payload.albums;
        let (fav_albums, fav_tracks, fav_artists) = build_fav_sets(signals);

        let mut index_of: HashMap<String, usize> = HashMap::with_capacity(tracks.len() * 2);
        let mut plays = Vec::with_capacity(tracks.len());
        let mut favourite = Vec::with_capacity(tracks.len());
        let mut tracks_by_artist: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, t) in tracks.iter().enumerate() {
            index_of.entry(track_stat_key(t)).or_insert(i);
            index_of.entry(track_identity_key(t)).or_insert(i);
            plays.push(signals.stats_tracks.get(&track_stat_key(t)).copied().unwrap_or(0.0));
            favourite.push(is_track_fav(t, &fav_tracks));
            let key = artist_key(&t.artist);
            if !key.is_empty() {
                tracks_by_artist.entry(key).or_default().push(i);
            }
        }
        let mut weight: Vec<f64> = plays
            .iter()
            .zip(&favourite)
            .map(|(p, fav): (&f64, &bool)| p.min(12.0) + if *fav { 4.0 } else { 0.0 })
            .collect();

        let mut artist_scores: HashMap<String, f64> = HashMap::new();
        let mut artist_names: HashMap<String, String> = HashMap::new();
        let mut genre_scores: HashMap<String, f64> = HashMap::new();
        let mut add_artist = |name: &str, points: f64| {
            let key = artist_key(name);
            if !key.is_empty() && points > 0.0 {
                *artist_scores.entry(key.clone()).or_insert(0.0) += points;
                artist_names.entry(key).or_insert_with(|| name.trim().to_string());
            }
        };
        for (i, h) in signals.history.iter().take(150).enumerate() {
            let recency = if i < 20 { 3.0 } else if i < 60 { 2.0 } else { 1.0 };
            let found = [h.id.clone(), format!("fp:{}", h.file_path.trim()), format!("{}___{}", h.title, h.artist)]
                .iter()
                .find_map(|k| index_of.get(k).copied());
            if let Some(t) = found {
                plays[t] = plays[t].max(1.0);
                weight[t] += recency;
            } else {
                // Streamed without being in the library. The history does not store a genre.
                add_artist(&h.artist, recency);
                if !h.genre.trim().is_empty() {
                    let genre = canonicalize_genre(&h.genre, "", "", &h.title, &h.album, &h.artist, "");
                    *genre_scores.entry(genre.to_string()).or_insert(0.0) += recency;
                }
            }
        }

        let mut album_plays = vec![0.0; albums.len()];
        let mut album_scores: HashMap<usize, f64> = HashMap::new();
        for (i, t) in tracks.iter().enumerate() {
            if weight[i] <= 0.0 {
                continue;
            }
            add_artist(&t.artist, weight[i]);
            if is_real_genre(&t.genre) {
                *genre_scores.entry(t.genre.clone()).or_insert(0.0) += weight[i];
            }
            if let Some(a) = catalog.track_to_album_index.get(i).map(|&a| a as usize).filter(|&a| a < albums.len()) {
                album_plays[a] += plays[i];
                *album_scores.entry(a).or_insert(0.0) += weight[i];
            }
        }
        for (a, alb) in albums.iter().enumerate() {
            if is_album_fav(alb, &fav_albums) {
                add_artist(&alb.artist, 6.0);
                *album_scores.entry(a).or_insert(0.0) += 6.0;
                if is_real_genre(&alb.genre) {
                    *genre_scores.entry(alb.genre.clone()).or_insert(0.0) += 6.0;
                }
            }
        }
        for name in &fav_artists {
            add_artist(name, 8.0);
        }
        album_scores.retain(|&a, _| album_plays[a] > 0.0 && !is_unnamed_album(&albums[a].title));

        let artists = ranked(artist_scores)
            .into_iter()
            .map(|key| {
                // The library's spelling: favourites are stored in lower case
                let name = tracks_by_artist
                    .get(&key)
                    .map(|own| tracks[own[0]].artist.trim().to_string())
                    .unwrap_or_else(|| artist_names[&key].clone());
                (key, name)
            })
            .collect();
        Self {
            plays,
            weight,
            favourite,
            album_plays,
            artists,
            genres: ranked(genre_scores),
            albums: ranked(album_scores),
            tracks_by_artist,
        }
    }

    /// Artists with enough songs for a playlist: those listened to, then the largest in the library.
    fn mix_artists(&self, catalog: &LibraryCatalog, min_songs: usize, wanted: usize) -> Vec<(String, String)> {
        let songs = |key: &str| -> usize {
            self.tracks_by_artist.get(key).map_or(0, |own| {
                own.iter()
                    .map(|&i| &catalog.track_records[i])
                    .filter(|t| is_song(t))
                    .map(song_key)
                    .collect::<HashSet<_>>()
                    .len()
            })
        };
        let mut out: Vec<(String, String)> =
            self.artists.iter().filter(|(key, _)| songs(key) >= min_songs).take(20).cloned().collect();
        if out.len() < wanted {
            let sizes = self.tracks_by_artist.iter().map(|(k, own)| (k.clone(), own.len() as f64)).collect();
            for key in ranked(sizes) {
                if out.len() >= wanted {
                    break;
                }
                if songs(&key) >= min_songs && !out.iter().any(|(k, _)| *k == key) {
                    let name = catalog.track_records[self.tracks_by_artist[&key][0]].artist.trim().to_string();
                    out.push((key, name));
                }
            }
        }
        out
    }
}

/// Unplayed albums by artists the user has not listened to, close to an album they played.
/// Pairs of the album played and the album found, taking turns between the albums played.
fn new_artist_albums(catalog: &LibraryCatalog, taste: &Taste, seeds: &[usize], day: u32) -> Vec<(usize, usize)> {
    let albums = &catalog.payload.albums;
    let known: HashSet<&str> = taste.artists.iter().map(|(k, _)| k.as_str()).collect();
    let context = RecommendContext { day, ..Default::default() };
    let found: Vec<Vec<usize>> = seeds
        .iter()
        .map(|&seed| {
            catalog
                .recommend_similar_albums_with(seed, 30, &context)
                .into_iter()
                .map(|hit| hit.album_index as usize)
                .filter(|&a| {
                    let key = artist_key(&albums[a].artist);
                    !key.is_empty() && !known.contains(key.as_str()) && taste.album_plays[a] <= 0.0
                })
                .collect()
        })
        .collect();
    let longest = found.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = Vec::new();
    let mut artists = HashSet::new();
    for round in 0..longest {
        for (list, &seed) in found.iter().zip(seeds) {
            if let Some(&a) = list.get(round) {
                if artists.insert(artist_key(&albums[a].artist)) {
                    out.push((seed, a));
                }
            }
        }
    }
    out
}

pub fn compute_under_explored_pools(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
) -> UnderExploredPoolsOutput {
    const POOL: usize = 15;
    let mut rng = SplitMix64::from_seed(signals.seed);
    let albums = &catalog.payload.albums;
    let tracks = &catalog.track_records;
    let taste = Taste::new(catalog, signals);

    let mut seeds: Vec<usize> = taste.albums.iter().take(12).copied().collect();
    rng.shuffle(&mut seeds);
    let mut fresh: VecDeque<(usize, usize)> =
        new_artist_albums(catalog, &taste, &seeds, signals.seed.unwrap_or(0) as u32).into();

    let played_editions: HashSet<(String, String)> = (0..albums.len())
        .filter(|&a| taste.album_plays[a] > 0.0)
        .map(|a| (artist_key(&albums[a].artist), edition_key(&albums[a].title)))
        .collect();
    let mut known_artists: Vec<&str> = taste.artists.iter().take(20).map(|(k, _)| k.as_str()).collect();
    rng.shuffle(&mut known_artists);
    let mut unplayed_by_artist: HashMap<String, Vec<usize>> = HashMap::new();
    for (a, alb) in albums.iter().enumerate() {
        let key = artist_key(&alb.artist);
        if !key.is_empty()
            && taste.album_plays[a] <= 0.0
            && !is_unnamed_album(&alb.title)
            && !played_editions.contains(&(key.clone(), edition_key(&alb.title)))
        {
            unplayed_by_artist.entry(key).or_default().push(a);
        }
    }
    let mut known: VecDeque<(usize, usize)> = known_artists
        .iter()
        .filter_map(|key| {
            let seed = taste.albums.iter().copied().find(|&a| artist_key(&albums[a].artist) == *key)?;
            let own = unplayed_by_artist.get(*key)?;
            Some((seed, own[rng.next_u64() as usize % own.len()]))
        })
        .collect();

    let mut picked_albums: Vec<UnderExploredAlbumHit> = Vec::with_capacity(POOL);
    let mut shown_artists: HashSet<String> = HashSet::new();
    let mut shown_albums: HashSet<usize> = HashSet::new();
    while picked_albums.len() < POOL {
        // Two of every five come from artists the user already listens to
        let from_known = matches!(picked_albums.len() % 5, 1 | 3) && !known.is_empty() || fresh.is_empty();
        let Some((seed, a)) = (if from_known { known.pop_front() } else { fresh.pop_front() }) else {
            break;
        };
        if shown_artists.insert(artist_key(&albums[a].artist)) && shown_albums.insert(a) {
            picked_albums.push(UnderExploredAlbumHit {
                album_index: a as u32,
                genre: albums[a].genre.clone(),
                reason_type: if from_known { "artist" } else { "genre" }.to_string(),
                seed_album_title: Some(albums[seed].title.clone()),
                score: (POOL - picked_albums.len()) as f64,
            });
        }
    }
    // Nothing listened to yet, or a small library
    let mut rest: Vec<usize> = unplayed_by_artist.values().flatten().copied().collect();
    rest.sort_unstable();
    rng.shuffle(&mut rest);
    for a in rest {
        if picked_albums.len() >= POOL {
            break;
        }
        if shown_artists.insert(artist_key(&albums[a].artist)) {
            shown_albums.insert(a);
            picked_albums.push(UnderExploredAlbumHit {
                album_index: a as u32,
                genre: albums[a].genre.clone(),
                reason_type: "discovery".to_string(),
                seed_album_title: None,
                score: 0.0,
            });
        }
    }

    // Songs: other albums and other artists than the ones above
    let strongest = |own: &mut dyn Iterator<Item = usize>| -> Option<usize> {
        own.filter(|&i| taste.plays[i] > 0.0).max_by(|&a, &b| taste.weight[a].total_cmp(&taste.weight[b]).then(b.cmp(&a)))
    };
    let mut known_songs: VecDeque<(Option<usize>, usize)> = VecDeque::new();
    for key in &known_artists {
        let Some(own) = taste.tracks_by_artist.get(*key) else { continue };
        let heard: HashSet<_> = own.iter().filter(|&&i| taste.plays[i] > 0.0).map(|&i| song_key(&tracks[i])).collect();
        let left: Vec<usize> = own
            .iter()
            .copied()
            .filter(|&i| {
                is_song(&tracks[i])
                    && !heard.contains(&song_key(&tracks[i]))
                    && !shown_albums.contains(&(catalog.track_to_album_index[i] as usize))
            })
            .collect();
        let seed = strongest(&mut own.iter().copied());
        if !left.is_empty() && seed.is_some() {
            known_songs.push_back((seed, left[rng.next_u64() as usize % left.len()]));
        }
    }
    let mut fresh_songs: VecDeque<(Option<usize>, usize)> = VecDeque::new();
    for (seed, a) in fresh {
        let own: Vec<usize> = albums[a].track_indices.iter().map(|&i| i as usize).filter(|&i| is_song(&tracks[i])).collect();
        if !own.is_empty() {
            let seed = strongest(&mut albums[seed].track_indices.iter().map(|&i| i as usize));
            fresh_songs.push_back((seed, own[rng.next_u64() as usize % own.len()]));
        }
    }
    let mut picked_tracks: Vec<UnderExploredTrackHit> = Vec::with_capacity(POOL);
    let mut song_artists: HashSet<String> = HashSet::new();
    let mut add_song = |seed: Option<usize>, i: usize, reason: &str, out: &mut Vec<UnderExploredTrackHit>| {
        let album = catalog.track_to_album_index[i];
        if (album as usize) < albums.len() && song_artists.insert(artist_key(&tracks[i].artist)) {
            out.push(UnderExploredTrackHit {
                track_index: i as u32,
                album_index: album,
                genre: tracks[i].genre.clone(),
                reason_type: reason.to_string(),
                seed_track_title: seed.map(|s| tracks[s].title.clone()),
                score: POOL.saturating_sub(out.len()) as f64,
            });
        }
    };
    while picked_tracks.len() < POOL {
        let from_known = matches!(picked_tracks.len() % 5, 1 | 3) && !known_songs.is_empty() || fresh_songs.is_empty();
        let Some((seed, i)) = (if from_known { known_songs.pop_front() } else { fresh_songs.pop_front() }) else {
            break;
        };
        add_song(seed, i, if from_known { "artist" } else { "genre" }, &mut picked_tracks);
    }
    if picked_tracks.len() < POOL {
        let mut rest: Vec<usize> = (0..tracks.len())
            .filter(|&i| taste.plays[i] <= 0.0 && is_song(&tracks[i]) && !artist_key(&tracks[i].artist).is_empty())
            .collect();
        rng.shuffle(&mut rest);
        for i in rest {
            if picked_tracks.len() >= POOL {
                break;
            }
            add_song(None, i, "discovery", &mut picked_tracks);
        }
    }

    UnderExploredPoolsOutput { albums: picked_albums, tracks: picked_tracks }
}

/// Fills playlists without repeating a song, also not between playlists of one set.
struct MixBuilder<'a> {
    catalog: &'a LibraryCatalog,
    taste: &'a Taste,
    rng: SplitMix64,
    used: HashSet<(String, String)>,
}

impl MixBuilder<'_> {
    /// Random order in which songs the user knows and songs they have not played take turns.
    fn balanced(&mut self, pool: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let (mut heard, mut fresh): (Vec<usize>, Vec<usize>) = pool
            .into_iter()
            .filter(|&i| is_song(&self.catalog.track_records[i]))
            .partition(|&i| self.taste.weight[i] > 0.0);
        self.rng.shuffle(&mut heard);
        self.rng.shuffle(&mut fresh);
        let mut out = Vec::with_capacity(heard.len() + fresh.len());
        let (mut heard, mut fresh) = (heard.into_iter(), fresh.into_iter());
        loop {
            match (heard.next(), fresh.next()) {
                (None, None) => return out,
                (a, b) => out.extend(a.into_iter().chain(b)),
            }
        }
    }

    /// Adds songs until `picked` holds `size`, with at most `per_artist` and `per_album` of each.
    fn add(&mut self, picked: &mut Vec<u32>, pool: &[usize], size: usize, per_artist: usize, per_album: usize) {
        let mut artists: HashMap<String, usize> = HashMap::new();
        let mut albums: HashMap<u32, usize> = HashMap::new();
        for &i in pool {
            if picked.len() >= size {
                break;
            }
            let t = &self.catalog.track_records[i];
            let album = self.catalog.track_to_album_index[i];
            let key = song_key(t);
            if artists.get(&key.0).copied().unwrap_or(0) >= per_artist
                || albums.get(&album).copied().unwrap_or(0) >= per_album
                || self.used.contains(&key)
            {
                continue;
            }
            *artists.entry(key.0.clone()).or_insert(0) += 1;
            *albums.entry(album).or_insert(0) += 1;
            self.used.insert(key);
            picked.push(i as u32);
        }
    }

    fn by_artist(&mut self, key: &str, size: usize) -> Vec<u32> {
        let taste = self.taste;
        let pool = self.balanced(taste.tracks_by_artist.get(key).into_iter().flatten().copied());
        let mut picked = Vec::with_capacity(size);
        for per_album in [2, 4, usize::MAX] {
            self.add(&mut picked, &pool, size, usize::MAX, per_album);
        }
        picked
    }

    fn filtered(&mut self, size: usize, per_artist: usize, keep: impl Fn(usize, &TrackRecord) -> bool) -> Vec<u32> {
        let tracks = &self.catalog.track_records;
        let pool = self.balanced((0..tracks.len()).filter(|&i| keep(i, &tracks[i])));
        let mut picked = Vec::with_capacity(size);
        for (artist, album) in [(per_artist, 1), (per_artist, 2), (4, 4), (usize::MAX, usize::MAX)] {
            // A small pool may repeat an artist sooner than leave the list almost empty
            if artist == per_artist || picked.len() < 8 {
                self.add(&mut picked, &pool, size, artist, album);
            }
        }
        picked
    }
}

pub fn generate_daily_artist_mixes(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
) -> Vec<GeneratedMixOutput> {
    const MIX_IDS: [&str; 3] = ["dailymix_01", "dailymix_02", "dailymix_03"];
    const MIX_SIZE: usize = 10;
    let taste = Taste::new(catalog, signals);
    let mut artists = taste.mix_artists(catalog, MIX_SIZE, MIX_IDS.len());
    if artists.len() < MIX_IDS.len() {
        artists = taste.mix_artists(catalog, 1, MIX_IDS.len());
    }
    let mut mixes = MixBuilder { catalog, taste: &taste, rng: SplitMix64::from_seed(signals.seed), used: HashSet::new() };
    mixes.rng.shuffle(&mut artists);

    artists
        .into_iter()
        .zip(MIX_IDS)
        .map(|((key, name), id)| {
            let picked = mixes.by_artist(&key, MIX_SIZE);
            let mut album_names: Vec<&str> = Vec::new();
            for &i in &picked {
                let album = catalog.track_records[i as usize].album.trim();
                if !album.is_empty() && !album_names.contains(&album) {
                    album_names.push(album);
                }
            }
            let subtitle = if album_names.is_empty() {
                format!("每日精選 • {} 首", picked.len())
            } else {
                format!(
                    "精選自《{}》{} • {} 首",
                    album_names[..album_names.len().min(2)].join("》、《"),
                    if album_names.len() > 2 { "等專輯" } else { "" },
                    picked.len()
                )
            };
            GeneratedMixOutput { id: id.to_string(), name: name.clone(), artist_name: Some(name), subtitle, track_indices: picked }
        })
        .collect()
}

pub fn generate_monthly_roop_mixes(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
) -> Vec<GeneratedMixOutput> {
    const MIX_SIZE: usize = 18;
    /// Songs by the artist themselves in "… 與同風格精選".
    const OWN_SONGS: usize = 6;
    const ENOUGH: usize = 8;
    let tracks = &catalog.track_records;
    if tracks.is_empty() {
        return Vec::new();
    }
    let taste = Taste::new(catalog, signals);
    let day = signals.seed.unwrap_or(0) as u32;
    let mut mixes = MixBuilder { catalog, taste: &taste, rng: SplitMix64::from_seed(signals.seed), used: HashSet::new() };

    // Lists 1, 2, 6 and 7 are about one artist each, 3, 4 and 8 about one genre each
    let artists = taste.mix_artists(catalog, ENOUGH, 4);
    let mut genre_sizes: HashMap<String, f64> = HashMap::new();
    for t in tracks.iter().filter(|t| is_real_genre(&t.genre) && is_song(t)) {
        *genre_sizes.entry(t.genre.clone()).or_insert(0.0) += 1.0;
    }
    let large = |g: &String| genre_sizes.get(g).is_some_and(|&n| n >= ENOUGH as f64);
    let mut genres: Vec<String> = taste.genres.iter().filter(|g| large(g)).cloned().collect();
    for g in ranked(genre_sizes.clone()) {
        if large(&g) && !genres.contains(&g) {
            genres.push(g);
        }
    }

    let anything = |mixes: &mut MixBuilder| ("精選綜合推薦".to_string(), mixes.filtered(MIX_SIZE, 1, |_, _| true));
    let similar = |mixes: &mut MixBuilder, n: usize| {
        let Some((key, name)) = artists.get(n) else { return anything(mixes) };
        let mut own = mixes.by_artist(key, OWN_SONGS);
        let own_albums: Vec<usize> = taste
            .albums
            .iter()
            .copied()
            .chain(own.iter().map(|&i| catalog.track_to_album_index[i as usize] as usize))
            .filter(|&a| catalog.payload.albums.get(a).is_some_and(|alb| artist_key(&alb.artist) == *key))
            .take(3)
            .collect();
        let context = RecommendContext { day, ..Default::default() };
        let mut others: Vec<usize> = own_albums
            .iter()
            .flat_map(|&a| catalog.recommend_similar_albums_with(a, 30, &context))
            .map(|hit| hit.album_index as usize)
            .filter(|&a| !artist_key(&catalog.payload.albums[a].artist).is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        others.sort_unstable();
        let pool = mixes.balanced(
            others.iter().flat_map(|&a| &catalog.payload.albums[a].track_indices).map(|&i| i as usize),
        );
        let before = own.len();
        for most in [1, 2] {
            mixes.add(&mut own, &pool, MIX_SIZE, most, most);
        }
        if own.len() == before {
            let more = mixes.by_artist(key, MIX_SIZE - before);
            own.extend(more);
            return (format!("{} 焦點合輯", name), own);
        }
        mixes.rng.shuffle(&mut own[1..]);
        (format!("{} 與同風格精選", name), own)
    };
    let focus = |mixes: &mut MixBuilder, n: usize| match artists.get(n) {
        Some((key, name)) => (format!("{} 焦點合輯", name), mixes.by_artist(key, MIX_SIZE)),
        None => anything(mixes),
    };
    let style = |mixes: &mut MixBuilder, n: usize| match genres.get(n) {
        Some(g) => (format!("{} 精選曲風", g), mixes.filtered(MIX_SIZE, 2, |_, t| t.genre == *g)),
        None => anything(mixes),
    };

    let mut lists = vec![similar(&mut mixes, 0), focus(&mut mixes, 1), style(&mut mixes, 0), style(&mut mixes, 1)];
    lists.push((
        "發燒與收藏精選".to_string(),
        mixes.filtered(MIX_SIZE, 2, |i, t| {
            taste.favourite[i] || t.bits_per_sample >= 24 || t.sample_rate > 48_000
        }),
    ));
    lists.push(similar(&mut mixes, 2));
    lists.push(focus(&mut mixes, 3));
    lists.push(style(&mut mixes, 2));
    lists.push(("未播遺珠精選".to_string(), mixes.filtered(MIX_SIZE, 1, |i, _| taste.plays[i] <= 0.0)));
    let mut late = Vec::with_capacity(MIX_SIZE);
    for genre in ["Jazz", "Classical", "Vocal", "Easy Listening", "New Age", "Blues"] {
        late.extend(mixes.filtered(MIX_SIZE / 6, 1, |_, t| t.genre == genre));
    }
    if late.len() < MIX_SIZE {
        let more = mixes.filtered(MIX_SIZE - late.len(), 1, |_, t| {
            matches!(t.genre.as_str(), "Jazz" | "Classical" | "Vocal" | "Easy Listening" | "New Age" | "Blues")
        });
        late.extend(more);
    }
    mixes.rng.shuffle(&mut late);
    lists.push(("深夜探索精選".to_string(), late));

    lists
        .into_iter()
        .enumerate()
        .map(|(n, (subtitle, picked))| {
            let id = format!("roopmix_{:02}", n + 1);
            // A small library runs out of songs for a list of its own
            let (subtitle, picked) = if picked.len() < tracks.len().min(ENOUGH) {
                mixes.used.clear();
                anything(&mut mixes)
            } else {
                (subtitle, picked)
            };
            GeneratedMixOutput { name: id.clone(), id, artist_name: None, subtitle, track_indices: picked }
        })
        .collect()
}

pub fn generate_daily_recommended_albums(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
    limit: usize,
) -> Vec<u32> {
    let albums = &catalog.payload.albums;
    if albums.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut rng = SplitMix64::from_seed(signals.seed);

    let mut recent_genres = HashSet::new();
    let mut recent_artists = HashSet::new();
    let mut recent_albums = HashSet::new();
    for h in signals.history.iter().take(30) {
        let g = norm_str(&h.genre);
        if !g.is_empty() && g != "various" {
            recent_genres.insert(g);
        }
        if !h.artist.trim().is_empty() && !is_unknown_artist_label(&h.artist) {
            recent_artists.insert(norm_str(&h.artist));
        }
        if !h.album.trim().is_empty() {
            recent_albums.insert(norm_str(&h.album));
        }
    }

    let mut scored: Vec<(f64, u32)> = albums
        .iter()
        .enumerate()
        .map(|(idx, alb)| {
            let mut score = 10.0;
            if recent_genres.contains(&norm_str(&alb.genre)) {
                score += 50.0;
            }
            if recent_artists.contains(&norm_str(&alb.artist)) {
                score += 40.0;
            }
            if recent_albums.contains(&norm_str(&alb.title)) {
                score += 20.0;
            }
            if alb.is_lossless {
                score += 10.0;
            }
            score += rng.next_f64() * 60.0;
            (score, idx as u32)
        })
        .collect();

    let take_n = limit.min(scored.len());
    if scored.len() > take_n {
        scored.select_nth_unstable_by(take_n - 1, |a, b| b.0.total_cmp(&a.0));
        scored.truncate(take_n);
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

pub fn compute_discover_artists(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
    limit: usize,
) -> DiscoverArtistsOutput {
    let tracks = &catalog.track_records;
    let albums = &catalog.payload.albums;
    let artists = &catalog.payload.artists;

    let mut track_by_key: HashMap<String, (&str, &str)> = HashMap::with_capacity(tracks.len());
    let mut track_by_path: HashMap<&str, (&str, &str)> = HashMap::with_capacity(tracks.len());
    for t in tracks {
        let k = track_stat_key(t);
        track_by_key.insert(k, (t.artist.as_str(), t.genre.as_str()));
        if !t.path.is_empty() {
            track_by_path.insert(t.path.as_str(), (t.artist.as_str(), t.genre.as_str()));
        }
    }
    let mut album_by_id: HashMap<String, (&str, &str)> = HashMap::with_capacity(albums.len());
    for alb in albums {
        let k = if !alb.id.is_empty() {
            alb.id.clone()
        } else {
            format!("{}___{}", alb.title, alb.artist)
        };
        album_by_id.insert(k, (alb.artist.as_str(), alb.genre.as_str()));
        album_by_id
            .entry(format!("{}___{}", alb.title, alb.artist))
            .or_insert((alb.artist.as_str(), alb.genre.as_str()));
    }

    let mut artist_score: HashMap<String, (String, f64)> = HashMap::new();
    let mut genre_score: HashMap<String, f64> = HashMap::new();

    let mut add_artist = |name: &str, w: f64| {
        if name.trim().is_empty() || is_unknown_artist_label(name) {
            return;
        }
        let norm = norm_str(name);
        artist_score
            .entry(norm)
            .and_modify(|e| e.1 += w)
            .or_insert_with(|| (name.trim().to_string(), w));
    };
    let mut add_genre = |g: &str, w: f64, title: &str, album: &str, artist: &str| {
        let cg = canonicalize_genre(g, "", "", title, album, artist, "");
        if !cg.is_empty() && cg != "Various" && cg != "Unknown" {
            *genre_score.entry(cg.to_string()).or_insert(0.0) += w;
        }
    };

    for h in &signals.history {
        add_artist(&h.artist, 3.0);
        let found = (!h.file_path.is_empty())
            .then(|| track_by_path.get(h.file_path.as_str()).copied())
            .flatten()
            .or_else(|| (!h.id.is_empty()).then(|| track_by_key.get(&h.id).copied()).flatten())
            .or_else(|| track_by_key.get(&format!("{}___{}", h.title, h.artist)).copied());
        if let Some((_, g)) = found {
            add_genre(g, 3.0, &h.title, &h.album, &h.artist);
        } else {
            add_genre(&h.genre, 3.0, &h.title, &h.album, &h.artist);
        }
    }

    for alb in signals.recent_albums.iter().take(10) {
        add_artist(&alb.artist, 2.0);
        add_genre(&alb.genre, 2.0, &alb.title, &alb.title, &alb.artist);
    }

    for (k, &cnt) in &signals.stats_tracks {
        if let Some(&(art, g)) = track_by_key.get(k) {
            add_artist(art, cnt);
            add_genre(g, cnt, "", "", art);
        } else if let Some((_, art)) = k.split_once("___") {
            add_artist(art, cnt);
        }
    }
    for (k, &cnt) in &signals.stats_albums {
        if let Some(&(art, g)) = album_by_id.get(k) {
            add_artist(art, cnt);
            add_genre(g, cnt, "", "", art);
        }
    }

    let mut top_artists_scored: Vec<(String, f64)> = artist_score.into_values().collect();
    top_artists_scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let top_artists: Vec<String> = top_artists_scored.into_iter().map(|(n, _)| n).collect();

    let mut top_genres_scored: Vec<(String, f64)> = genre_score.into_iter().collect();
    top_genres_scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let top_genres: Vec<String> = top_genres_scored.into_iter().map(|(g, _)| g).collect();

    let seed_names: Vec<String> = top_artists.iter().take(6).map(|n| norm_str(n)).collect();
    let exclude_norm: HashSet<String> = seed_names.iter().cloned().collect();

    let mut artist_idx_by_norm: HashMap<String, usize> = HashMap::with_capacity(artists.len());
    for (idx, a) in artists.iter().enumerate() {
        let n = norm_str(&a.name);
        if !n.is_empty() {
            artist_idx_by_norm.entry(n).or_insert(idx);
        }
    }

    let mut seed_genres: HashSet<String> = top_genres.iter().take(4).cloned().collect();
    for sn in &seed_names {
        if let Some(&a_idx) = artist_idx_by_norm.get(sn) {
            for &tidx in &artists[a_idx].track_indices {
                let g = &tracks[tidx as usize].genre;
                if !g.is_empty() && g != "Various" && g != "Unknown" {
                    seed_genres.insert(g.clone());
                }
            }
        }
    }

    let mut scored_related: Vec<(f64, u32)> = Vec::new();
    for (idx, art) in artists.iter().enumerate() {
        let n = norm_str(&art.name);
        if n.is_empty() || exclude_norm.contains(&n) || is_unknown_artist_label(&art.name) {
            continue;
        }
        let mut score = 0.0;
        let mut counted: HashSet<&str> = HashSet::new();
        for &tidx in &art.track_indices {
            let g = tracks[tidx as usize].genre.as_str();
            if !g.is_empty() && seed_genres.contains(g) && counted.insert(g) {
                score += 5.0;
            }
        }
        if score > 0.0 {
            score += (art.albums.len() as f64) * 0.1;
            scored_related.push((score, idx as u32));
        }
    }
    scored_related.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut local_artist_indices: Vec<u32> = scored_related
        .into_iter()
        .take(limit)
        .map(|(_, idx)| idx)
        .collect();
    if local_artist_indices.len() < limit {
        for seed in &top_artists {
            if local_artist_indices.len() >= limit {
                break;
            }
            if let Some(&a_idx) = artist_idx_by_norm.get(&norm_str(seed)) {
                let idx_u32 = a_idx as u32;
                if !local_artist_indices.contains(&idx_u32) {
                    local_artist_indices.push(idx_u32);
                }
            }
        }
    }
    if local_artist_indices.is_empty() {
        let mut fallback: Vec<(usize, u32)> = artists
            .iter()
            .enumerate()
            .filter(|(_, a)| !is_unknown_artist_label(&a.name))
            .map(|(i, a)| (a.albums.len(), i as u32))
            .collect();
        fallback.sort_by(|a, b| b.0.cmp(&a.0));
        local_artist_indices = fallback.into_iter().take(limit).map(|(_, i)| i).collect();
    }

    DiscoverArtistsOutput {
        top_artists: top_artists.into_iter().take(6).collect(),
        top_genres: top_genres.into_iter().take(4).collect(),
        seed_names,
        local_artist_indices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_discovery_engines_generate_expected_outputs() {
        let mut tracks = vec![
            TrackRecord::from_json_value(&json!({
                "id": "t1", "filePath": r"D:\M\A1\01.flac", "title": "Song 1",
                "artist": "Miles Davis", "album": "Kind of Blue", "genre": "Jazz", "year": 1959, "duration": 240.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t2", "filePath": r"D:\M\A2\01.flac", "title": "Song 2",
                "artist": "Bill Evans", "album": "Waltz for Debby", "genre": "Jazz", "year": 1961, "duration": 260.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t3", "filePath": r"D:\M\A3\01.flac", "title": "Song 3",
                "artist": "John Coltrane", "album": "Blue Train", "genre": "Jazz", "year": 1957, "duration": 300.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t4", "filePath": r"D:\M\A4\01.flac", "title": "Song 4",
                "artist": "Chet Baker", "album": "Chet", "genre": "Jazz", "year": 1959, "duration": 210.0,
                "bitsPerSample": 24, "sampleRate": 96000
            })),
        ];
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let mut stats_tracks = HashMap::new();
        stats_tracks.insert("t1".to_string(), 5.0);
        let signals = DiscoveryUserSignals {
            history: vec![DiscoveryHistoryItem {
                id: "t1".into(),
                title: "Song 1".into(),
                artist: "Miles Davis".into(),
                album: "Kind of Blue".into(),
                genre: "Jazz".into(),
                ..Default::default()
            }],
            stats_tracks,
            seed: Some(42),
            ..Default::default()
        };

        let pools = compute_under_explored_pools(&catalog, &signals);
        // Everything but the album that was played
        assert_eq!(pools.albums.len(), 3);
        assert_eq!(pools.tracks.len(), 3);
        assert!(pools.albums.iter().all(|h| catalog.payload.albums[h.album_index as usize].title != "Kind of Blue"));

        let daily_mixes = generate_daily_artist_mixes(&catalog, &signals);
        assert_eq!(daily_mixes.len(), 3);

        let roop_mixes = generate_monthly_roop_mixes(&catalog, &signals);
        assert_eq!(roop_mixes.len(), 10);
        assert!(roop_mixes.iter().all(|m| !m.track_indices.is_empty()));

        let daily_recs = generate_daily_recommended_albums(&catalog, &signals, 5);
        assert_eq!(daily_recs.len(), 4);

        let discover = compute_discover_artists(&catalog, &signals, 10);
        assert_eq!(discover.top_artists.first().map(String::as_str), Some("Miles Davis"));
        assert!(!discover.local_artist_indices.is_empty());
    }

    /// Twelve artists per genre with two albums of ten songs, and one large compilation.
    fn library() -> LibraryCatalog {
        let mut tracks = Vec::new();
        let mut add = |artist: &str, album: &str, genre: &str, title: String, year: u32| {
            let id = format!("t{}", tracks.len());
            tracks.push(TrackRecord::from_json_value(&json!({
                "id": id, "filePath": format!(r"D:\M\{artist}\{album}\{title}.flac"), "title": title, "artist": artist,
                "album": album, "genre": genre, "year": year, "duration": 240.0, "bitsPerSample": 24
            })));
        };
        for genre in ["Pop/Rock", "Jazz", "Classical"] {
            for a in 0..12 {
                let artist = format!("{} Artist {}", genre, ["Ada", "Ben", "Cleo", "Dan", "Eve", "Finn", "Gus", "Hal", "Ida", "Jon", "Kim", "Lou"][a]);
                for album in ["First", "Second"] {
                    for n in 0..10 {
                        add(&artist, &format!("{album} of {artist}"), genre, format!("{album} song {n}"), 2000 + a as u32 % 5);
                    }
                }
            }
        }
        for n in 0..400 {
            add("Various Artists", "Big Box", "Pop/Rock", format!("Hit {n}"), 2001);
        }
        LibraryCatalog::build_from_tracks(&mut tracks)
    }

    /// One Jazz album played, as the page sends it: the history has no genre.
    fn jazz_listener(catalog: &LibraryCatalog) -> DiscoveryUserSignals {
        let heard: Vec<&TrackRecord> =
            catalog.track_records.iter().filter(|t| t.album == "First of Jazz Artist Ada").collect();
        DiscoveryUserSignals {
            history: heard
                .iter()
                .map(|t| DiscoveryHistoryItem {
                    id: t.id.clone(),
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    ..Default::default()
                })
                .collect(),
            stats_tracks: heard.iter().map(|t| (t.id.clone(), 1.0)).collect(),
            seed: Some(7),
            ..Default::default()
        }
    }

    #[test]
    fn test_history_without_genre_is_not_pop() {
        let catalog = library();
        let taste = Taste::new(&catalog, &jazz_listener(&catalog));
        assert_eq!(taste.genres, ["Jazz"]);
        assert_eq!(taste.artists.len(), 1);
        // A streamed track that is not in the library and has no genre
        let signals = DiscoveryUserSignals {
            history: vec![DiscoveryHistoryItem { title: "X".into(), artist: "Y".into(), ..Default::default() }],
            ..Default::default()
        };
        assert!(Taste::new(&catalog, &signals).genres.is_empty());
    }

    #[test]
    fn test_favourite_tracks_use_the_keys_of_the_page() {
        let catalog = library();
        let t = &catalog.track_records[0];
        for key in [
            format!("local_{}", t.path.to_lowercase().replace('\\', "/")),
            format!("{}___{}", t.title, t.artist).to_lowercase(),
        ] {
            assert!(is_track_fav(t, &HashSet::from([key])));
        }
        let tidal = TrackRecord::from_json_value(&json!({"id": "tidal_12", "isTidal": true, "tidalId": "12", "title": "A", "artist": "B"}));
        assert!(is_track_fav(&tidal, &HashSet::from(["tidal_12".to_string()])));
        assert!(!is_track_fav(&tidal, &HashSet::from(["tidal_13".to_string()])));
    }

    #[test]
    fn test_recommended_works_are_unheard_and_mostly_new_artists() {
        let catalog = library();
        let pools = compute_under_explored_pools(&catalog, &jazz_listener(&catalog));
        let album = |h: &UnderExploredAlbumHit| &catalog.payload.albums[h.album_index as usize];
        assert!(pools.albums.iter().all(|h| album(h).title != "First of Jazz Artist Ada" && album(h).title != "Big Box"));
        assert!(pools.albums.iter().filter(|h| h.reason_type == "genre").all(|h| album(h).genre == "Jazz" && album(h).artist != "Jazz Artist Ada"));
        assert_eq!(pools.albums.iter().filter(|h| h.reason_type == "artist").count(), 1);
        let artists: HashSet<&str> = pools.albums.iter().map(|h| album(h).artist.as_str()).collect();
        assert_eq!(artists.len(), pools.albums.len());
        let same_day = compute_under_explored_pools(&catalog, &jazz_listener(&catalog));
        assert!(pools.albums.iter().zip(&same_day.albums).all(|(a, b)| a.album_index == b.album_index));
    }

    #[test]
    fn test_playlists_match_their_names() {
        let catalog = library();
        let mixes = generate_monthly_roop_mixes(&catalog, &jazz_listener(&catalog));
        let songs = |n: usize| mixes[n].track_indices.iter().map(|&i| &catalog.track_records[i as usize]).collect::<Vec<_>>();

        assert_eq!(mixes[0].subtitle, "Jazz Artist Ada 與同風格精選");
        assert_eq!(songs(0).iter().filter(|t| t.artist == "Jazz Artist Ada").count(), 6);
        assert!(songs(0).len() > 12 && songs(0).iter().all(|t| t.genre == "Jazz"));
        for n in [1, 6] {
            let name = mixes[n].subtitle.strip_suffix(" 焦點合輯").expect("one artist");
            assert!(songs(n).iter().all(|t| t.artist == name));
        }
        assert_eq!(mixes[2].subtitle, "Jazz 精選曲風");
        for n in [2, 3, 7] {
            let genre = mixes[n].subtitle.strip_suffix(" 精選曲風").expect("one genre");
            assert!(songs(n).iter().all(|t| t.genre == genre));
        }
        assert!(mixes.iter().all(|m| !m.subtitle.contains("Various")));
        let all: Vec<_> = (0..mixes.len()).flat_map(songs).map(song_key).collect();
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());

        let daily = generate_daily_artist_mixes(&catalog, &jazz_listener(&catalog));
        assert!(daily.iter().any(|m| m.name == "Jazz Artist Ada"));
        assert!(daily.iter().all(|m| m.name != "Various Artists" && m.track_indices.len() == 10));
    }
}
