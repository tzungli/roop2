# Privacy Policy / 隱私權政策 — rooPlayer

Effective Date / 生效日期：2026-12-28  
Publisher / 發行者：tzungli  
Repository / 專案網址：https://github.com/tzungli/roop2

---

## English

**rooPlayer** has no telemetry, advertising or user accounts of its own, and the developer operates no server that receives your data. To provide its features, rooPlayer does connect directly from your device to the third-party services listed below. Those services see your IP address and the content of each request.

### 1. Data Stored on Your Device
Data is stored in the rooPlayer folder of your user profile (`%LOCALAPPDATA%\rooPlayer` on Windows, `~/Library/Application Support/rooPlayer` on macOS) and in the storage of the app window:
- Music library index, metadata, playlists, favorites, ratings and playback history. Before a database upgrade, a backup copy is saved in the same folder.
- DSP settings, custom filters and per-zone audio profiles.
- Discovered DLNA/UPnP and AirPlay devices, and caches of covers, artist pictures, metadata, lyrics, TIDAL and Spotify playback data, and downloaded podcast episodes.
- Impulse responses from room measurements that you make with a microphone (`room-measurements`). They stay until you delete this folder.
- A log for tracing problems (`logs`, at most 5 MB, old entries are deleted automatically). It contains times, output devices, local network addresses, audio formats, file paths and error messages. Passwords, keys and your Windows user name are removed. It is not sent anywhere; you decide whether to export and share it.
- Sign-in data that you provide: TIDAL sign-in tokens, a Discogs Personal Access Token, a Spotify Soloist API key and the password of the optional Subsonic server. These are kept in local files that are not separately encrypted by rooPlayer.

### 2. Network Connections

**Automatic connections**
- **Update check**: shortly after each start, rooPlayer asks GitHub for the latest version. The request contains the installed rooPlayer version.
- **Library information**: rooPlayer looks up missing genres, credits, ratings, covers and artist information in the background. The requests contain album, track and artist names from your library; to recognise albums, MusicBrainz also receives the lengths of their tracks. Recipients include Apple (iTunes), MusicBrainz, Cover Art Archive, Discogs, TIDAL, KKBOX, Deezer, TheAudioDB, NetEase Cloud Music, Wikipedia, Wikidata and Baidu Baike.
- **Local network discovery**: SSDP, mDNS and rooNAA search messages find audio devices on your local network.

**Connections when you use a feature**
- **Sound recognition**: only when you start it in the album editor, rooPlayer calculates audio fingerprints on your computer and sends each fingerprint and the song's length to AcoustID. The audio itself, file names and tags are not sent. If you connect an AcoustID account, its key is stored in rooPlayer's local database and sent with these requests. Covers of the albums found are loaded from Cover Art Archive.
- **Cover comparison**: in the album editor, covers of the albums found online are downloaded and compared with your cover on your computer. Your cover is not sent.
- **Artist discography and relationships** (off by default): when you open an artist page, the artist's name or MusicBrainz ID is sent to MusicBrainz, and covers of the listed releases are loaded from Cover Art Archive.
- **Similar artists** (off by default): when you open an artist page, the artist is looked up on TIDAL, if you are signed in.
- **Lyrics**: track, album and artist names are sent to LRCLIB, KuGou, NetEase Cloud Music, QQ Music and KKBOX.
- **Translation**: the text to translate, such as lyrics, a biography or a search term, is sent to Google Translate or MyMemory.
- **Internet radio and podcasts**: searches are sent to Radio Browser and Apple; stations, podcast feeds and episodes are loaded from their own servers.
- **TIDAL and KKBOX**: searches, browsing, playback and, for TIDAL, your sign-in and favorites are handled by these services.
- **Spotify Connect**: runs Spotify's own program, soloist.exe, which you download from Spotify. It is not part of rooPlayer and communicates with Spotify directly.
- **Local network streaming**: audio, covers and track information are sent to the DLNA/UPnP, OpenHome, AirPlay, Squeezelite or rooNAA devices you select. If you turn them on, the Web Display and the Subsonic server are available to other devices on your network, and through Tailscale if you enable that. The Squeezelite connection, also off by default, is available on your local network only.

