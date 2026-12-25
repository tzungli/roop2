//! Tells the page when, and about what, online sources are being asked. TIDAL has its own sign.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Topic {
    Albums,
    Genres,
    Credits,
    Artists,
    Ratings,
    Intro,
    Portraits,
    Lyrics,
    /// Everything that does not say what it is for.
    Online,
}

/// Long jobs pause for up to 1.5 seconds between two requests, and the sign must not blink meanwhile.
const LINGER: Duration = Duration::from_millis(2200);

tokio::task_local! {
    static TOPIC: Topic;
}

/// Names what the requests of this work are for. A task started with `tokio::spawn` inside it needs its own name.
pub(crate) async fn about<F: Future>(topic: Topic, work: F) -> F::Output {
    TOPIC.scope(topic, work).await
}

struct Entry {
    running: usize,
    /// Which end of a request this topic is waiting to disappear for.
    ending: u64,
}

#[derive(Default)]
struct Shown {
    topics: BTreeMap<Topic, Entry>,
    ends: u64,
}

struct Tracker {
    shown: Mutex<Shown>,
    linger: Duration,
    publish: Box<dyn Fn(Vec<Topic>) + Send + Sync>,
}

impl Tracker {
    fn new(linger: Duration, publish: impl Fn(Vec<Topic>) + Send + Sync + 'static) -> Self {
        Self { shown: Mutex::default(), linger, publish: Box::new(publish) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn topics(&self) -> Vec<Topic> {
        self.lock().topics.keys().copied().collect()
    }

    fn begin(&'static self, topic: Topic) -> Running {
        let mut shown = self.lock();
        let known = shown.topics.len();
        shown.topics.entry(topic).or_insert(Entry { running: 0, ending: 0 }).running += 1;
        if shown.topics.len() != known {
            // Sent while locked, so that the page gets the changes in their order
            (self.publish)(shown.topics.keys().copied().collect());
        }
        Running { tracker: self, topic }
    }

    fn end(&'static self, topic: Topic) {
        let mut shown = self.lock();
        shown.ends += 1;
        let ending = shown.ends;
        let Some(entry) = shown.topics.get_mut(&topic) else { return };
        entry.running -= 1;
        entry.ending = ending;
        if entry.running > 0 {
            return;
        }
        drop(shown);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(self.linger).await;
            let mut shown = self.lock();
            if shown.topics.get(&topic).is_some_and(|e| e.running == 0 && e.ending == ending) {
                shown.topics.remove(&topic);
                (self.publish)(shown.topics.keys().copied().collect());
            }
        });
    }
}

/// One request under way. It counts until this is dropped, also when the work is cancelled.
pub(crate) struct Running {
    tracker: &'static Tracker,
    topic: Topic,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.tracker.end(self.topic);
    }
}

static APP: OnceLock<AppHandle> = OnceLock::new();
static TRACKER: LazyLock<Tracker> = LazyLock::new(|| {
    Tracker::new(LINGER, |topics| {
        if let Some(app) = APP.get() {
            let _ = app.emit("net:activity", topics);
        }
    })
});

pub fn register_app(app: AppHandle) {
    let _ = APP.set(app);
}

/// Keep the result for as long as the request takes.
#[must_use]
pub(crate) fn begin() -> Running {
    TRACKER.begin(TOPIC.try_with(|t| *t).unwrap_or(Topic::Online))
}

/// Like `begin`, for addresses that may also belong to TIDAL or to this network.
#[must_use]
pub(crate) fn begin_for(url: &str) -> Option<Running> {
    is_online_source(url).then(begin)
}

fn is_online_source(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else { return false };
    let Some(host) = url.host_str() else { return false };
    let host = host.to_ascii_lowercase();
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(ip) => !(ip.is_loopback() || ip.is_private() || ip.is_link_local()),
            std::net::IpAddr::V6(ip) => !ip.is_loopback(),
        };
    }
    host.contains('.') && !host.ends_with(".local") && host != "tidal.com" && !host.ends_with(".tidal.com")
}

/// For a page that was loaded while something was already running.
#[tauri::command]
pub fn net_activity_topics() -> Vec<Topic> {
    TRACKER.topics()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tracker(linger_ms: u64) -> (&'static Tracker, Arc<Mutex<Vec<Vec<Topic>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let tracker = Tracker::new(Duration::from_millis(linger_ms), move |t| log.lock().unwrap().push(t));
        (Box::leak(Box::new(tracker)), seen)
    }

    #[tokio::test]
    async fn test_requests_in_a_row_are_one_period() {
        let (tracker, seen) = tracker(300);
        for _ in 0..4 {
            drop(tracker.begin(Topic::Albums));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(*seen.lock().unwrap(), vec![vec![Topic::Albums]], "no blinking between requests");
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert_eq!(*seen.lock().unwrap(), vec![vec![Topic::Albums], vec![]]);
    }

    #[tokio::test]
    async fn test_topics_end_on_their_own_and_cancelled_work_ends_too() {
        let (tracker, seen) = tracker(20);
        let lyrics = tracker.begin(Topic::Lyrics);
        let job = tokio::spawn(async move {
            let _running = tracker.begin(Topic::Genres);
            std::future::pending::<()>().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(tracker.topics(), vec![Topic::Genres, Topic::Lyrics]);
        job.abort();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(tracker.topics(), vec![Topic::Lyrics], "a long request stays");
        drop(lyrics);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(seen.lock().unwrap().last().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_requests_know_what_they_are_for() {
        let topic = about(Topic::Ratings, async { begin().topic }).await;
        assert_eq!((topic, begin().topic), (Topic::Ratings, Topic::Online));
    }

    #[test]
    fn test_tidal_and_this_network_do_not_count() {
        for url in ["https://api.deezer.com/x", "https://zh.wikipedia.org/w/api.php", "https://nottidal.com/", "http://8.8.8.8/a"] {
            assert!(is_online_source(url), "{url}");
        }
        for url in ["https://api.tidal.com/v1/x", "https://resources.tidal.com/a.jpg", "http://127.0.0.1:1/cover", "http://localhost:1/", "http://192.168.1.4/a", "http://nas.local/a", "nothing"] {
            assert!(!is_online_source(url), "{url}");
        }
    }
}
