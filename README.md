# rooPlayer — Audiophile Music Media Manager

[![Release](https://img.shields.io/github/v/release/tzungli/roop2?color=6c63ff&label=Release)](https://github.com/tzungli/roop2/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%7C%20macOS-0078D6)](#下載與安裝)
[![Built with](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Tauri%202-dea584)](#專案架構)
[![License](https://img.shields.io/badge/License-MIT-green)](LICENSE)

**rooPlayer** 是一款以 **Rust + Tauri 2** 原生打造的發燒級高解析音樂管理與播放程式。結合 64-bit 浮點多相升頻與 DSD512 調變 DSP 核心、Windows WASAPI 獨佔位元完美輸出、多區域 DLNA / AirPlay 無損串流、21 大類曲風音樂庫與全螢幕區網網頁顯示器（Web Display），在極低記憶體佔用下提供純粹的 Hi-Res 聆聽體驗。

---

## 核心功能亮點

### 1. 純 Rust 64-bit 發燒級 DSP 升頻與 DSD512 調變 (`crates/roo-dsp`)
- **旗艦升頻濾波器組**：
  - `poly-sinc-ext2`、`poly-sinc-ext3 (apod)`、`poly-sinc-gauss-long`（511-Taps 高斯多相 FIR）、`poly-sinc-gauss-xla`、`sinc-M`、`sinc-L`（131,070x 分段 FFT 多相濾波器）、`pure-flat`（-160 dB 止帶衰減）、Kaiser-Sinc、Gaussian 與 Hermite 插值（含 自迴歸模型削波修復 與真實峰值防削波保護）。
  - 支援 **線性相位 / 最小相位**（FFT 希爾伯特轉換 Hilbert Transform），並提供自訂濾波器參數與即時頻率響應預覽。
- **1-bit DSD64 ~ DSD512 調變引擎與進階量化抖動**：
  - 內建旗艦 5 階與 7 階 Trellis 調變器 **`Trellis7-M8`**（AVX2 M=8/L=64 寬束 Trellis，支援 DSD64～DSD256）、**`ASDM5EC-super 512+fs`** 與 **`ASDM7EC-super 512+fs`**（AVX2 FMA 向量化加速、Stage-1B 1.4112 MHz 抗鏡像多相 FIR、`Xoshiro256PlusPlus` + HP-Gauss 抖動、0 dBFS 軟限幅穩定防護）。
  - 另提供 5 階 / 7 階 CIFFR 調變器、15-tap Terhardt/ISO-226 LNS15、Pole-Zero / Tweeter-Safe Pole-Zero（`Pole-Zero Safe`）防飽和雜訊整形抖動、R2R `DAC 位元深度`（16/18/20/24/32-bit）量化，以及選用的 30 kHz / 40 kHz 超音波濾波器（預設關閉，僅作用於高解析來源）。
- **類比處理與模擬（Analog Processing & Emulation）**：整合「電台音質強化（Radio Enhancer）」與「黑膠／盤帶／卡帶」類比音色模擬，採用高速 Padé 運算與漸進式串流游標熱更新技術，播放中切換參數零停頓即時生效，並同步支援本機、DLNA、TIDAL 與 Spotify Connect。
- **參數化等化器（PEQ）與空間校正卷積（Convolution）**：
  - Direct Form II Transposed 雙二階濾波器（Peaking / Shelf / Highpass / Lowpass / Notch / Bandpass）。
  - 多段式 FFT 分割卷積引擎（Partitioned Overlap-Save），支援載入自訂空間校正脈衝響應（IR）WAV 檔。

### 2. 多區域獨立輸出與無損網路串流 (`crates/roo-output` / `roo-dlna` / `roo-airplay` / `roo-streamer`)
- **原生 Windows ASIO 與 WASAPI 獨佔模式**：直接呼叫原生 ASIO 驅動程式與 Windows COM API（`IAudioClient` / `IAudioRenderClient`），支援 Native 1-bit DSD / DoP 與 44.1 kHz 至 768 kHz+ PCM Bit-Perfect 輸出，並具備依取樣率與 PCM／DSD 模式切換自動調整的硬體鎖相靜音 Pre-roll 與防起播截斷緩衝機制。
- **DLNA / UPnP、AirPlay 串流與多房間群組同步播放**：
  - 支援 SSDP / mDNS 區網探索與快取暖啟動（< 100 ms 迅速喚醒已知設備）、無縫預載（Gapless Queueing）、AirPlay 1 (RAOP) 無損 ALAC 串流（含封面推送與即時緩衝沖刷）。
  - 支援**多房間群組同步播放（Zone Grouping）**，可將「本機 + DLNA」或「多台 DLNA」綁定為單一群組同步播放同一首曲目；各輸出區域與群組均支援獨立播控與音量調節，並內建 **22 款 Hi-Fi 廠牌裝置 SVG 圖示**自動辨識（如 NAD、Nagra、MBL、ESOTERIC、TEAC、Yamaha、Dynaudio 等）。
- **漸進式 HTTP 串流與 OpenSubsonic 媒體伺服器**：內嵌非阻塞 HTTP 引擎（通訊埠 `39840`），支援 HTTP 206 Range 分段串流、高碼率 DSD256／DSD512 啟動 16 MiB 無節流預填緩衝與 36 MiB 記憶體滑動視窗（消除首曲開頭緊湊頓挫），以及相容 Subsonic / OpenSubsonic (`/rest/*`) 之遠端曲庫串流（可選套用 `rooDSP` 漸進式升頻與 Tailscale HTTPS 一鍵遠端存取）。
- **無線串流接收與外部音訊／應用程式音訊擷取**：內建 AirPlay 1 (RAOP) 接收器、DLNA MediaRenderer 接收器（完整 UPnP AVTransport / RenderingControl / ConnectionManager SCPD、GENA 事件訂閱、多網卡區網 SSDP 宣告，相容 BubbleUPnP 等控制端）、**Spotify Connect 接收器（Soloist + Windows Process Loopback）**（支援常駐背景監聽、即時 WebSocket 換曲同步、播放期間自動靜音系統輸出防回授、異常結束後自動重新啟動、手機端隨機／循環同步、DLNA 換歌不中斷選項、DLNA 封面與曲目資訊推送，並可由下方播放列控制播放），以及 Windows WASAPI 外部音訊輸入／System Loopback／**應用程式音訊擷取（Windows Process Loopback）**，可直接鎖定單一播放程式將音訊匯入 `rooDSP` 升頻並轉送至本機獨佔、DLNA 或 AirPlay 區域播放。
- **OpenHome 與 Windows 格式快捷切換**：支援 OpenHome 接收與輸出，DLNA 的 WAV 串流會附上曲目資訊與封面，並可從輸出選單直接切換 Windows 裝置格式。

### 3. Hi-Fi 音響模式（Deck / Visualiser）與外部網頁顯示器（Web Display）
- **擬真音響播放介面**：內建可隨時切換的「音響模式」分頁，提供 5 款擬真硬體播放器外觀（黑膠唱盤、15 IPS 盤帶機、卡帶機、D-50、PC Engine CD-ROM²）與 **12 款發燒級即時 VU 表頭**（涵蓋雙指針經典 VU、線性光學 VU、L-590AXII / L-509Z、MA12000、E-6000 與 Symphonia 雙圓形錶頭等）。
- **外部網頁顯示器（Web Display）**：於 **設定 → 分享與顯示** 一鍵啟用，自動提供區網專屬網址（`http://<區網IP>:39840/display/`），區網內任意電腦、平板或智慧電視瀏覽器皆可全螢幕顯示專輯封面、動態模糊背景、曲目／藝人／專輯／年份、播放區域與 Hi-Res 音質標籤、60 FPS 平滑進度條與即時同步滾動歌詞。

### 4. 智慧音樂庫、21 大類曲風與線上串流整合 (`crates/roo-library` / `crates/roo-decoder`)
- **原生無損解碼**：WAV（PCM 16/24/32-bit、IEEE Float 32/64-bit）、AIFF/AIFC、DSF/DFF（SACD DSD 原始位元流）、FLAC、MP3、AAC、M4A，並內建 TIDAL CMAF ISO-BMFF 無損解封器。
- **本機與 NAS / SMB 曲庫**：多執行緒高速掃描本機資料夾與 Windows Samba / UNC 共享路徑，SQLite 本機資料庫持久化索引與 M3U/M3U8 播放清單；支援**僅更新本機資料庫（原始音訊完全唯讀、TIDAL 雲端專輯禁止更動）的專輯資料與封面編輯器**（支援本機選圖、拖曳／剪貼簿貼上、網址預覽與 iTunes / MusicBrainz 搜尋複製帶入），並提供完整 `.json` 資料庫匯出／匯入（包含我的最愛、播放清單、評分、製作人員狀態、手動編輯保護清單與 `custom_*` 自訂封面跨機還原）。
- **TIDAL 與 KKBOX 線上整合與全站 Tonal Studio 現代簡約介面**：全站（總覽、瀏覽、詳情、TIDAL/KKBOX、MUSE DSP 與設定中心）採用統一的「Tonal Studio」無框線雙色帶設計，支援瀏覽、收藏、串流播放與多段專輯封面尺寸（「最小」至「大」）；總覽頁提供每日精選（Daily Pick）、每日 3 組歌手合輯與每 3 天自動更新的 10 組個人化精選歌單（`roopmix_01`～`roopmix_10`）。
- **網路電台與 Podcast**：內建網路電台（含 HE-AAC）與 Podcast 訂閱、下載及 OPML 匯入／匯出，播放控制整合於下方播放列。
- **播放佇列與快取管理**：支援編輯播放佇列與搜尋本機歌曲；TIDAL 與 Spotify 播放快取可設定容量上限與存放位置。
- **21 大類音樂類型專頁**：馬賽克曲風卡片與完整「音樂類型詳情頁」（曲風簡介、8 欄精簡專輯與藝術家列表、12 張新發行專輯），無對應本機專輯時自動由 TIDAL / KKBOX / iTunes 取得封面，並於背景自動透過 iTunes / MusicBrainz 補齊曲風標籤。
- **多來源專輯元資料、藝術家肖像與同步歌詞**：整合 TIDAL / TiVo、KKBOX TW、iTunes TW、MusicBrainz / Discogs 專輯評分（支援於設定頁自訂 Discogs Personal Access Token 並保留預設回退查詢）、中文維基百科（含曲目表詞曲編曲解析）、維基百科與百度百科，並具備統一按來源限流防護與繁簡自動轉換；同步歌詞支援 LRCLIB 與多來源滾動歌詞及繁中翻譯。

### 5. 設定中心、系統列與自動更新
- **設定頁面**：包含「一般」、「音訊輸出」（2 欄式裝置卡片一鍵啟用／停用）、「曲庫」、「串流服務」、「接收與擷取」、「分享與顯示」、「支援的裝置」、「音訊處理流程」（各音源的 DSP 處理順序圖）與「說明」分頁。
- **桌面體驗**：支援關閉視窗縮小至 Windows 系統狀態列（Close-to-Tray）、單一執行個體保護（Single Instance）、深色／淺色雙主題與繁體中文／英文介面切換。
- **自動更新與安全驗證**：內建 GitHub Releases 版本檢查，並以適用於目前系統的 SHA-256 校驗檔驗證下載內容；以 MSIX 形式從 Microsoft Store（`\WindowsApps\`）安裝時，會停用程式內更新並交由 Store 管理。

---

## 下載與安裝

請前往 [GitHub Releases](https://github.com/tzungli/roop2/releases/latest) 下載最新版本（目前為 **`v0.3.6`**，Windows 執行檔皆以 `--profile dist` 編譯）：

- **`rooPlayer_0.3.6_x64-setup.exe`** — Windows NSIS 安裝程式（推薦，支援 `/S` 靜默安裝與程式內更新）
- **`rooPlayer_0.3.6_x64_en-US.msi`** — Windows MSI 安裝程式（支援 `/quiet /norestart` 靜默安裝）
- **`rooPlayer_0.3.6_x64-offline-installer.exe`** — Windows 離線安裝程式（內含 WebView2，安裝時不需網路，支援 `/S` 靜默安裝；依 Microsoft Store 的獨立安裝檔規定製作）
- **`rooplayer-0.3.6-windows-x64-portable.exe`** — Windows x64 免安裝可攜版單一執行檔
- **`rooPlayer_0.3.6_macos_arm64.dmg`** / **`rooPlayer_0.3.6_macos_x64.dmg`** — macOS（Apple Silicon / Intel）映像檔
- **`SHA256SUMS.txt`** — 各檔案的 SHA-256 校驗碼

Windows 版需要支援 AVX2 與 FMA 的處理器。安裝檔目前沒有數位簽章，第一次執行時 Windows SmartScreen 可能顯示警告，請先核對 SHA-256 校驗碼。

從舊版升級時，曲庫、歌單、最愛、評分與設定都會保留；`v0.3.6` 第一次啟動會先把曲庫資料庫備份成 `library.db.bak-v6`，再升級格式。

---

## 專案架構

```text
ROO-RUST-ANT2/
├── crates/
│   ├── roo-dsp/       # 64-bit 多相/FFT 升頻濾波器、ASDM5EC/7EC-super 512+fs DSD 調變、PEQ、FFT 卷積
│   ├── roo-decoder/   # WAV / AIFF / FLAC / DSF / DFF / MP3 / AAC / TIDAL CMAF 原生解碼器
│   ├── roo-output/    # Windows WASAPI 獨佔模式音訊輸出引擎
│   ├── roo-streamer/  # 漸進式 HTTP 音訊串流伺服器與全螢幕網頁顯示器 (/display/)
│   ├── roo-dlna/      # DLNA / UPnP 裝置探索與 AVTransport / RenderingControl 控制
│   ├── roo-airplay/   # AirPlay 探索與無損 ALAC 串流
│   ├── roo-slimproto/ # Squeezelite（SlimProto）播放器伺服器與 PCM、DSD 串流
│   └── roo-library/   # 本機 / SMB 多執行緒掃描、標籤解析與 SQLite 索引
├── src-tauri/         # Tauri 2 主程式、系統列、單一執行個體、自動更新與 IPC 指令
└── frontend/          # 前端介面（HTML / CSS / Vanilla JS + tauri-shim.js）
```

---

## 從原始碼編譯與打包

### 開發模式啟動
```bash
cargo run -p rooplayer
```
或在專案根目錄雙擊執行 `啟動軟體.bat`。

### 設定 KKBOX 金鑰（選用）
KKBOX 功能需要 [KKBOX Open API](https://developer.kkbox.com/) 的金鑰，在編譯時寫入程式。請把 `.env.example` 複製成專案根目錄的 `.env`，填入 `KKBOX_CLIENT_ID` 與 `KKBOX_CLIENT_SECRET`；也可以改用同名的環境變數，環境變數優先。`.env` 不會進入 Git。沒有金鑰仍可編譯，只是 KKBOX 會顯示未內建金鑰。

### 編譯獨立執行檔（Release / Dist 極致效能版）
```bash
# 一般 Release 編譯（target/release/rooplayer.exe）
cargo build --release -p rooplayer

# Full-LTO 單一 CGU 發行版（target/dist/rooplayer.exe，重度 DSD/FIR 效能提升 10–25%）
cargo build --profile dist -p rooplayer
```

### 建置 Windows 安裝程式（NSIS / MSI）
```bash
npx --yes @tauri-apps/cli@2 build -- --profile dist
```
產物位於 `target/dist/bundle/nsis/` 與 `target/dist/bundle/msi/`。

### 建置離線安裝程式（供 Microsoft Store 使用）
```bash
npx --yes @tauri-apps/cli@2 build --bundles nsis --config src-tauri/tauri.microsoftstore.conf.json -- --profile dist
```
這份設定會把 WebView2 離線安裝程式包進安裝檔。產物與一般安裝程式同名，請先移走一般安裝程式再建置。依 [Microsoft Store 規定](https://learn.microsoft.com/windows/apps/publish/publish-your-app/msi/app-package-requirements)，EXE／MSI 送審前，安裝檔與其中所有執行檔還必須以受信任憑證簽章。

---

## 隱私權與授權

- **隱私權政策**：本軟體零遙測、零廣告追蹤，所有曲庫與設定僅儲存於本機，詳見 [PRIVACY.md](PRIVACY.md)。
- **授權條款**：詳見 [LICENSE](LICENSE)。