These services handle requests according to their own privacy policies.

### 3. Your Choices
- Automatic credits and album matching and automatic rating lookup can be turned off in Settings.
- TIDAL sign-in, the Discogs token, Spotify Connect, the receivers, the Web Display and the Subsonic server are optional. You can sign out, clear the token or turn these features off at any time.
- To delete all data stored by rooPlayer, uninstall the program and delete the folder named in section 1.
- The developer holds no data about you, so there is nothing to request or delete there.

### 4. Permissions
- **Local files and music folders**: used to read the audio files, covers and impulse response files you select. The album editor changes only the rooPlayer database, not your audio files.
- **Audio capture**: used only when you turn on audio input, application capture or Spotify Connect. Captured audio is processed on your device and sent only to the output you select. It is not recorded.
- **Microphone**: used only while you run a room measurement. The recording is analysed on your device and is not kept; only the calculated impulse responses are saved.
- **Windows audio settings**: used only by Spotify Connect. If you choose an output device for it, that device is muted while Spotify Connect is on and set to 44.1 kHz, which is not changed back. With the system default, the output is muted and set to 44.1 kHz while Spotify plays, and both are restored afterwards.

### 5. Contact
For privacy questions or support, please open an issue at:  
https://github.com/tzungli/roop2/issues

---

## 繁體中文

**rooPlayer** 沒有遙測、廣告，也沒有自己的使用者帳號；開發者沒有架設任何接收您資料的伺服器。為了提供功能，rooPlayer 會從您的裝置直接連線到下列第三方服務，這些服務會看到您的 IP 位址與每次請求的內容。

### 1. 儲存在您裝置上的資料
資料儲存在使用者設定檔中的 rooPlayer 資料夾（Windows 為 `%LOCALAPPDATA%\rooPlayer`，macOS 為 `~/Library/Application Support/rooPlayer`），以及程式視窗的儲存空間：
- 音樂庫索引、曲目資料、播放清單、我的最愛、評分與播放紀錄。升級資料庫前，會在同一個資料夾保存一份備份。
- DSP 設定、自訂濾波器與各輸出區域的音訊設定檔。
- 找到的 DLNA／UPnP 與 AirPlay 裝置，以及封面、藝人圖片、專輯資料、歌詞、TIDAL 與 Spotify 播放資料的快取，還有下載的 Podcast 單集。
- 您用麥克風做空間量測所得的脈衝響應（`room-measurements`），保存到您刪除該資料夾為止。
- 用於排查問題的執行記錄（`logs`，最多 5 MB，舊內容自動刪除）。內容包含時間、輸出裝置、區域網路位址、音訊格式、檔案路徑與錯誤訊息，並會移除密碼、金鑰與您的 Windows 使用者名稱。記錄不會傳送到任何地方，是否匯出與提供給他人由您決定。
- 您提供的登入資料：TIDAL 登入權杖、Discogs Personal Access Token、Spotify Soloist API Key，以及選用的 Subsonic 伺服器密碼。這些資料存放在本機檔案中，rooPlayer 沒有另外加密。

### 2. 網路連線

**自動連線**
- **檢查更新**：每次啟動後不久，rooPlayer 會向 GitHub 查詢最新版本，請求中包含目前安裝的 rooPlayer 版本。
- **音樂庫資料**：rooPlayer 會在背景查詢缺少的曲風、製作人員、評分、封面與藝人資料，請求中包含您音樂庫裡的專輯、曲目與藝人名稱；為了辨識專輯，還會把各曲目的長度傳送至 MusicBrainz。接收者包括 Apple（iTunes）、MusicBrainz、Cover Art Archive、Discogs、TIDAL、KKBOX、Deezer、TheAudioDB、網易雲音樂、維基百科、維基數據與百度百科。
- **區域網路探索**：以 SSDP、mDNS 與 rooNAA 的搜尋訊息尋找區域網路上的音訊裝置。

