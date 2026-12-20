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
    tauri_build::build()
}
