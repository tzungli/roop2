<div align="center">

<img src="frontend/icon.png" width="96" alt="rooPlayer 圖示">

# rooPlayer

**Windows 與 macOS 的高解析音樂播放器：管理自己的曲庫，用內建的 rooDSP 調整聲音，再送到電腦、DAC 或家裡的網路播放器。**

[![Release](https://img.shields.io/github/v/release/tzungli/roop2?color=6c63ff&label=Release)](https://github.com/tzungli/roop2/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%7C%20macOS-0078D6)](#下載與安裝)
[![Built with](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Tauri%202-dea584)](#從原始碼編譯)
[![License](https://img.shields.io/badge/License-MIT-green)](LICENSE)

[下載與安裝](#下載與安裝) · [開始使用](#開始使用) · [來源與輸出](#來源與輸出) · [功能介紹](#功能介紹) · [v0.4.1 新增](#v041-新增) · [從原始碼編譯](#從原始碼編譯)

<img src="docs/images/overview.webp" width="900" alt="rooPlayer 總覽頁：左側是曲庫與線上串流選單，中間是近期新增的專輯與稍後聆聽，下方是播放列">

</div>

- **一個曲庫**：本機資料夾、NAS、TIDAL、網路電台與 Podcast 都在同一個介面播放。
- **多種輸出**：WASAPI 獨佔、ASIO、DLNA／UPnP、OpenHome、AirPlay 與 rooNAA，也能讓多個區域一起播放。
- **看得見的音訊處理**：升頻、DSD、等化器、空間校正與類比模擬都可以個別開關；全部關閉時，WASAPI 獨佔與 ASIO 可位元完美輸出。
- **好看的播放畫面**：同步歌詞、黑膠與卡帶等音響外觀、VU 表，以及給電視或平板用的網頁顯示器。

> [!NOTE]
> 目前的正式版是 **v0.4.1**（Windows 版，含安裝程式與免安裝版；macOS 版仍是 v0.3.8）。截圖取自發布前的開發版本，部分細節可能與正式版略有不同；圖中的專輯、藝人、封面與量測資料都是自製的示範內容。

## 下載與安裝

Windows 版請到 [最新版本](https://github.com/tzungli/roop2/releases/latest) 下載，macOS 版請到 [v0.3.8](https://github.com/tzungli/roop2/releases/tag/v0.3.8) 下載：

| 系統 | 檔案 | 說明 |
| --- | --- | --- |
| Windows（安裝版，推薦） | `rooPlayer_0.4.1_x64-setup.exe` | NSIS 安裝程式，支援應用程式內自動更新（`--profile dist` 最佳化） |
| Windows（MSI） | `rooPlayer_0.4.1_x64_en-US.msi` | Windows Installer 套件，支援自動更新與企業部署 |
| Windows（免安裝版） | `rooplayer-0.4.1-windows-x64-portable.exe` | `--profile dist` 滿血最佳化免安裝版，下載後直接執行 |
| macOS（Apple 晶片） | `rooPlayer_0.3.8_macos_arm64.dmg` | 映像檔（v0.3.8） |
| macOS（Intel） | `rooPlayer_0.3.8_macos_x64.dmg` | 映像檔（v0.3.8） |

- **處理器**：Windows 版需要支援 AVX2 與 FMA 的 64 位元處理器。
- **Windows SmartScreen 警告**：執行檔目前沒有數位簽章，第一次執行時可能出現警告。請先用同一頁的 `SHA256SUMS.txt` 核對檔案。
- **macOS 的差異**：WASAPI、ASIO、Spotify Connect、系統音訊擷取與麥克風量測只有 Windows 版提供。v0.3.9 起沒有 macOS 版，本頁標示為 v0.3.9／v0.4.0／v0.4.1 新增的功能目前只有 Windows 版提供。v0.3.8 的 macOS 版尚未在實機上測試。
- **從舊版升級**：曲庫、歌單、最愛、評分與設定都會保留，資料庫格式沒有改變。首次啟動 v0.4.0 時，若原本 DSD 餘裕為舊預設值 `-4 dB`，會自動平滑升級為新版預設值 `-3 dB`（全 5 款調變器皆為 100% 零壓縮線性區間）。

<details>
<summary>靜默安裝</summary>

`setup.exe` 使用 `/S`，MSI 使用 `/quiet /norestart`。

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
    N["rooNAA"]
  end
  A & B & C & D & E --> F
  H --> I & J & K & L & M & N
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
| rooNAA | 依 DAC | 依 DAC，最高 DSD512 |

**rooNAA** 是另一個開放原始碼專案，把樹莓派 4 變成網路音訊接收端，接上 USB DAC 就能播放。請到 [tzungli/rooNAA](https://github.com/tzungli/rooNAA) 下載映像檔；同一個網路上的 rooNAA 會自動出現在裝置清單。從 rooNAA 網頁控制播放需要 0.6.3 以上版本；在訊號路徑顯示 DAC 格式與傳輸狀態，需要 0.6.4 以上版本。

「本機＋DLNA」或多台 DLNA 可以組成群組一起播放，並分別調整延遲與音量。

## 功能介紹

### 歌詞與播放畫面

<img src="docs/images/lyrics.webp" width="900" alt="全螢幕同步歌詞，背景是緩慢飄動的專輯封面">

- 讀取本機歌詞，或從網路尋找同步歌詞，並可對照繁體中文翻譯。
- 每首歌會從 28 種由專輯封面組成的動態背景中挑選一種。

### 音響模式

<img src="docs/images/hifi-mode.webp" width="900" alt="音響模式：左側黑膠唱盤轉動專輯封面，右側是雙指針 VU 表">

- 5 種外觀：黑膠唱盤、盤帶機、卡帶機、D-50 與 PC-E。
- 12 種即時 VU 表，包含指針、光柱、LED、示波器，以及 L-590AXII、L-509Z、MA12000、E-6000 與 Symphonia 樣式。
- **網頁顯示器**：區域網路內的電視、平板或另一台電腦，用瀏覽器就能全螢幕顯示封面、進度、歌詞與動態背景。網址在「設定 → 分享與顯示」。

### rooDSP 音訊處理

<img src="docs/images/roodsp.webp" width="900" alt="rooDSP 的取樣率轉換頁：PCM 與 DSD 升頻、轉換濾波器、調變器、位元深度與抖動">

- **升頻**：PCM 最高 768 kHz（16× 即時支援），或轉為 DSD64 至 DSD512。提供 **8 款黃金陣容轉換濾波器**（含旗艦原創「高斯精粹」線性／中間／最小相位、「高斯短階・中間」與 `-280 dB` 等級「百萬階・磚牆」／「深度切趾・長階」）與 **6 款 DSD 調變器**（含「7 階級聯調變器 CASCADE-7」、「7 階雙級管線 MASH-7」與「7 階超淨補償 EC-7 Ultra」），內部以 64-bit 浮點運算。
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

<img src="docs/images/album-relations.webp" width="900" alt="專輯關聯圖：中央是目前的專輯，四周依人員、同一首歌、錄音工程與發行公司，以不同顏色連到相關專輯">

- **關聯圖**：從一張專輯出發，看哪些專輯有相同的製作人、詞曲作者、歌曲、錄音師或廠牌；專輯頁也會列出同一首歌的其他版本。藝術家頁也有關聯圖，畫出一起參與過同一首歌的人，以及錄過同一首歌的歌手。
- **繁體中文顯示**：簡體的專輯、藝人與曲名以繁體顯示，搜尋時簡繁都找得到，也會把簡繁寫法不同的藝人視為同一位。檔案標籤與曲庫資料不變。
- **合併專輯**：把分成多碟的套裝合成一張，之後可以拆開還原。
- 依專輯、藝人、曲目與 21 大類、52 種子類型瀏覽；支援最愛、評分、播放清單（M3U／M3U8）與播放佇列編輯。
- 自動尋找缺少的封面、曲風、製作人員、評分與藝人介紹；藝人頁可選擇顯示完整作品年表與相近藝人（預設關閉）。
- 搬移或改名的檔案會保留最愛、歌單與修改，找不到的檔案會標示。
- 每日精選與自動更新的個人化歌單。
- 可編輯封面、專輯、曲目與製作人員資料，也能從 MusicBrainz、iTunes、TIDAL 或 Discogs（需要自己的 Token）找到相符的版本後整張帶入；曲庫中的 TIDAL 專輯也能編輯；沒有資料的歌曲可以用聲音指紋辨識（AcoustID）。修改只存在 rooPlayer 的資料庫，原始音樂檔不變。
- 整個曲庫可匯出成 `.json`，搬到另一台電腦。
- **OpenSubsonic 伺服器**：用相容的手機 App 在外面聽家裡的曲庫，可搭配 Tailscale 使用 HTTPS。
- **執行記錄**：播放中斷或連線失敗時，可在「設定 → 執行記錄」查看與匯出，密碼與金鑰會先移除。
- 繁體中文與英文介面、深色與淺色主題。

## v0.4.1 新增

| 項目 | 說明 |
| --- | --- |
| **全新 8 款黃金陣容濾波器** | 推出原創旗艦「**高斯精粹・線性 / 中間 / 最小**」（641 階，Nyquist `-280 ~ -317.5 dB`）與黑膠自然聽感「**高斯短階・中間**」（321 階，`0.17 ms` 短前振鈴）；「**百萬階・磚牆**」與「**深度切趾・長階**」升級至 `-280.5 ~ -289.3 dB` 阻帶並以共軛對稱 v3 快取與零複製平行轉置大幅降載 CPU |
| **新增 7 階級聯調變器 (`CASCADE-7 V4`)** | 7 級串聯洩漏積分器 ΔΣ 架構搭配 `-1/448` 穩定回授、自適應高通 XOR-shift 抖動與 OSR 自適應參數，兼顧自然寬鬆類比聽感與優異雜訊整形 |
| **DLNA DSD 封裝三層相容機制（DSF / DFF）** | 新增 `ConnectionManager:GetProtocolInfo` 自動探測、每台裝置獨立記憶 `自動 / DSF / DFF`、內建 2 秒 `-20 dBFS` 柔和試音按鈕；自動為 Aurender / MPD 採用標準 `.dff` 封裝與無 query-string 串流路徑，確保原生 DSD512 穩定點燈 |
| **Spotify Connect 串流穩定度與訊號路徑升級** | 修復即時 WAV / DSF / DFF 串流 `Content-Length` 與 `206` Range 標頭跳轉相容性（解決 MPD 迴圈與斷播）；「換歌不中斷（DLNA）」鎖定常駐啟用以消除切歌吃前奏；訊號路徑完整顯示濾波器、調變器、PEQ、卷積與 DSF/DFF 封裝明細 |
| **Roo Bridge v1 低雜訊與抗掉包優化（100% 向下相容）** | 硬體加速 CRC-32（PCLMULQDQ）、Windows 自適應 Spin-Wait 降 CPU 忙等、UDP DSCP EF QoS 標記、支援 `< 1500` 完整 Path MTU 探測、24-bit PCM 自動走 `s24le3` 省 25% 頻寬、零配置快速重傳，以及搭配新版 [rooNAA](https://github.com/tzungli/rooNAA) 的選用 1-of-8 XOR FEC 0-RTT 抗掉包 |
| **ASIO 裝置辨識與穩定度修正** | 修正部分 ASIO 裝置誤判為 System Output 導致無法開啟原生 DSD 升頻的問題，並強化 ASIO / Virtual DAC 緩衝回呼相容性 |

完整內容見 [更新說明](https://github.com/tzungli/roop2/releases/tag/v0.4.1)。

## v0.4.0 新增

| 項目 | 說明 |
| --- | --- |
| **新增 7 階雙級管線調變器 (`MASH-7`)** | 4 執行緒平行雙級 7 階架構（Stage 1 CIFF-7 + 63-tap 高斯窗級間 FIR 誤差回授 + Stage 2 旗艦 7 階 Trellis），DSD512 達 `282.4 dB` SNR 與全場最低實體 DAC `ISI-THD (-91.4 dB)` |
| **全 5 款 DSD 調變器五大音質升級** | 全線導入 OSR 自適應 `0.45 Hz` 積分器洩漏、二階高通抖動、47-tap 零配置 Stage-1B 半帶濾波器、閉迴路實體 DAC 開關非對稱（`ISI-THD`）翻轉率伺服抑制（降失真 `4~14.5 dB`），以及 `L=63` 深度回溯＋DSD64/128 `M=8` 雙 YMM 寬束 Trellis |
| **DSD 預設餘裕升級 `-3 dB`** | 全 5 款調變器無壓縮軟膝蓋起點提升至 `0.72 (-2.85 dBFS)`，預設餘裕改為 `-3 dB`（舊用戶原 `-4 dB` 預設自動平滑遷移），移除 `-0.5 dB` 選項 |
| **新增「高斯・最小相位 (`Gauss-Pro MP`)」與 6 項濾波器升級** | 2044 階高斯切趾最小相位（`-237.3 dB` Nyquist / `-309.5 dB` 24 kHz，原生支援跨家族 `-237 dB` 抑鏡）；`百萬階 Sinc` 阻帶深潛 `-80.9 dB`（`-271.9 dB` @ 22.05 kHz）；`平滑` 系列 20 kHz 救回 `+3.4 dB`、阻帶壓至 `-100.4 dB`；`poly-ext3 / sinc-m` 跨家族 60-tone 精確度達 `-255.7 ~ -257.8 dBFS`；即時 PCM 解鎖至 `16× (768 kHz)`；即時 ASRC 升級至 160-tap / 2048 相位（`-149.6 dB`） |
| **Roo Bridge Diretta 風格極淨微封包傳輸** | 搭配 [rooNAA 0.6.8+](https://github.com/tzungli/rooNAA) 支援 `single_packet` 單微封包固定週期模式（`50–500 µs` Cycle Time、`128 B` 起跳超微封包），壓低接收端低頻電源脈衝 |
| **設定 → 說明 實測報告全面更新** | 內建說明頁同步更新全部 9 款濾波器與 5 款 DSD 調變器之最新實測數據與發燒搭配指南 |

完整內容見 [更新說明](https://github.com/tzungli/roop2/releases/tag/v0.4.0)。

## v0.3.9 新增

| 項目 | v0.3.8 | v0.3.9 |
| --- | --- | --- |
| rooNAA 輸出 | 無 | 自動找到 rooNAA，傳送 PCM、DSD、封面與歌曲資訊，並在訊號路徑顯示 DAC 收到的格式與傳輸狀態 |
| 藝術家關聯圖 | 無 | 以圖形顯示合作過的人與錄過同一首歌的歌手，點選歌曲就能播放 |
| 簡體中文資料 | 照原樣顯示 | 以繁體顯示，搜尋與藝人比對不分簡繁 |
| TIDAL 專輯 | 不能編輯 | 曲庫中的 TIDAL 專輯可以編輯，並能恢復原始資料 |
| 專輯編輯的線上來源 | MusicBrainz、iTunes、TIDAL | 加入 Discogs |
| 封面 | 專輯改名後可能遺失線上封面 | 封面跟著專輯，並可還原先前的封面 |
| 執行記錄 | 無 | 可在設定中查看與匯出 |
| 介面語言 | 第一次執行使用繁體中文 | 依系統語言選擇繁體中文或英文 |

完整內容見 [更新說明](https://github.com/tzungli/roop2/releases/tag/v0.3.9)。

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
│   ├── roo-bridge/    # rooNAA 接收端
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