**使用功能時的連線**
- **聲音辨識**：只在您於專輯編輯視窗按下開始時執行。rooPlayer 在您的電腦上計算聲音指紋，再把指紋與歌曲長度傳送至 AcoustID，不會傳送音訊、檔名或標籤。若您連結 AcoustID 帳號，其金鑰會存在 rooPlayer 的本機資料庫，並隨查詢傳送。找到的專輯封面從 Cover Art Archive 載入。
- **封面比對**：在專輯編輯視窗中，rooPlayer 會下載線上找到的專輯封面，在您的電腦上與您的封面比對，不會傳送您的封面。
- **藝人作品年表與人物關係**（預設關閉）：開啟藝人頁時，藝人名稱或 MusicBrainz 編號會傳送至 MusicBrainz，並從 Cover Art Archive 載入所列作品的封面。
- **相近藝人**（預設關閉）：登入 TIDAL 後，開啟藝人頁時會向 TIDAL 查詢該藝人。
- **歌詞**：曲目、專輯與藝人名稱會傳送至 LRCLIB、酷狗音樂、網易雲音樂、QQ 音樂與 KKBOX。
- **翻譯**：要翻譯的文字（例如歌詞、藝人簡介或搜尋字詞）會傳送至 Google 翻譯或 MyMemory。
- **網路電台與 Podcast**：搜尋內容會傳送至 Radio Browser 與 Apple；電台、Podcast 訂閱來源與單集由各自的伺服器載入。
- **TIDAL 與 KKBOX**：搜尋、瀏覽與播放，以及 TIDAL 的登入與收藏，由這些服務處理。
- **Spotify Connect**：執行您從 Spotify 下載的 soloist.exe。它是 Spotify 自己的程式，不屬於 rooPlayer，並直接與 Spotify 連線。
- **區域網路串流**：音訊、封面與曲目資訊會傳送至您選擇的 DLNA／UPnP、OpenHome、AirPlay、Squeezelite 或 rooNAA 裝置。網頁顯示器與 Subsonic 伺服器開啟後，區域網路上的其他裝置可以連線；若您啟用 Tailscale，也可以經由 Tailscale 連線。Squeezelite 連線預設關閉，開啟後只供區域網路使用。

這些服務依各自的隱私權政策處理請求。

### 3. 您可以做的選擇
- 自動掃描歌曲資料庫（包含 MusicBrainz 專輯辨識）與自動補抓社群評分，可以在設定中關閉。
- TIDAL 登入、Discogs Token、Spotify Connect、各種接收器、網頁顯示器與 Subsonic 伺服器都是選用功能，您可以隨時登出、清除 Token 或關閉。
- 若要刪除 rooPlayer 儲存的所有資料，請解除安裝程式，並刪除第 1 節所列的資料夾。
- 開發者沒有保存任何與您有關的資料，因此沒有可供調閱或刪除的資料。

### 4. 系統權限用途
- **本機檔案與音樂資料夾**：用於讀取您選取的音訊檔、封面與脈衝響應檔。專輯編輯器只修改 rooPlayer 的資料庫，不會更動音訊檔。
- **音訊擷取**：只在您開啟外部音訊輸入、應用程式音訊擷取或 Spotify Connect 時使用。擷取的音訊在您的裝置上處理，只送到您選擇的輸出裝置，不會錄音存檔。
- **麥克風**：只在您執行空間量測時使用。錄音在您的裝置上分析，不會保存，只儲存計算出的脈衝響應。
- **Windows 音訊設定**：只有 Spotify Connect 會變更。若您為它指定輸出裝置，Spotify Connect 開啟期間該裝置會靜音並設為 44.1 kHz，取樣率不會改回。使用系統預設時，Spotify 播放期間會把系統輸出靜音並設為 44.1 kHz，結束後兩者都會還原。

### 5. 聯絡方式
若有隱私疑問或技術支援需求，請透過 GitHub Issues 聯繫：  
https://github.com/tzungli/roop2/issues
