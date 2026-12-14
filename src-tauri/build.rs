use std::collections::HashMap;
use std::path::Path;

fn load_dotenv_map(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(content) = std::fs::read_to_string(path) else {
        return map;
    };
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val = v.trim().trim_matches('"').trim_matches('\'').trim();
        map.insert(key.to_string(), val.to_string());
    }
    map
}

fn resolve_secret(name: &str, dotenv: &HashMap<String, String>) -> String {
    if let Ok(v) = std::env::var(name) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    dotenv.get(name).cloned().unwrap_or_default()
}

fn obfuscate_bytes(input: &str, salt: u8) -> Vec<u8> {
    input
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            let mask = salt
                .wrapping_add((i as u8).wrapping_mul(37))
                .wrapping_add(((i >> 3) as u8).wrapping_mul(13));
            b ^ mask
        })
        .collect()
}

fn generate_discogs_embedded() {
    println!("cargo:rerun-if-env-changed=ROO_DISCOGS_CONSUMER_KEY");
    println!("cargo:rerun-if-env-changed=ROO_DISCOGS_CONSUMER_SECRET");
    println!("cargo:rerun-if-changed=../.env");

    let dotenv = load_dotenv_map(Path::new("../.env"));
    let key = resolve_secret("ROO_DISCOGS_CONSUMER_KEY", &dotenv);
    let secret = resolve_secret("ROO_DISCOGS_CONSUMER_SECRET", &dotenv);

    let (key_obf, secret_obf) = if !key.is_empty() && !secret.is_empty() {
        (obfuscate_bytes(&key, 0x5A), obfuscate_bytes(&secret, 0xA7))
    } else {
        (Vec::new(), Vec::new())
    };

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR not set");
    let dest = Path::new(&out_dir).join("discogs_embedded.rs");
    let code = format!(
        "const DISCOGS_KEY_OBF: &[u8] = &{:?};\nconst DISCOGS_SECRET_OBF: &[u8] = &{:?};\n",
        key_obf, secret_obf
    );
    std::fs::write(&dest, code).expect("failed to write discogs_embedded.rs");
}

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/icon.png");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    println!("cargo:rerun-if-changed=icons/128x128.png");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    println!("cargo:rerun-if-changed=../frontend/index.html");
    println!("cargo:rerun-if-changed=../frontend/style.css");
    println!("cargo:rerun-if-changed=../frontend/app.js");
    println!("cargo:rerun-if-changed=../frontend/tidal-service.js");
    println!("cargo:rerun-if-changed=../frontend/tauri-shim.js");
    println!("cargo:rerun-if-changed=../frontend/i18n.js");
    println!("cargo:rerun-if-changed=../frontend/i18n-messages-en.js");
    println!("cargo:rerun-if-changed=../frontend/genre-utils.js");
    println!("cargo:rerun-if-changed=../frontend/device-icons.js");
    println!("cargo:rerun-if-changed=../frontend/credits-matcher.js");
    generate_discogs_embedded();
    tauri_build::build()
}
