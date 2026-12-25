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

fn main() {
    embed_build_keys();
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
