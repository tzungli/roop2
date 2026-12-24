<div align="center">

<img src="frontend/icon.png" width="96" alt="rooPlayer 圖示">

# rooPlayer

**Windows 與 macOS 的高解析音樂播放器：管理自己的曲庫，用內建的 rooDSP 調整聲音，再送到電腦、DAC 或家裡的網路播放器。**

[![Release](https://img.shields.io/github/v/release/tzungli/roop2?color=6c63ff&label=Release)](https://github.com/tzungli/roop2/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%7C%20macOS-0078D6)](#下載與安裝)
[![Built with](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Tauri%202-dea584)](#從原始碼編譯)
[![License](https://img.shields.io/badge/License-MIT-green)](LICENSE)

[下載與安裝](#下載與安裝) · [開始使用](#開始使用) · [來源與輸出](#來源與輸出) · [功能介紹](#功能介紹) · [v0.3.7 新增](#v037-新增) · [從原始碼編譯](#從原始碼編譯)

<img src="docs/images/overview.webp" width="900" alt="rooPlayer 總覽頁：左側是曲庫與線上串流選單，中間是近期新增的專輯與稍後聆聽，下方是播放列">

</div>

- **一個曲庫**：本機資料夾、NAS、TIDAL、網路電台與 Podcast 都在同一個介面播放。
- **多種輸出**：WASAPI 獨佔、ASIO、DLNA／UPnP、OpenHome 與 AirPlay，也能讓多個區域一起播放。
- **看得見的音訊處理**：升頻、DSD、等化器、空間校正與類比模擬都可以個別開關；全部關閉時，WASAPI 獨佔與 ASIO 可位元完美輸出。
- **好看的播放畫面**：同步歌詞、黑膠與卡帶等音響外觀、VU 表，以及給電視或平板用的網頁顯示器。

> [!NOTE]
> 目前的正式版是 **v0.3.7**。截圖取自發布前的開發版本，部分細節可能與正式版略有不同；圖中的專輯、藝人、封面與量測資料都是自製的示範內容。

## 下載與安裝

到 [GitHub Releases](https://github.com/tzungli/roop2/releases/latest) 下載適合的檔案：

| 系統 | 檔案 | 說明 |
| --- | --- | --- |
| Windows（推薦） | `rooPlayer_0.3.7_x64-setup.exe` | 安裝程式，支援程式內更新 |
| Windows | `rooplayer-0.3.7-windows-x64-portable.exe` | 免安裝，下載後直接執行 |
| Windows | `rooPlayer_0.3.7_x64_en-US.msi` | MSI 安裝程式 |
| Windows（無網路） | `rooPlayer_0.3.7_x64-offline-installer.exe` | 內含 WebView2，安裝時不需網路 |
| macOS（Apple 晶片） | `rooPlayer_0.3.7_macos_arm64.dmg` | 映像檔 |
| macOS（Intel） | `rooPlayer_0.3.7_macos_x64.dmg` | 映像檔 |

- **處理器**：Windows 版需要支援 AVX2 與 FMA 的 64 位元處理器。
- **Windows SmartScreen 警告**：安裝檔目前沒有數位簽章，第一次執行時可能出現警告。請先用同一頁的 `SHA256SUMS.txt` 核對檔案。
- **macOS 的差異**：WASAPI、ASIO、Spotify Connect、系統音訊擷取與麥克風量測只有 Windows 版提供。v0.3.7 的 macOS 版尚未在實機上測試。
- **從舊版升級**：曲庫、歌單、最愛、評分與設定都會保留。從 v0.3.5 升級時，第一次啟動會先把資料庫備份成 `library.db.bak-v6` 再升級；v0.3.6 與 v0.3.7 的資料庫格式相同。

<details>
<summary>靜默安裝</summary>

`setup.exe` 與離線安裝程式使用 `/S`，MSI 使用 `/quiet /norestart`。

</details>

## 開始使用

1. **加入音樂**：在左側選單開啟「本機資料夾管理」選擇音樂資料夾；NAS 則到「網路資料夾設定」。程式只會讀取音樂檔，不會修改。
2. **選擇輸出**：按播放列右側的裝置圖示，選擇電腦輸出、DAC 或網路播放器。找不到裝置時，到「設定 → 音訊輸出」啟用。
3. **播放**：點選專輯中的曲目。按播放列左側的封面，可以開啟歌詞與音響模式。
4. **調整聲音（選用）**：按裝置卡片上的「DSP」開啟 rooDSP。每個輸出區域各有自己的設定。

## 來源與輸出

```mermaid
flowchart LR
  subgraph S["來源"]
    A["本機與 NAS 檔案"]
    B["TIDAL"]
    C["網路電台"]
    D["AirPlay／DLNA 接收"]
    E["Spotify Connect<br>系統音訊擷取"]
  end
  subgraph P["rooDSP：各項可個別開關"]
    F["音量與餘量"] --> G["等化器、Crossfeed<br>空間校正"] --> H["PCM 或 DSD 升頻"]
  end
  subgraph O["輸出"]
    I["WASAPI 獨佔／ASIO"]
    J["系統輸出"]
    K["DLNA／OpenHome"]
    L["AirPlay"]
    M["Squeezelite"]
  end
  A & B & C & D & E --> F
  H --> I & J & K & L & M
```

### 可以播放什麼

| 來源 | 說明 |
| --- | --- |
| 音樂檔 | FLAC、WAV、AIFF、MP3、AAC、M4A、OGG、DSF、DFF |
| NAS | Windows 共用資料夾（SMB） |
| TIDAL | 瀏覽、搜尋、收藏與播放，需要自己的 TIDAL 帳號 |
| KKBOX | 瀏覽與搜尋，提供 30 秒試聽 |
| 網路電台與 Podcast | 電台搜尋（含 HE-AAC）；Podcast 訂閱、下載與 OPML 匯入／匯出 |
| AirPlay、DLNA 接收 | 讓手機或其他 App 把音樂送進 rooPlayer。AirPlay 需另外準備金鑰檔，步驟在「設定 → 接收與擷取」 |
| Spotify Connect（Windows） | 需自行向 Spotify 取得 `soloist.exe` 與 API Key，rooPlayer 不隨附 |
| 系統音訊擷取（Windows） | 擷取輸入裝置、系統聲音或單一應用程式 |

### 可以送到哪裡

| 輸出 | PCM | DSD |
| --- | --- | --- |
| ASIO（Windows） | 依裝置，最高 768 kHz | 原生 DSD 或 DoP |
| WASAPI 獨佔（Windows） | 依裝置，最高 768 kHz | DoP |
| 系統輸出 | 有音訊處理時最高 96 kHz | 轉為 PCM |
| DLNA／UPnP、OpenHome | 依裝置，最高 768 kHz | 依裝置，原生 DSD 或 DoP |
| AirPlay | 44.1 kHz／16-bit 無損（ALAC） | 轉為 PCM |
| Squeezelite | 依播放器 | 依播放器，音量 100% 時可送 DSD |

「本機＋DLNA」或多台 DLNA 可以組成群組一起播放，並分別調整延遲與音量。

## 功能介紹

### 歌詞與播放畫面

<img src="docs/images/lyrics.webp" width="900" alt="全螢幕同步歌詞，背景是緩慢飄動的專輯封面">

- 讀取本機歌詞，或從網路尋找同步歌詞，並可對照繁體中文翻譯。
- 每首歌會從 20 種由專輯封面組成的動態背景中挑選一種。

### 音響模式

<img src="docs/images/hifi-mode.webp" width="900" alt="音響模式：左側黑膠唱盤轉動專輯封面，右側是雙指針 VU 表">

- 5 種外觀：黑膠唱盤、盤帶機、卡帶機、D-50 與 PC-E。
- 12 種即時 VU 表，包含指針、光柱、LED、示波器，以及 L-590AXII、L-509Z、MA12000、E-6000 與 Symphonia 樣式。
- **網頁顯示器**：區域網路內的電視、平板或另一台電腦，用瀏覽器就能全螢幕顯示封面、進度與歌詞。網址在「設定 → 分享與顯示」。

### rooDSP 音訊處理

<img src="docs/images/roodsp.webp" width="900" alt="rooDSP 的取樣率轉換頁：PCM 與 DSD 升頻、轉換濾波器、調變器、位元深度與抖動">

- **升頻**：PCM 最高 768 kHz，或轉為 DSD64 至 DSD512。提供 10 種轉換濾波器與 6 種 DSD 調變器，內部以 64-bit 浮點運算。
- **音量與保護**：ReplayGain 音量平衡、動態餘量、真峰值保護與削波修復。
- **耳機與聆聽**：Crossfeed、ISO 226 等響度、聲道延遲、平衡與極性。
- **類比模擬**：黑膠、盤帶與卡帶音色，以及適合低位元率電台的音質強化。
- **DSF 直通**：DSD 檔不經過任何音效處理。

各濾波器與調變器的實測數據，收錄在程式的「設定 → 說明」。

### 參數等化器

<img src="docs/images/parametric-eq.webp" width="900" alt="參數等化器：上方是合成頻率曲線，下方是十個頻段的類型、頻率、增益與 Q 值">

- 峰值、高低架、高通、低通等類型，可選最小相位或線性相位，並有 6 組儲存位置。
- 共 10 段，並依合成曲線自動預降，避免過載。

### 空間校正

<img src="docs/images/room-correction.webp" width="900" alt="量測校正：左右聲道低頻校正前後的曲線、各共振頻率的校正量，以及 300 Hz 以上的調整建議">

- 載入 WAV 格式的脈衝響應檔（IR），以卷積方式校正空間。
- 匯入 [REW](https://www.roomeqwizard.com/) 的量測檔，自動產生低頻校正；300 Hz 以上則建議等化器設定。
- Windows 版可直接用麥克風量測，不必另外安裝軟體。
- 校正結果可以輸出給 Roon 使用。

### 清楚的訊號路徑

播放時點選播放列的訊號燈，就能看到目前歌曲實際經過的每一步：

<img src="docs/images/signal-path.webp" width="400" alt="訊號路徑視窗：來源 FLAC 192 kHz，依序經過參數等化器與取樣率轉換，送到系統輸出">

「設定 → 音訊處理流程」列出每種來源的完整處理順序：

<img src="docs/images/signal-flow.webp" width="900" alt="音訊處理流程頁：各種來源依序經過的處理項目，以及最後送往的輸出">

### 曲庫管理

- 依專輯、藝人、曲目與 21 大類音樂類型瀏覽；支援最愛、評分、播放清單（M3U／M3U8）與播放佇列編輯。
- 自動尋找缺少的封面、曲風、製作人員、評分與藝人介紹。
- 每日精選與自動更新的個人化歌單。
- 可編輯封面、專輯、曲目與製作人員資料，也能從 MusicBrainz、iTunes 或 TIDAL 找到相符的版本後整張帶入；沒有資料的歌曲可以用聲音指紋辨識（AcoustID）。修改只存在 rooPlayer 的資料庫，原始音樂檔不變。
- 整個曲庫可匯出成 `.json`，搬到另一台電腦。
- **OpenSubsonic 伺服器**：用相容的手機 App 在外面聽家裡的曲庫，可搭配 Tailscale 使用 HTTPS。
- 繁體中文與英文介面、深色與淺色主題。

## v0.3.7 新增

| 項目 | v0.3.6 | v0.3.7 |
| --- | --- | --- |
| Squeezelite 播放器 | 無 | 支援 PCM 與 DSD，也能播放電台與 Podcast |
| 空間校正 | 自行準備 IR 檔 | 匯入 REW 量測檔或直接用麥克風量測，自動產生校正 |
| 參數等化器 | 6 段 | 10 段，自動預降 |
| DSF、DFF 檔 | 掃描曲庫時會略過 | 可加入曲庫，並提供 DSF 直通 |
| 歌詞背景 | 封面緩慢移動 | 20 種動態背景 |
| 音訊處理流程頁 | 無 | 各來源的完整處理順序 |
| 電台、Spotify、擷取與 AirPlay | 部分音效不作用 | 除 ReplayGain 音量平衡外，音效都能套用 |
| 無縫播放 | 開啟部分音效時，換曲處可能不連續 | 等化器、卷積與升頻在換曲時保持連續 |
| Spotify Connect（Windows） | 播放時靜音系統輸出 | 可指定專用的輸出裝置，只靜音該裝置 |

完整內容見 [更新說明](https://github.com/tzungli/roop2/releases/tag/v0.3.7)。

## 從原始碼編譯

需要 [Rust](https://www.rust-lang.org/tools/install) 與 [Tauri 2 的系統需求](https://v2.tauri.app/start/prerequisites/)；建置安裝程式時另需 Node.js。

```bash
# 開發模式
cargo run -p rooplayer

# 一般最佳化版本：target/release/rooplayer.exe
cargo build --release -p rooplayer

# 發行版本：target/dist/rooplayer.exe
cargo build --profile dist -p rooplayer

# Windows 安裝程式：target/dist/bundle/
npx --yes @tauri-apps/cli@2 build -- --profile dist
```

<details>
<summary>KKBOX 金鑰（選用）</summary>

KKBOX 功能需要 [KKBOX Open API](https://developer.kkbox.com/) 的金鑰，在編譯時寫入程式。請把 `.env.example` 複製成 `.env`，填入 `KKBOX_CLIENT_ID` 與 `KKBOX_CLIENT_SECRET`，或設定同名的環境變數。`.env` 不會進入 Git。沒有金鑰仍可編譯，只是無法使用 KKBOX。

</details>

<details>
<summary>AcoustID 金鑰（選用）</summary>

聲音辨識需要 [AcoustID](https://acoustid.org/new-application) 的應用程式金鑰，同樣在編譯時寫入程式。請在 `.env` 填入 `ACOUSTID_APP_KEY`，或設定同名的環境變數。沒有金鑰仍可編譯，只是無法使用聲音辨識。AcoustID 的免費服務只限非商業用途。

</details>

<details>
<summary>離線安裝程式</summary>

```bash
npx --yes @tauri-apps/cli@2 build --bundles nsis --config src-tauri/tauri.microsoftstore.conf.json -- --profile dist
```

這份設定會把 WebView2 離線安裝程式包進安裝檔。產物與一般安裝程式同名，請先移走一般安裝程式再建置。若要送審 Microsoft Store，安裝檔與其中的執行檔還必須以受信任的憑證簽章，詳見 [Microsoft Store 規定](https://learn.microsoft.com/windows/apps/publish/publish-your-app/msi/app-package-requirements)。

</details>

<details>
<summary>專案架構</summary>

```text
├── crates/
│   ├── roo-dsp/       # 升頻、DSD 調變、等化器、卷積與其他音訊處理
│   ├── roo-decoder/   # 音樂檔解碼
│   ├── roo-output/    # WASAPI、ASIO 輸出與音訊擷取
│   ├── roo-streamer/  # HTTP 音訊串流與網頁顯示器
│   ├── roo-dlna/      # DLNA／UPnP、OpenHome 控制與接收
│   ├── roo-airplay/   # AirPlay 輸出與接收
│   ├── roo-slimproto/ # Squeezelite 播放器
│   └── roo-library/   # 曲庫掃描、標籤與 SQLite 資料庫
├── src-tauri/         # Tauri 主程式與指令
└── frontend/          # 介面（HTML、CSS、JavaScript）
```

</details>

## 隱私權、授權與商標

- **隱私權**：沒有遙測與廣告。曲庫與設定存放在自己的電腦；尋找歌詞、封面等資料時，會連線到第三方服務，完整清單見 [隱私權政策](PRIVACY.md)。
- **授權**：[MIT License](LICENSE)。
- **商標**：文中的產品與服務名稱屬於各自的權利人，只用來說明相容性。rooPlayer 與這些公司沒有合作或隸屬關係。
- **問題回報**：請到 [GitHub Issues](https://github.com/tzungli/roop2/issues)。
