/// Values compiled into the program without being written in the public source.
const BUILD_KEYS: [(&str, &str); 3] =
    [("KKBOX_CLIENT_ID", "KKBOX"), ("KKBOX_CLIENT_SECRET", "KKBOX"), ("ACOUSTID_APP_KEY", "Recognising songs by sound")];
const ENV_FILE: &str = "../.env";

/// Reads `name` from `.env` text (`NAME=value`, optional quotes, `#` comment lines).
fn env_file_value(text: &str, name: &str) -> Option<String> {
    text.trim_start_matches('\u{feff}').lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == name).then(|| value.trim().trim_matches(['"', '\'']).trim().to_string())
    })
}

/// Passes the build keys to rustc: environment variable first, then the git-ignored `.env`.
/// A build without them still succeeds. Never print a value in a warning.
fn embed_build_keys() {
    // Watched even when absent, so that creating the file later triggers a rebuild.
    println!("cargo:rerun-if-changed={ENV_FILE}");
    let env_file = std::fs::read_to_string(ENV_FILE).unwrap_or_default();
    for (name, feature) in BUILD_KEYS {
        println!("cargo:rerun-if-env-changed={name}");
        let value = std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| env_file_value(&env_file, name).filter(|v| !v.is_empty()));
        match value {
            Some(v) => println!("cargo:rustc-env={name}={}", v.trim()),
            None => println!("cargo:warning={name} is not set; {feature} will be unavailable in this build"),
        }
    }
}

/// "2026-12-26 07:30" in Taiwan, which is UTC+8 all year.
fn taiwan_time(unix_secs: u64) -> String {
    let minutes = (unix_secs + 8 * 3600) / 60;
    let (day_minutes, mut days) = (minutes % 1440, minutes / 1440);
    let is_leap = |y: u64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let mut year = 1970;
    while days >= 365 + u64::from(is_leap(year)) {
        days -= 365 + u64::from(is_leap(year));
        year += 1;
    }
    let lengths = [31, 28 + u64::from(is_leap(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 0;
    while days >= lengths[month] {
        days -= lengths[month];
        month += 1;
    }
    format!("{year}-{:02}-{:02} {:02}:{:02}", month + 1, days + 1, day_minutes / 60, day_minutes % 60)
}

/// The player shows when it was built beside its version, so that builds of the same version can
/// be told apart. Published versions (`--profile dist`, or built on GitHub) show the version only,
/// and debug builds too, for they would otherwise be compiled again every time.
fn embed_build_time() {
    println!("cargo:rerun-if-env-changed=CI");
    let out_dir = std::env::var("OUT_DIR").unwrap_or_default().replace('\\', "/");
    if std::env::var_os("CI").is_some() || !out_dir.contains("/release/build/") {
        return;
    }
    // A file that never exists: the time is taken anew at every build
    println!("cargo:rerun-if-changed={out_dir}/always");
    if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        println!("cargo:rustc-env=ROOPLAYER_BUILD_TIME={}", taiwan_time(now.as_secs()));
    }
}

fn main() {
    embed_build_keys();
    embed_build_time();
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/icon.png");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    println!("cargo:rerun-if-changed=icons/128x128.png");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    println!("cargo:rerun-if-changed=../frontend/index.html");
    println!("cargo:rerun-if-changed=../frontend/style.css");
    println!("cargo:rerun-if-changed=../frontend/app.js");
    println!("cargo:rerun-if-changed=../frontend/nav-history.js");
    println!("cargo:rerun-if-changed=../frontend/tidal-service.js");
    println!("cargo:rerun-if-changed=../frontend/tidal-edits.js");
    println!("cargo:rerun-if-changed=../frontend/tidal-artist.js");
    println!("cargo:rerun-if-changed=../frontend/missing-files.js");
    println!("cargo:rerun-if-changed=../frontend/tauri-shim.js");
    println!("cargo:rerun-if-changed=../frontend/i18n.js");
    println!("cargo:rerun-if-changed=../frontend/i18n-messages-en.js");
    println!("cargo:rerun-if-changed=../frontend/genre-utils.js");
    println!("cargo:rerun-if-changed=../frontend/device-icons.js");
    println!("cargo:rerun-if-changed=../frontend/credits-matcher.js");
    println!("cargo:rerun-if-changed=../frontend/signal-flow.js");
    println!("cargo:rerun-if-changed=../frontend/identify.js");
    println!("cargo:rerun-if-changed=../frontend/net-activity.js");
    println!("cargo:rerun-if-changed=../frontend/album-editor.js");
    println!("cargo:rerun-if-changed=../frontend/album-merge.js");
    println!("cargo:rerun-if-changed=../frontend/album-sound.js");
    println!("cargo:rerun-if-changed=../frontend/explore.js");
    println!("cargo:rerun-if-changed=../frontend/lyrics-backdrop.js");
    println!("cargo:rerun-if-changed=../frontend/room-correction.js");
    println!("cargo:rerun-if-changed=../frontend/room-measure.js");
    tauri_build::build()
}
