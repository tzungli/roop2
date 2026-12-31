/* rooPlayer 介面語言（繁體中文 / English）
 *
 * 做法（不改動既有渲染邏輯）：
 * 1) I18N_TEXT：以「繁體中文原文」為鍵的英譯表。套用时把文字節點正規化後比對，命中就換成英文，
 *    原文記在 WeakMap，換回中文時原樣還原（前後空白也照原樣保留）。
 * 2) I18N_PATTERNS：已知含動態内容的字串（「共 12 個播放清單」…）用 regex 對應英文。
 * 3) 通用統計字串翻譯：「N 筆（N 張專輯，N 位藝術家…）」這類純計數字串，拆段後逐段換成英文；
 *    任何一段不認識就整串不翻（保留中文），不會翻出半中半英的怪句子。
 * 4) I18N_DOC_EN（i18n-docs-en.js）：說明頁各段落以 data-i18n-html="key" 標記，整段換成英文。
 * 5) MutationObserver：動態渲染出來的中文（列表、副標、按鈕）一樣會被翻譯，
 *    所以不需要把 app.js 裡每個字串都改成 t()。
 * 6) I18N_MESSAGE_TEMPLATES（i18n-messages-en.js）：Toast / confirm / 狀態文字這類含插值的訊息，
 *    用「‖」當插值佔位符對照英文，編譯成 ^…$ 的 regex；原生 alert / confirm 直接攔截訊息文字再翻。
 * 預設語言：使用者選過的一律記住（localStorage rooplayer_language）；第一次執行時，作業系統的
 * 顯示語言是繁體中文（zh-TW、zh-HK、zh-MO、zh-Hant）就用繁體中文，其他語言（含簡體中文）用 English。
 */
(function () {
  'use strict';

  const LANG_KEY = 'rooplayer_language';
  const CJK = /[\u3400-\u9fff\uf900-\ufaff]/;

  // ---------------- 文字對照表（鍵為正規化後的繁體中文原文） ----------------
  const I18N_TEXT = {
    '網路電台': 'Internet Radio',
    '+ 新增串流': '+ Add stream',
    '新增串流': 'Add stream',
    '上一集': 'Previous episode',
    '下一集': 'Next episode',
    '停止 Podcast': 'Stop podcast',
    '停止網路電台': 'Stop radio',
    '已暫停': 'Paused',
    '已啟用': 'Enabled',
    '網路電台 · 連線中...': 'Internet Radio · Connecting...',
    '網路電台 · 重新連線中...': 'Internet Radio · Reconnecting...',
    '網路電台 · 已暫停': 'Internet Radio · Paused',
    '切換 Podcast 播放速度': 'Change podcast playback speed',
    'DLNA 裝置不支援調整播放速度': 'Playback speed is not available on DLNA devices',
    'DLNA 裝置不支援人聲強化': 'Voice boost is not available on DLNA devices',
    '此節目的網站不允許處理音訊，下載單集後即可使用人聲強化': 'This show’s website does not allow audio processing. Download the episode to use voice boost.',
    '裝置無法從上次的位置接續，改從頭播放': 'The device could not resume from the last position, so playback started from the beginning',
    '加入並播放': 'Add & play',
    '發燒精選': 'Audiophile',
    '精選熱門': 'Popular',
    '台灣': 'Taiwan',
    '無損 FLAC': 'Lossless FLAC',
    '爵士': 'Jazz',
    '古典': 'Classical',
    '日本': 'Japan',
    '搖滾': 'Rock',
    '搜尋電台名稱、國家或曲風...': 'Search stations by name, country or genre...',
    '電台名稱': 'Station name',
    '匯入 OPML': 'Import OPML',
    '匯出 OPML': 'Export OPML',
    '暫停': 'Pause',
    '停止': 'Stop',
    '人聲強化': 'Voice boost',
    '載入並訂閱': 'Load & subscribe',
    '台灣熱門': 'Top in Taiwan',
    '美國熱門': 'Top in US',
    '日本熱門': 'Top in Japan',
    '我的訂閱': 'Subscriptions',
    '離線下載': 'Downloads',
    '訂閱': 'Subscribe',
    '重新整理單集': 'Refresh episodes',
    '搜尋節目名稱或主持人...': 'Search podcasts by title or host...',
    '倒退 15 秒': 'Back 15 seconds',
    '快轉 30 秒': 'Forward 30 seconds',
    '播放速度': 'Playback speed',
    '人聲清晰與音量平衡': 'Voice clarity and loudness leveling',
    'https://... (RSS XML 訂閱網址)': 'https://... (RSS feed URL)',
    '訊號路徑: Podcast': 'Signal path: Podcast',
    'Podcast 倍速播放': 'Podcast playback speed',
    '訊號路徑: 無損直通 (網路電台)': 'Signal path: Lossless (Internet radio)',
    '訊號路徑: 高音質 (網路電台)': 'Signal path: High quality (Internet radio)',
    'WASAPI Exclusive / ASIO 獨佔直出': 'WASAPI Exclusive / ASIO direct output',
    '電台強化': 'Radio enhancer',
    'Podcast 本機離線單集（無需網路）': 'Downloaded podcast episode (no network needed)',
    '取消訂閱此 Podcast': 'Unsubscribe from this podcast',
    '訂閱此 Podcast': 'Subscribe to this podcast',
    '從電台收藏移除': 'Remove from favorite stations',
    '加入電台收藏': 'Add to favorite stations',
    '尚未收藏任何電台': 'No favorite stations yet',
    '找不到符合條件的電台': 'No matching stations',
    '移除收藏': 'Remove favorite',
    '加入收藏': 'Add to favorites',
    '連線中...': 'Connecting...',
    '重新連線中...': 'Reconnecting...',
    '正在緩衝串流...': 'Buffering...',
    'LIVE 直播中': 'LIVE',
    '上一台電台': 'Previous station',
    '下一台電台': 'Next station',
    '載入電台清單中...': 'Loading stations...',
    '此功能需要桌面版環境': 'This feature requires the desktop app',
    '已訂閱': 'Subscribed',
    '尚未訂閱任何 Podcast，可從排行榜搜尋、貼上 RSS 或匯入 OPML': 'No subscriptions yet. Search the charts, paste an RSS feed or import OPML',
    '找不到符合條件的 Podcast': 'No matching podcasts',
    '尚未下載任何離線單集': 'No downloaded episodes yet',
    '離線單集': 'Downloaded episode',
    '已下載': 'Downloaded',
    '播放中': 'Playing',
    '此節目目前沒有可播放的單集': 'This podcast has no playable episodes',
    '已下載 ✕': 'Downloaded ✕',
    '下載': 'Download',
    '已聽完': 'Played',
    '簡介': 'About',
    '載入單集清單中...': 'Loading episodes...',
    '載入 Podcast 排行榜中...': 'Loading podcast charts...',
    '← 返回': '← Back',
    '預設播放裝置': 'Default playback device',
    '最大化': 'Maximize',
    '下一首': 'Next',
    '改名': 'Rename',
    '下一首播放': 'Play next',
    '從佇列移除': 'Remove from queue',
    '復原': 'Undo',
    '復原佇列': 'Undo queue',
    '獨佔': 'Exclusive',
    '目前停用': 'Currently off',
    '取樣率轉換已停用，DSF 直通仍有效': 'Sample rate conversion is off; DSF Direct still applies',
    '類比處理使用中，取樣率轉換已停用，DSF 直通仍有效': 'Sample rate conversion is off while analog processing is in use; DSF Direct still applies',
    '即時來源改用切趾・陡降濾波器': 'Live sources use the Apod-3 filter instead',
    '類比處理使用中，此功能已停用': 'Off while analog processing is in use',
    '類比處理使用中，取樣率轉換已停用': 'Sample rate conversion is off while analog processing is in use',
    '取樣率轉換使用中，類比處理已停用': 'Analog processing is off while sample rate conversion is in use',
    '啟用 WASAPI 獨佔輸出': 'Turn on WASAPI exclusive output',
    '以 100% 輸出': 'Output at 100%',
    '本機音樂庫': 'Local Library',
    '本機端曲目': 'Local Tracks',
    '未在本機音樂庫找到相符的曲目或專輯，您可透過下方各大線上串流平台進行搜尋與試聽。': 'No matching tracks or albums in your local library. Search and preview them on the streaming services below.',
    '線上資料庫暫無直接相符之完整作品，建議更換關鍵字或檢查拼寫。': 'No direct matches online. Try another keyword or check the spelling.',
    '開啟 Spotify Soloist 官方申請與下載頁面': 'Open the official Spotify Soloist page',
    'Windows ASIO 原生位元完美輸出': 'Windows ASIO native bit-perfect output',
    '建立多區群組同步播放（DLNA＋本機／多台 DLNA）': 'Group zones for synchronized playback (DLNA + local / multiple DLNA)',
    '共享模式不支援 DSD，改以 PCM 輸出': 'Shared mode does not support DSD, output as PCM',
    '共享模式上限 96 kHz': 'Shared mode is limited to 96 kHz',
    'DoP 固定為 DSD64': 'DoP is fixed at DSD64',
    'WASAPI 不支援原生 DSD，改以 PCM 輸出': 'WASAPI does not support native DSD, output as PCM',
    'DSD 檔案固定轉為 88.2kHz': 'DSD files are always converted to 88.2kHz',
    '關閉電台音質強化（原始訊號直通）': 'Radio enhancement off (original signal)',
    '輕度：溫和補回高頻空氣感與微動態，同時抑制 FM 19 kHz 導頻與底噪嘶聲': 'Light: gently restores treble air and micro-dynamics while suppressing the FM 19 kHz pilot and hiss',
    '標準：針對 FM 廣播與 96–128 kbps 網路電台，平衡重建 12–20 kHz 泛音與打擊動態': 'Standard: for FM and 96–128 kbps streams, balanced rebuilding of 12–20 kHz harmonics and transients',
    '強力：針對 48–64 kbps 低碼率串流或悶濁廣播，加強高頻諧波重建與動態拉開': 'Strong: for 48–64 kbps streams or dull broadcasts, stronger harmonic rebuilding and dynamics',
    '關閉類比模擬（原始訊號直通）': 'Analog character off (original signal)',
    '黑膠唱放：偶次諧波溫暖感、140 Hz 以下單聲道凝聚、柔順唱頭高頻滾降': 'Vinyl: warm even harmonics, mono bass below 140 Hz, smooth cartridge treble roll-off',
    '盤帶 15 ips：78 Hz 磁頭低頻隆起、動態高頻磁通壓縮與寬鬆母帶飽和': 'Tape 15 ips: 78 Hz head bump, dynamic treble compression and relaxed master-tape saturation',
    '懷舊卡帶：105 Hz 溫厚中低頻、11.5 kHz 復古滾降、濃郁磁帶飽和與輕微串音': 'Cassette: warm 105 Hz lower mids, 11.5 kHz roll-off, rich tape saturation and slight crosstalk',
    'Roo-Gauss Lin：原創 Slepian–Gaussian 混合窗線性相位濾波（641 階），20kHz 近零滾降、21kHz 溫和切趾、22.05kHz 全阻帶直壓 -300dB 以下，絲絨高斯聽感與全倍率 64-bit 精度，DSD 自動直上 ×16 第一級（旗艦預設推薦）': 'Roo-Gauss Lin: Original Slepian–Gaussian hybrid linear-phase FIR (641 taps), flat to 20 kHz, gentle apodizing at 21 kHz, below -300 dB at Nyquist, velvety Gaussian sound with native 64-bit precision and automatic 16x DSD Stage-1 (flagship default)',
    'Roo-Gauss Mid：原創 Slepian–Gaussian 混合窗中間相位版（641 階，50% 線性 × 50% 最小相位譜分解），20kHz 近零滾降、奈奎斯特直壓 -317.5dB（全阻帶 < -301dB），前鈴振僅 0.215ms 且後鈴振比最小相位更緊緻，兼顧類比活生與寬鬆音場': 'Roo-Gauss Mid: Intermediate-phase Slepian–Gaussian hybrid FIR (641 taps, 50% linear × 50% minimum phase), flat to 20 kHz, -317.5 dB at Nyquist (< -301 dB full stopband), ultra-short 0.215 ms pre-ringing with tighter post-ringing and wider staging than pure minimum phase',
    'Roo-Gauss Min：原創 Slepian–Gaussian 混合窗最小相位版（641 階），20kHz 近零滾降（-135dB 誤差）、21kHz 溫和切趾、奈奎斯特 -280dB 全阻帶抑制，預振鈴完全歸零、瞬態自然凝聚': 'Roo-Gauss Min: Minimum-phase Slepian–Gaussian hybrid FIR (641 taps), flat to 20 kHz (-135 dB error), gentle apodizing at 21 kHz, -280 dB at Nyquist, zero negative pre-ringing with natural analog transients',
    'Roo-Gauss Short：短階高斯主導微中間相位濾波（321 階，35% 線性 × 65% 最小相位譜分解），20kHz 僅 -0.21dB 保留完整空氣感、22.05kHz 直壓 -170.4dB（30kHz -278dB），前鈴振僅 0.170ms、後鈴振 2.21ms，兼具頂級黑膠溫潤鬆弛與開闊立體音場': 'Roo-Gauss Short: Short 321-tap Gaussian-dominant intermediate-phase FIR (35% linear × 65% minimum phase), only -0.21 dB at 20 kHz for full air, -170.4 dB at Nyquist (-278 dB at 30 kHz), ultra-short 0.170 ms pre-ringing and 2.21 ms post-ringing combining vinyl-like warmth with open soundstage',
    'Gauss-Smooth Lin：145 階純高斯緩降線性相位 FIR，超短 0.74ms 鈴振、-100dB 阻帶抑鏡，聲音寬鬆大氣、泛音自然流暢': 'Gauss-Smooth Lin: 145-tap pure Gaussian slow roll-off linear-phase FIR, ultra-short 0.74 ms ringing, -100 dB stopband, relaxed and natural harmonics',
    'Gauss-Smooth Min：145 階純高斯緩降最小相位 FIR，無預響鈴且超短後響鈴，符合人耳聽覺掩蔽效應，類比黑膠般溫潤耐聽': 'Gauss-Smooth Min: 145-tap pure Gaussian slow roll-off minimum-phase FIR, no pre-ringing and ultra-short post-ringing, warm and vinyl-like',
    'Kaiser-Apod FFT：4,097 階分段 FFT 深度切趾磚牆濾波（4x 達 16,385 階 / 16x 達 65,537 階），21kHz 零衰減、21.5kHz 提前直壓 -280dB（奈奎斯特 -289.3dB），徹底消除老 CD 母帶 ADC 響鈴與數碼毛躁': 'Kaiser-Apod FFT: 4,097-tap/phase partitioned-FFT deep apodizing brickwall (16,385 taps at 4x / 65,537 at 16x), no loss to 21 kHz, below -280 dB by 21.5 kHz (-289.3 dB at Nyquist), removes ADC ringing from old CD masters',
    'Kaiser-1M FFT：65,535 階分段 FFT 磚牆濾波（8x 約 52 萬階 / 16x 約 105 萬階），22.02kHz 零衰減、奈奎斯特 -280.5dB 垂直截止，頻寬最完整': 'Kaiser-1M FFT: 65,535-tap/phase partitioned-FFT brickwall (~524k taps at 8x / ~1.05M at 16x), flat to 22.02 kHz, -280.5 dB at Nyquist, widest bandwidth',
    // ===== 視窗與頂欄 =====
    '返回': 'Back', '前進': 'Forward',
    '搜尋藝術家、專輯、曲目、作曲家...': 'Search artists, albums, tracks, composers...',
    '切換深色 / 淺色主題': 'Toggle dark / light theme',
    '深色': 'Dark', '淺色': 'Light',
    '選擇介面語言': 'Interface language',
    '最小化': 'Minimize', '最大化': 'Maximize', '關閉': 'Close',
    '切換檢視原文或繁體中文翻譯': 'Toggle original text or Chinese translation',
    '檢視原文': 'View original',

    // ===== 左側選單 =====
    '音樂庫': 'LIBRARY',
    '總覽': 'Overview',
    '曲風流派': 'Genres',
    '音樂類型': 'Genres',
    '專輯數量': 'Albums', '曲目數量': 'Tracks', '排序：': 'Sort:',
    '目前篩選音樂類型：': 'Filtered genre:',
    '流行 / 搖滾': 'Pop/Rock',
    '古典樂': 'Classical',
    '爵士樂': 'Jazz',
    '節奏藍調': 'R&B',
    '舞台與影視': 'Stage & Screen',
    '國際音樂': 'International',
    '人聲': 'Vocal',
    '鄉村音樂': 'Country',
    '民謠': 'Folk',
    '拉丁音樂': 'Latin',
    '藍調': 'Blues',
    '新世紀音樂': 'New Age',
    '輕音樂': 'Easy Listening',
    '節日音樂': 'Holiday',
    '電子音樂': 'Electronic',
    '兒童音樂': "Children's",
    '饒舌': 'Rap',
    '前衛音樂': 'Avant-Garde',
    '宗教': 'Religious',
    '雷鬼': 'Reggae',
    '喜劇 / 口說藝術': 'Comedy/Spoken',
    '音樂庫 LIBRARY': 'LIBRARY',
    '總覽 Overview': 'Overview',
    '專輯 Albums': 'Albums',
    '藝術家 Artists': 'Artists',
    '曲目 Tracks': 'Tracks',
    '曲風流派 Genres': 'Genres',
    '播放紀錄': 'Play History',
    '播放清單': 'Playlists',
    '我的最愛': 'FAVORITES',
    '我的最愛 FAVORITES': 'FAVORITES',
    '最愛專輯': 'Favorite Albums',
    '最愛歌曲': 'Favorite Tracks',
    '最愛藝術家': 'Favorite Artists',
    '線上串流': 'STREAMING',
    '線上串流 STREAMING': 'STREAMING',
    '音樂資料庫設定': 'MUSIC LIBRARY SETTINGS',
    '管理與設定': 'MUSIC LIBRARY SETTINGS',
    '管理與設定 SETTINGS': 'MUSIC LIBRARY SETTINGS',
    '無線串流接收': 'Wireless Receiver',
    'AirPlay 接收器': 'AirPlay Receiver',
    '已開啟 AirPlay 接收器': 'AirPlay Receiver enabled',
    '已關閉 AirPlay 接收器': 'AirPlay Receiver disabled',
    'DLNA 接收器': 'DLNA Receiver',
    'Squeezelite 播放器': 'Squeezelite Players',
    '等待播放器連線': 'Waiting for players',
    'HQPlayer 指令控制': 'HQPlayer Control',
    'HQPlayer（指令控制）': 'HQPlayer (Control)',
    '尚未連上 HQPlayer': 'Not connected to HQPlayer',
    '由 HQPlayer 直接開啟原始檔案': 'HQPlayer opens the original file itself',
    'HQPlayer 指令控制直接播放原始檔案，不經任何處理': 'HQPlayer Control plays the original file without any processing',
    '原始檔直送': 'Original File',
    '已開啟 DLNA 接收器': 'DLNA Receiver enabled',
    '已關閉 DLNA 接收器': 'DLNA Receiver disabled',
    '本機資料夾管理': 'Local Folders',
    '網路資料夾設定': 'Network Storage (SAMBA)',
    '說明': 'About',
    '未登入': 'Not signed in', '在線': 'Online', '離線': 'Offline',

    // ===== 總覽 =====
    '高解析音樂殿堂': 'High-Resolution Music Hall',
    '次世代發燒級數位音訊媒體庫與極致無損串流核心播放器': 'Next-generation audiophile digital audio library and reference lossless streaming player',
    '還原母帶級細節，探索無損音訊的極致聆聽體驗。': 'Restore master-grade detail and explore the ultimate lossless listening experience.',
    '點擊檢視播放紀錄': 'Open play history',
    '🕒 最近聆聽 Recent Played': '🕒 Recently Played',
    '檢視完整播放紀錄 ➔': 'View full play history ➔',
    '🆕 最近新增專輯': '🆕 Recently Added Albums',
    '瀏覽全部專輯 ➔': 'Browse all albums ➔',
    '🌟 每日推薦 Daily Recommendation': '🌟 Daily Picks',
    '🎙️ 你最常聽的藝人 Top Artists': '🎙️ Top Artists',
    '📖 藝人生活誌 Artist Spotlight': '📖 Artist Spotlight',
    '隨機換一位 ↻': 'Shuffle to another artist ↻',
    '隨機換一位藝人': 'Show a random artist',
    '正在載入藝人生平簡介...': 'Loading artist biography...',
    '藝術家名稱': 'Artist name',
    '查看藝術家主頁 ➔': 'View artist page ➔',
    '▶ 播放該歌手所有歌曲': '▶ Play all tracks by this artist',
    '📀 相關精選專輯 Selected Albums': '📀 Selected Albums',
    '瀏覽全部藝術家 ➔': 'Browse all artists ➔',
    '🎤 探索藝術家 Artists': '🎤 Explore Artists',
    '曲目': 'Tracks',
    '作曲家': 'Composers',
    '檢視藝術家': 'View artists',
    '檢視專輯': 'View albums',
    '檢視曲目': 'View tracks',
    '檢視作曲家': 'View composers',
    '目前音樂庫尚無曲目': 'Your library has no tracks yet',
    '您可以匯入本機音樂資料夾，或從已登入的 TIDAL 雲端曲庫一鍵同步您的收藏專輯與歌曲。': 'Import local music folders or sync your TIDAL favorites in one click.',
    '您已成功登入 TIDAL！點擊右側按鈕可一鍵將您的最愛專輯與曲目匯入本機音樂庫。': 'Signed in to TIDAL! Click on the right to import your favorite albums and tracks into your library.',
    '您可以新增本機音樂資料夾，或登入 TIDAL 雲端串流一鍵同步您的收藏專輯與歌曲。': 'Add a local music folder or sign in to TIDAL to sync your favorite albums and tracks.',
    '一鍵匯入 TIDAL 最愛專輯': 'Import TIDAL Favorite Albums',
    '前往 TIDAL 探索': 'Explore TIDAL',
    '登入 TIDAL': 'Sign in to TIDAL',
    '新增本機音樂資料夾': 'Add Local Music Folder',
    '近期活動': 'Recent Activity',
    '已播放': 'Played',
    '已新增': 'Added',
    '更多': 'More',
    '向前捲動': 'Scroll left',
    '向後捲動': 'Scroll right',
    '稍後聆聽': 'Listen Later',
    '尚未加入任何專輯，可在專輯頁面點選「稍後聆聽」加入': 'No albums saved yet — click "Listen Later" on any album page to add one.',
    '從稍後聆聽移除': 'Remove from Listen Later',
    '加入稍後聆聽': 'Add to Listen Later',
    '已在稍後聆聽（點擊移除）': 'In Listen Later (click to remove)',
    '因為你曾播放': 'Because you listened to',
    '上一精選': 'Previous pick',
    '下一精選': 'Next pick',
    '每日精選': 'Daily Pick',
    '推薦給你的新作品': 'New Releases For You',
    '單曲': 'Singles',
    '你的每日精選合輯': 'Your Daily Mixes',
    '每日精選合輯': 'Daily Mix',
    '精選綜合推薦': 'Curated Mix',
    '焦點專輯精選': 'Featured Album Mix',
    '發燒與收藏精選': 'Audiophile & Favorites Mix',
    '深度曲庫精選': 'Deep Library Mix',
    '經典專輯精選': 'Classic Albums Mix',
    '多元曲風精選': 'Eclectic Genre Mix',
    '未播遺珠精選': 'Unplayed Gems Mix',
    '深夜探索精選': 'Late-Night Discovery Mix',
    '由 rooPlayer 自動建立': 'Auto-curated by rooPlayer',
    '來自 rooPlayer 的播放清單': 'Playlists from rooPlayer',
    '最近聆聽': 'Recent Listening',
    '過去 4 週的聆聽時間': 'Listening time over the last 4 weeks',
    '過去四週': 'Last 4 weeks',
    '你最近聆聽這些': 'What you’ve been listening to',
    '上個月 ▾': 'Last month ▾',
    '音樂類型': 'Genres',
    '你最常聽的藝術家': 'Top Artists',
    '你最常聽的作品': 'Top Albums',
    '你最近聆聽的藝術家': 'Recently Played Artists',
    '推薦給你的音樂類型': 'Recommended Genres',
    '尚無播放統計紀錄': 'No listening stats yet',
    '尚無播放紀錄': 'No play history yet',
    '最近播放': 'Recently Played',
    '剛剛新增': 'Added just now',
    '剛剛播放': 'Played just now',

    // ===== 專輯庫 =====
    '專輯庫 Albums': 'Album Library',
    '全部': 'All',
    'Hi-Res 24-bit': 'Hi-Res 24-bit',
    'FLAC 無損': 'FLAC Lossless',
    '最近新增': 'Recently Added',
    '本機': 'Local',
    '依新增順序排列': 'Sort: Recently added',
    '依專輯名稱 A-Z': 'Sort: Album name A-Z',
    '依藝術家 A-Z': 'Sort: Artist A-Z',
    '依發行年份 (新到舊)': 'Sort: Release year (newest first)',
    '依曲目數量': 'Sort: Track count',
    '依最常播放 (播放次數)': 'Sort: Most played (play count)',
    '依評分 (高到低)': 'Sort: Rating (highest first)',
    '隨機排序': 'Sort: Random',
    '預設排序': 'Default order',
    '依曲目長度': 'Sort: Track length',
    '依曲目名稱 A-Z': 'Sort: Track name A-Z',
    '封面尺寸：': 'Cover size:',
    '頭像尺寸：': 'Avatar size:',
    '小': 'Small', '中': 'Medium', '大': 'Large',
    '小尺寸封面': 'Small covers', '中尺寸封面 (預設)': 'Medium covers (default)', '大尺寸封面': 'Large covers',
    '小尺寸頭像': 'Small avatars', '中尺寸頭像 (預設)': 'Medium avatars (default)', '大尺寸頭像': 'Large avatars',

    // ===== 表格欄位 =====
    '時長': 'Length', '專輯': 'Album', '播放': 'Play', '藝術家': 'Artist', '曲目名稱': 'Track',
    '格式規格': 'Format', '播放時間': 'Played at', '編輯': 'Edit', '操作': 'Actions',
    '曲目數': 'Tracks', '總時長': 'Total length', '更新時間': 'Updated', '清單名稱': 'Playlist',
    '格式': 'Format', '音訊規格': 'Audio spec',

    // ===== 播放紀錄 =====
    '播放紀錄 Playback History': 'Playback History',
    '▶ 依序播放': '▶ Play in order',
    '🔀 隨機播放': '🔀 Shuffle',
    '🗑️ 清除紀錄': '🗑️ Clear history',
    '尚未有任何播放紀錄': 'No playback history yet',
    '開始播放歌曲後，系統將自動記錄最近播放的 100 首曲目並由最近到最久排序。': 'Once you start playing, rooPlayer records your last 100 tracks, newest first.',

    // ===== 播放清單 =====
    '播放清單 Playlists': 'Playlists',
    '➕ 新增清單': '➕ New playlist',
    '💾 儲存目前隊列': '💾 Save current queue',
    '📥 匯入清單': '📥 Import playlist',
    '新增一個空白播放清單': 'Create an empty playlist',
    '將目前播放隊列的所有歌曲依序存成新的播放清單': 'Save every song in the current queue, in order, as a new playlist',
    '匯入 .m3u / .m3u8 / .json 播放清單檔': 'Import a .m3u / .m3u8 / .json playlist file',
    '← 返回清單': '← Back to playlists',
    '✏️ 重新命名': '✏️ Rename',
    '➕ 加入目前隊列': '➕ Add current queue',
    '💾 匯出 M3U': '💾 Export M3U',
    '🧬 匯出 JSON': '🧬 Export JSON',
    '🗑️ 刪除清單': '🗑️ Delete playlist',
    '重新命名這個清單': 'Rename this playlist',
    '將目前播放隊列依序附加到這個清單': 'Append the current queue to this playlist, in order',
    '匯出成 .m3u8 播放清單檔（通用格式，可被其他播放器讀取）': 'Export as an .m3u8 playlist (universal format, readable by other players)',
    '匯出成 .json（保留完整曲目資訊，rooPlayer 可直接再匯入）': 'Export as .json (keeps full track info; rooPlayer can re-import it)',
    '刪除整個播放清單': 'Delete this whole playlist',
    '還沒有任何播放清單': 'No playlists yet',
    '可用上方「新增清單」建立空白清單，或到播放隊列按「儲存目前隊列」把正在排的曲目依序存成清單；也可以「匯入清單」讀取 .m3u / .json 清單檔。': 'Use “New playlist” above, or press “Save queue” in the play queue to store the current queue in order. You can also “Import playlist” a .m3u / .json file.',
    '這個清單還沒有曲目': 'This playlist has no tracks yet',
    '按「加入目前隊列」可把正在排的曲目依序加進來，或從專輯、曲目、播放紀錄頁面播放歌曲後再儲存。': 'Press “Add current queue” to append the current queue, or play from Albums, Tracks or Play History and then save.',
    '儲存播放清單': 'Save playlist',
    '新增播放清單': 'New playlist',
    '重新命名播放清單': 'Rename playlist',
    '儲存目前播放隊列': 'Save current play queue',
    '將播放隊列加入清單': 'Add play queue to playlist',
    '例如：深夜爵士': 'e.g. Late-night jazz',
    '取消': 'Cancel', '儲存': 'Save', '清空': 'Clear', '刪除': 'Delete', '確定': 'OK',
    '💾 儲存清單': '💾 Save playlist',
    '將目前播放隊列的所有歌曲依序加入一個播放清單並命名儲存': 'Add every song in the current queue to a playlist, in order, and save it with a name',

    // ===== 專輯詳情 =====
    '歌手：': 'Artist:', '年份：': 'Released:', '未載明': 'Not specified',
    '發行公司：': 'Label:', '獨立發行 / 未標記廠牌': 'Self-released / unlabelled',
    '總曲目總時長：': 'Total length:',
    '▶ 播放專輯': '▶ Play album',
    '加入最愛專輯': 'Add album to Favorites',
    '已加入收藏': 'In Favorites',
    '加入最愛藝術家': 'Add artist to Favorites',
    '加入曲庫': 'Add to library',
    '從曲庫移除': 'Remove from library',
    '💿 其他發行版本 / VERSIONS': '💿 Other releases / VERSIONS',
    '所有版本': 'Versions',
    '在此團體中': 'In this group',
    '目前正在檢視': 'Currently viewing',
    '同時也在你的音樂資料庫內': 'Also in your library',
    '儲存位置': 'Storage location',
    '正在搜尋 TIDAL 中的版本...': 'Searching versions on TIDAL...',
    '點擊切換不同音質規格或發行版本': 'Switch between audio quality or release versions',
    '✨ 同類型推薦專輯 Recommended Albums': '✨ Similar albums you may like',
    '同類型推薦專輯': 'Similar Albums',
    '其他音樂作品': 'Other Musical Works',
    '推薦藝術家': 'Recommended Artists',
    '本機作品': 'Local Library',
    'TIDAL 作品': 'TIDAL Release',
    'TIDAL 收藏': 'TIDAL Favorite',
    '🎤 推薦藝術家 Recommended Artists': '🎤 Recommended artists',
    '📖 專輯介紹 Album Review': '📖 Album review',
    '點擊展開或縮小專輯介紹': 'Expand or collapse the album review',
    '資料來源：維基百科音樂資料庫': 'Source: Wikipedia',
    '縮小': 'Collapse', '展開': 'Expand',
    '縮小或展開專輯介紹': 'Collapse or expand the album review',
    '📥 匯入至播放佇列': '📥 Add to play queue',
    '▶ 立即播放全部': '▶ Play all now',

    // ===== 藝術家 / 發行公司 =====
    '藝術家 Artists': 'Artists',
    'ARTIST PROFILE • 藝術家總覽': 'ARTIST PROFILE',
    'RECORD LABEL • 發行公司總覽': 'RECORD LABEL',
    '⏱️ 最近播放的專輯': '⏱️ Recently played albums',
    '💿 本機音樂庫收藏': '💿 In your local library',
    '💿 本機音樂庫收藏（該公司發行）': '💿 In your local library (released by this label)',
    '🌐 線上專輯探索 (本機未收錄)': '🌐 Find online (not in your library)',
    '尚未收藏的專輯': 'Uncollected Albums',
    '0 張未收藏': '0 uncollected',
    '登入 TIDAL': 'Sign in to TIDAL',
    '🌐 Wikipedia 維基百科': '🌐 Wikipedia',
    '📖 歌手簡介與背景': '📖 Artist biography',
    '來源：Wikipedia 百科資料庫': 'Source: Wikipedia',
    '在瀏覽器開啟 Wikipedia 完整條目': 'Open the full Wikipedia article in your browser',
    '尚無最近播放紀錄，點擊下方本機專輯即可開始聆聽。': 'No recent plays yet — pick an album below to start listening.',
    '比對線上音樂資料庫，為您挖掘該歌手尚未收藏的經典專輯，點擊按鈕可直接前往 Tidal、Qobuz Hi-Res、KKBOX、Apple Music 或 Spotify 平台搜尋聆聽。': 'We compare online catalogs to find classic albums by this artist you do not own; the buttons search Tidal, Qobuz Hi-Res, KKBOX, Apple Music or Spotify.',
    '比對範圍：本機檔案的 LABEL / PUBLISHER / COPYRIGHT 標籤，以及已加入曲庫的 TIDAL 專輯發行資料。': 'Matched from the LABEL / PUBLISHER / COPYRIGHT tags of your local files and the release data of TIDAL albums in your library.',
    '音樂庫內沒有以該發行公司標記的專輯；下方 TIDAL 發行清單可直接播放或加入曲庫。': 'No albums in your library carry this label; the TIDAL releases below can be played or added to your library.',
    '💎 TIDAL 該公司發行專輯': '💎 TIDAL releases from this label',
    '以 TIDAL 專輯的發行公司資料（copyright 欄位）比對同一家唱片公司，並循該公司藝術家的 TIDAL 歷年發行作品延伸查找；可直接以 rooPlayer 音訊引擎播放，或加入曲庫。': 'Matched against the TIDAL copyright field for the same label, then extended through that label’s artists’ TIDAL catalog. Play it directly with the rooPlayer engine, or add it to your library.',
    '▶ 播放該公司所有專輯': '▶ Play all albums from this label',
    '🔄 重新比對 TIDAL': '🔄 Re-check TIDAL',
    '重新連線 TIDAL 比對該發行公司': 'Reconnect to TIDAL and match this label',
    '依發行公司欄位比對': 'Matched by the label field',
    '載入中...': 'Loading...', '檢索中...': 'Searching...', '搜尋中...': 'Searching...',
    '掃描中...': 'Scanning...',

    // ===== 所有曲目 / 曲風 =====
    '所有曲目 Tracks': 'All Tracks',
    '曲風風格 Genres': 'Genres',
    '▶ 播放全部曲目': '▶ Play all tracks',

    // ===== 我的最愛 =====
    '最愛專輯 Favorite Albums': 'Favorite Albums',
    '最愛歌曲 Favorite Tracks': 'Favorite Tracks',
    '最愛藝術家 Favorite Artists': 'Favorite Artists',
    '▶ 播放全部最愛專輯': '▶ Play all favorite albums',
    '▶ 播放全部最愛歌曲': '▶ Play all favorite tracks',
    '▶ 播放最愛藝術家歌曲': '▶ Play favorite artists',
    '尚未收藏任何最愛專輯': 'No favorite albums yet',
    '尚未收藏任何最愛歌曲': 'No favorite tracks yet',
    '尚未收藏任何最愛藝術家': 'No favorite artists yet',
    '在任何專輯卡片上點擊 ♡ 空心愛心圖示即可加入我的最愛。': 'Tap the ♡ outline on any album card to add it to Favorites.',
    '在播放列左側愛心按鈕或曲目清單點擊 ♡ 即可收藏。': 'Tap the heart button in the player bar or the ♡ in any track list to favorite it.',
    '在藝術家介紹頁面或藝術家卡片上點擊 ⭐ 即可加入最愛藝術家。': 'Tap ⭐ on an artist page or artist card to favorite that artist.',

    // ===== 本機資料夾 / 資料庫 =====
    '本機音樂庫設定 Storage': 'Local Library Settings',
    '管理本地音樂儲存夾，自動監控並建立音訊母帶資料庫。': 'Manage local music folders; rooPlayer scans them and builds the master audio database.',
    '支援格式：FLAC (24/192 Hi-Res), WAV, AIFF, DSD/DSF, MP3, M4A, AAC, OGG': 'Supported formats: FLAC (24/192 Hi-Res), WAV, AIFF, DSD/DSF, MP3, M4A, AAC, OGG',
    '📂 選擇音樂資料夾並掃描': '📂 Choose a music folder and scan',
    '正在分析無損音訊中...': 'Analyzing lossless audio...',
    '停止匯入': 'Stop import',
    '正在停止匯入...': 'Stopping import...',
    '已停止匯入，未變更資料庫。': 'Import stopped — database unchanged.',
    '已加入的資料夾：': 'Added folders:',
    '尚未加入任何音樂資料夾，請點擊上方按鈕選取包含音樂的檔案夾。': 'No music folders yet — use the button above to pick a folder that contains music.',
    '💾 匯出資料庫': '💾 Export library',
    '📥 匯入資料庫': '📥 Import library',
    '匯出所有音樂資料及已加入的資料夾設定為 JSON 備份檔': 'Export all music data and folder settings to a JSON backup',
    '匯入資料庫備份檔並合併（自動略過重複曲目與資料夾）': 'Import and merge a backup (duplicate tracks and folders are skipped)',
    '資料庫匯入與合併報告': 'Library import & merge report',

    // ===== 搜尋結果 =====
    '本機端音樂庫專輯': 'Local library albums',
    '線上串流搜尋結果': 'Online streaming results',
    '線上各大串流平台相關作品，可點選各平台按鈕前往收聽。': 'Related releases on the major streaming services — use the platform buttons to listen.',
    '全部結果': 'All results',
    '📁 本機端專輯': '📁 Local albums',
    '🌐 線上串流 (KKBOX • TIDAL • QOBUZ • SPOTIFY)': '🌐 Online (KKBOX • TIDAL • QOBUZ • SPOTIFY)',
    '未在本機音樂庫找到相符的專輯，您可透過下方各大線上串流平台進行搜尋與試聽。': 'No matching albums in your local library — search and preview them on the streaming services below.',
    '線上相關專輯作品': 'Related online releases',
    'TIDAL 相符歌曲曲目 (直接點播)': 'Matching TIDAL tracks (play directly)',

    // ===== 播放列 / 全螢幕 =====
    '未播放曲目': 'Nothing playing',
    '點選任意曲目開始聆聽': 'Pick any track to start listening',
    '點擊展開專輯封面、播放列表與動態歌詞': 'Open album art, track list and live lyrics',
    '展開播放詳情與歌詞': 'Open playback details and lyrics',
    '播放 / 暫停': 'Play / Pause',
    '上一首': 'Previous', '下一首': 'Next',
    '⏮ 上一首': '⏮ Previous', '下一首 ⏭': 'Next ⏭',
    '循環模式': 'Repeat',
    '靜音切換': 'Mute',
    '播放佇列': 'Play queue',
    '播放隊列': 'Play queue',
    '本機播放': 'Local playback',
    '切換音訊輸出裝置 (本機 / DLNA / UPnP)': 'Change audio output (local / DLNA / UPnP)',
    'Line Out：最大音量輸出鎖定（鎖定時不可調音量）': 'Line Out: fixed maximum output level (volume cannot be adjusted while locked)',
    'WASAPI 獨佔模式：繞過 Windows 混音器，直接以裝置支援的最高取樣率 24-bit 輸出（獨佔期間系統音效暫停、音量鎖定最大）': 'WASAPI exclusive mode: bypasses the Windows mixer and outputs 24-bit at the device’s maximum sample rate (system sounds are paused and volume is locked at maximum while exclusive)',
    '查看 rooPlayer 音訊路徑 (Signal Path)': 'Show the rooPlayer signal path',
    'Signal Path (音訊路徑)': 'Signal Path',
    '即時訊號串流路徑': 'Live signal path',
    '原始母帶音訊源 (Bit-Perfect Lossless)': 'Source master audio (bit-perfect lossless)',
    '參數化等化器 (PEQ)': 'Parametric EQ (PEQ)',
    '卷積濾波器 (IR)': 'Convolution filter (IR)',
    '64-bit 浮點無損混音核心，零採樣損失處理': '64-bit floating lossless mixing core, zero sample loss',
    '動態歌詞 Lyrics': 'Live lyrics',
    '專輯播放列表': 'Album track list',
    '母帶音訊串流': 'Master audio stream',
    '關閉視窗 (Esc)': 'Close (Esc)',
    '點擊查看藝術家簡介': 'View artist biography',
    '點擊查看專輯詳情': 'View album details',

    // ===== 播放佇列 =====
    '佇列': 'Queue',

    // ===== DLNA / 輸出裝置 =====
    '音訊輸出設備 Audio Output Zones': 'Audio Output Zones',
    '自動搜尋區網 DLNA / UPnP 串流節點與本機音訊端點': 'Automatically finds LAN DLNA / UPnP renderers and local audio endpoints',
    '重新搜尋設備 🔄': 'Re-scan devices 🔄',
    '所有播放區域暫停': 'Pause All Zones',
    '重新搜尋': 'Rescan',
    '原生直通': 'Bit-Perfect',
    '待命中': 'Idle',
    '暫停此區域': 'Pause this zone',
    '繼續播放此區域': 'Resume this zone',
    '連線': 'Connect',
    '探測中...': 'Probing...',
    'Windows WASAPI Exclusive / DirectSound 本機輸出': 'Windows WASAPI Exclusive / DirectSound Local Output',
    'System Output 待命中': 'System Output Idle',
    '💻 本機音訊端點': '💻 Local audio endpoint',
    '本機音訊 (此電腦)': 'Local audio (this PC)',
    'Windows WASAPI Exclusive / DirectSound 核心': 'Windows WASAPI Exclusive / DirectSound core',
    '播放中端點': 'Now playing on',
    '指定 IP 探測連線': 'Probe a specific IP',
    '手動指定 IP 連線探測 (例如: 192.168.1.100)': 'Manually probe an IP address (e.g. 192.168.1.100)',
    '⏳ 串流準備中': '⏳ Preparing stream',
    '🔊 音量同步': '🔊 Volume Sync',
    '🔇 固定音量': '🔇 Fixed Volume',
    '🔊 軟體音量': '🔊 Soft Volume',
    '🔊 播放時控制': '🔊 Control on Play',
    '⏳ 偵測音量': '⏳ Checking Vol',
    '支援 UPnP 雙向音量同步': 'Supports UPnP two-way volume sync',
    '不支援軟體音量控制（固定電平輸出）': 'Software volume control unsupported (fixed-level output)',
    '已確認支援 AirPlay 軟體音量控制': 'AirPlay software volume control verified',
    '裝置不支援 AirPlay 音量控制': 'Device does not support AirPlay volume control',
    '裝置不支援 AirPlay 音量控制（固定音量）': 'Device does not support AirPlay volume control (fixed volume)',
    'AirPlay 支援播放中軟體音量控制（開播後驗證）': 'AirPlay supports volume control during playback (verified on play)',
    '正在探測音量控制支援度...': 'Probing volume control support...',

    // ===== DSP / 音訊路徑 =====
    '升頻引擎設定': 'Upsampling engine settings',
    '啟用/關閉 升頻引擎': 'Enable / disable the upsampling engine',
    '發燒級 64 位元浮點即時超取樣升頻濾波器，拓展音場細節與瞬態還原': 'Audiophile 64-bit floating real-time oversampling filter — expands soundstage detail and transient accuracy',
    'PCM 升頻取樣規格 (PCM Upsampling)': 'PCM upsampling target (PCM Upsampling)',
    '調變器階數 (Modulator Order)': 'Modulator order',
    '濾波器相位 (Filter Phase)': 'Filter phase',
    '取樣率轉換濾波器 (SRC Filter)': 'Sample Rate Conversion Filter (SRC)',
    '精準，線性相位': 'Precise, Linear Phase',
    '精準，最小相位': 'Precise, Minimum Phase',
    '平滑，線性相位': 'Smooth, Linear Phase',
    '平滑，最小相位': 'Smooth, Minimum Phase',
    '📖 搭配指南': '📖 Guide',
    '📖 規格與指南': '📖 Specs & Guide',
    '檢視 8 種取樣率轉換濾波器的實測規格、時域響應與發燒搭配指南': 'View benchmark specs, time-domain response and audiophile matching guide for all 8 SRC filters',
    '檢視各濾波器相位的實測規格、音質影響與發燒搭配指南': 'View benchmark specs, acoustic impact and matching guide for each filter phase',
    '線性相位': 'Linear phase',
    '線性相位 (零相位失真)': 'Linear phase (zero phase distortion)',
    '最小相位 (零預響鈴)': 'Minimum phase (no pre-ringing)',
    '混和 / 緩衰減 (溫潤類比)': 'Hybrid / Slow Decay (Warm Analog)',
    '純真還原 FIR (極致平坦)': 'Pure-Flat Restoration FIR (Ultra-Flat)',
    '高斯長脈衝 FIR (極低鈴振)': 'Gaussian Long FIR (Low Ringing)',
    '高斯最小相位 FIR (零預響鈴)': 'Gaussian Min-Phase FIR (Zero Pre-Ringing)',
    'EXT2 近似 FIR (超寬過渡帶)': 'EXT2 Approx FIR (Wide Transition)',
    'PS-EXT2 直譯 FIR (陡峭滾降+極深止帶)': 'PS-EXT2 Interpreted FIR (Steep & Deep)',
    '通帶 0~21.5kHz 絕對平坦（漣波 < 0.0001dB），零染色純淨還原，呈現錄音室母帶真實原貌': 'Absolute 0-21.5kHz passband flatness (ripple < 0.0001dB), uncolored bit-perfect studio master reproduction',
    '2x 整數倍頻': '2x integer upsampling',
    '4x 整數倍頻': '4x integer upsampling',
    '4x 整數倍頻 (推薦)': '4x integer upsampling (recommended)',
    '固定 96 kHz': 'Fixed 96 kHz',
    '固定 192 kHz': 'Fixed 192 kHz',
    '固定 384 kHz': 'Fixed 384 kHz',
    '可選 DSD 格式': 'Optional DSD formats',
    '固定升頻至 96 kHz / 24-bit': 'Fixed upsampling to 96 kHz / 24-bit',
    '固定升頻至 192 kHz / 24-bit': 'Fixed upsampling to 192 kHz / 24-bit',
    '固定升頻至 384 kHz / 24-bit (DXD 頂級解碼)': 'Fixed upsampling to 384 kHz / 24-bit (top-tier DXD decoding)',
    '44.1k➔88.2k, 48k➔96k (整數 2 倍超取樣)': '44.1k➔88.2k, 48k➔96k (integer 2x oversampling)',
    '44.1k➔176.4k, 48k➔192k (發燒推薦：整數倍頻相位最純淨)': '44.1k➔176.4k, 48k➔192k (audiophile pick: integer upsampling, cleanest phase)',
    '1-bit DSD 調變升頻 (PCM ➔ 1-bit DSD SDM Modulator)': '1-bit DSD modulation (PCM ➔ 1-bit DSD SDM modulator)',
    '2 階 (經典溫潤)': '2nd order (classic, warm)',
    '5 階 (CRFB 發燒推薦)': '5th order (CRFB, audiophile pick)',
    '7 階 (極致微動態)': '7th order (extreme micro-dynamics)',
    '2 階 Boser-Wooley 經典調變 (溫潤厚實，類比黑膠感)': '2nd-order Boser-Wooley classic modulator (warm and dense, vinyl-like)',
    '5 階 CRFB 雙重諧振零點調變 (發燒高動態，噪聲外推至 100kHz)': '5th-order CRFB double-resonant zero modulator (high dynamics, noise shaped beyond 100 kHz)',
    '7 階 CRFB 三重諧振零點調變 (極致微動態解析，極寬音場)': '7th-order CRFB triple-resonant zero modulator (extreme micro-detail, widest soundstage)',
    '啟用/關閉 參數化等化器': 'Enable / disable parametric EQ',
    '啟用/關閉 卷積濾波器': 'Enable / disable convolution filter',
    'ReplayGain 音量平衡': 'ReplayGain Volume Leveling',
    '音量平衡 (ReplayGain)': 'Volume Leveling (ReplayGain)',
    '音量平衡模式': 'Leveling mode',
    '曲目': 'Track',
    '專輯': 'Album',
    '智慧': 'Auto',
    '前級增益': 'Preamp',
    '無標籤曲目': 'Untagged fallback',
    '防止削頂失真': 'Prevent clipping',
    '音量平衡': 'ReplayGain',
    '自動掃描分析 ReplayGain 音量': 'Auto-analyze ReplayGain loudness',
    '📂 載入 IR 檔案…': '📂 Load an IR file…',
    '移除 IR': 'Remove IR',
    '目前的校正檔': 'Current Correction File',
    '尚未載入 IR。請選擇 16/24/32-bit WAV 脈衝響應檔（單聲道自動套用到左右聲道）。': 'No IR loaded. Choose a 16/24/32-bit WAV impulse response (mono is applied to both channels automatically).',
    '點空白格 → 輸入名稱 Enter 儲存目前設定 ・ 點儲存格載入 ・ 雙擊更名 ・ ✕ 刪除（两步確認）': 'Click an empty slot → type a name, Enter saves the current settings ・ click a slot to load ・ double-click to rename ・ ✕ to delete (two-step confirm)',

    // ===== 自訂濾波器 =====
    '🛠️ 自訂濾波器': '🛠️ Custom filters',
    '＋ 新建': '＋ New',
    '⚙ 管理': '⚙ Manage',
    '收合 ✕': 'Collapse ✕',
    '新建濾波器': 'New filter',
    '自訂濾波器管理': 'Custom filter manager',
    '尚無自訂濾波器 — 點「＋ 新建」於安全範圍內設計專屬濾波器': 'No custom filters yet — press “＋ New” to design one inside safe limits',
    '名稱': 'Name',
    '儲存槽': 'Slot',
    '例如：暖聲緩降': 'e.g. Warm gentle rolloff',
    'ⓘ 對聲音的影響': 'ⓘ Audible effect',
    '聲音特色描述（顯示於濾波器按鈕滑鼠提示）': 'How it sounds (shown in the filter button’s tooltip)',
    '例如：高頻柔化、鈴振不可聽': 'e.g. softens highs, ringing inaudible',
    '中負荷': 'Medium load',
    '低負荷': 'Low load',
    '高負荷': 'High load',
    '無法產生預覽（請檢查參數）': 'No preview available (please check the parameters)',
    '綠＝可聽音頻保留區・黃虛線＝濾波器截止點（圖上可直接拖曳）・琥珀＝過渡帶（高頻滾降位置）・紅＝升頻鏡像被抑制的區域': 'Green = audible range preserved ・ yellow dashed line = filter cutoff (drag it right on the graph) ・ amber = transition band (where the highs roll off) ・ red = images from upsampling being suppressed',
    '黃色截止線可直接左右拖曳＝調整截止延伸；綠區原音保留、琥珀為過渡帶、紅區鏡像被抑制': 'Drag the yellow cutoff line left/right to adjust cutoff extension; green keeps the original audio, amber is the transition band, red shows images being suppressed',
    '通帶平坦區・源Nyquist 標記・鏡像泄漏區・止帶（-120dB 底）': 'Passband flat region ・ source Nyquist marker ・ image leakage band ・ stop band (-120 dB floor)',
    '自訂濾波器以純參數儲存，引擎自動做安全驗證與夾限；任何異常自動退回線性相位，不影響播放穩定。': 'Custom filters are stored as pure parameters; the engine validates and clamps them, and falls back to linear phase on any anomaly, so playback stability is unaffected.',
    '參數窗（滑桿可調）': 'Parametric window (adjustable sliders)',
    '餘弦窗（固定性格）': 'Cosine windows (fixed character)',

    // ===== KKBOX =====
    'KKBOX 帳號': 'KKBOX account',
    '🔑 KKBOX 帳號': '🔑 KKBOX account',
    '🏆 即時排行榜': '🏆 Charts',
    '✨ 精選推薦': '✨ Featured',
    '🏆 KKBOX 即時排行榜': '🏆 KKBOX charts',
    '🆕 KKBOX 新歌速爆': '🆕 KKBOX new hits',
    '🔄 重新整理': '🔄 Refresh',
    'KKBOX 官方權威熱門榜單 • 支援整榜一鍵播放與匯入佇列': 'The official KKBOX chart • play the whole chart or add it to your queue in one click',
    '華語、西洋、日韓即時焦點速爆新歌，掌握第一手潮流發行': 'Breaking Mandarin, Western and Asian releases, updated in real time',
    '瀏覽 KKBOX 即時熱門排行榜': 'Browse the KKBOX charts',
    '發現 KKBOX 速爆最新發行歌曲': 'See the latest breaking releases',
    '🔍 KKBOX 線上搜尋結果': '🔍 KKBOX search results',
    '在 KKBOX 百萬曲庫搜尋歌曲/歌手/專輯...': 'Search songs, artists or albums in the KKBOX catalog...',
    '❮ 返回排行榜': '❮ Back to charts',
    '❮ 返回列表': '❮ Back to list',
    '歌單名稱': 'Playlist name',
    '歌單描述與簡介': 'Playlist description',
    'KKBOX 帳號連線資訊': 'KKBOX account',
    '登入 KKBOX 會員帳號': 'Sign in to your KKBOX account',
    'KKBOX 帳號 (Email 或 手機號碼)': 'KKBOX account (email or phone number)',
    '請輸入 KKBOX 密碼': 'Enter your KKBOX password',
    '密碼 (選填)': 'Password (optional)',
    '儲存會員帳號': 'Save account',
    'API 串流長度': 'Stream length',
    '完整全曲與 Hi-Fi 無損': 'Full tracks and Hi-Fi lossless',
    'KKBOX 串流技術說明': 'How KKBOX streaming works',
    '💡 KKBOX 線上曲庫模式：可一鍵點播排行榜、精選歌單與最新單曲，或匯入整張歌單至 rooPlayer 播放佇列，由原生播放核心與 DLNA 統一控制。': 'KKBOX online catalog: play the charts, featured playlists and new releases in one click, or import a whole playlist into the rooPlayer queue, controlled by the same playback engine and DLNA zones.',

    // ===== TIDAL =====
    '在系統瀏覽器開啟 TIDAL': 'Open TIDAL in system browser',
    '搜尋 TIDAL 專輯、藝術家...': 'Search TIDAL albums or artists...',
    'TIDAL 帳號': 'TIDAL account',
    '💎 TIDAL 帳號': '💎 TIDAL account',
    '💎 發燒推薦': '💎 Audiophile picks',
    '📑 官方歌單': '📑 Curated playlists',
    '❤️ 我的收藏': '❤️ My collection',
    '最新發行 Hi-Res 專輯': 'New Hi-Res releases',
    'TIDAL 官方主題與發燒評測播放清單': 'TIDAL official themed and audiophile review playlists',
    '瀏覽我的 TIDAL 雲端最愛收藏': 'Browse my TIDAL favorites',
    '🆕 最新發行專輯 (New Releases)': '🆕 New releases',
    '📑 TIDAL 官方精選歌單 (Official Curated Playlists)': '📑 TIDAL official curated playlists',
    '❤️ 我的 TIDAL 雲端收藏': '❤️ My TIDAL collection',
    '已同步您的 TIDAL 帳號收藏清單': 'Your TIDAL favorites are synced',
    '全球官方同步首發無損母帶專輯與新單曲': 'Lossless master albums and new singles, released worldwide at the same time',
    'TIDAL 官方精心編選之發燒評測、高動態母帶與主題歌單 • 支援一鍵整張點播與匯入佇列': 'Officially curated audiophile review, high-dynamics master and themed playlists • play a whole list or add it to your queue',
    '古典交響名盤': 'Classical & symphonic',
    '全球熱播榜單': 'Global charts',
    '發燒人聲女聲': 'Audiophile vocals',
    '藍調爵士名演': 'Blues & jazz',
    '放鬆輕音樂 Chill': 'Chill & easy listening',
    '發燒音響 Hi-Res': 'Hi-Res audiophile',
    '官方母帶 Masters': 'Official masters',
    '🔍 TIDAL 線上搜尋結果': '🔍 TIDAL search results',
    '在 TIDAL Hi-Res 百萬曲庫搜尋歌曲/專輯/藝術家...': 'Search tracks, albums or artists in the TIDAL Hi-Res catalog...',
    '❮ 返回發燒推薦': '❮ Back to audiophile picks',
    '💿 相符專輯 Albums': '💿 Matching albums',
    '🎵 相符曲目 Tracks': '🎵 Matching tracks',
    'TIDAL 發燒串流帳號連線': 'TIDAL audiophile streaming account',
    '🔑 開啟官方登入視窗': '🔑 Open the official sign-in window',
    '進階：手動貼上 Access Token 或自訂連線': 'Advanced: paste an Access Token or connect manually',
    'TIDAL 官方已連線': 'Connected to TIDAL',
    '中斷連線 (登出)': 'Disconnect (sign out)',
    '正在等待登入完成並自動擷取授權...': 'Waiting for sign-in to finish and the token to be captured...',
    '🔄 若視窗已進入 TIDAL 首頁，點此立即完成同步': '🔄 If the window already reached the TIDAL home page, click here to finish now',
    '儲存 Token': 'Save token',
    'User ID (選填)': 'User ID (optional)',
    '尚未連線至 TIDAL 發燒雲端曲庫': 'Not connected to the TIDAL catalog',
    '立即登入 TIDAL': 'Sign in to TIDAL now',
    '登入您的 TIDAL 帳號，即可以 rooPlayer 原生音訊引擎直接串流 24-bit Hi-Res MAX 母帶音質，並無縫整合本機與線上曲庫。': 'Sign in to stream 24-bit Hi-Res MAX masters through the rooPlayer native audio engine, integrated seamlessly with your local library.',
    '在 rooPlayer 登入您的 TIDAL 帳號，享受無縫融合本機與雲端的 Hi-Res Lossless FLAC 發燒串流體驗。': 'Sign in to TIDAL inside rooPlayer and enjoy Hi-Res lossless FLAC streaming fused with your local library.',
    '點擊下方按鈕將開啟 TIDAL 官方登入視窗，支援 Email、Google、Apple 或 Facebook 登入，完成後自動授權綁定。': 'The button below opens the official TIDAL sign-in window (Email, Google, Apple or Facebook); authorization is linked automatically afterwards.',
    '一鍵開啟 TIDAL 官方登入': 'Sign in to TIDAL in one click',
    '正在載入 TIDAL 最新發行專輯...': 'Loading TIDAL new releases...',
    '正在載入 TIDAL 官方歌單...': 'Loading TIDAL curated playlists...',
    '正在載入您的 TIDAL 最愛專輯...': 'Loading your TIDAL favorites...',
    '正在載入 KKBOX 即時排行榜...': 'Loading the KKBOX charts...',
    '正在載入 KKBOX 新歌歌單...': 'Loading KKBOX new releases...',
    '💡 TIDAL 發燒無損曲庫：支援 24-bit/192kHz Hi-Res MAX、Native DSP 即時倍頻與 1-bit DSD 調變，可一鍵點播整張專輯或無縫加入本機曲庫。': 'TIDAL lossless catalog: 24-bit/192 kHz Hi-Res MAX, native DSP upsampling and 1-bit DSD modulation. Play a whole album in one click or add it to your library.',
    '發燒串流核心功能已就緒': 'Audiophile streaming is ready',
    '混合曲庫整合': 'Combined local + online library',
    '聲音引擎直通': 'Audio engine pass-through',
    'DLNA 投播': 'DLNA casting',
    '重新連線': 'Reconnect',

    // ===== 說明頁快速導覽 =====
    '軟體說明與操作手冊': 'About rooPlayer & User Manual',
    '版本資訊、功能架構、授權條款、免責聲明與詳細選單使用指引。': 'Version information, feature architecture, license terms, disclaimer and a detailed guide to every menu.',
    '📖 各選單操作手冊': '📖 Menu manual',
    '🔬 濾波器音質評測報告': '🔬 Filter acoustic report',
    '📜 使用授權範圍': '📜 License',
    '⚖️ 免責聲明': '⚖️ Disclaimer',
    '⚙️ 核心音訊規格': '⚙️ Audio specifications',
    '🔄 檢查更新': '🔄 Check for Updates',
    '✨ 發現新版本 rooPlayer': '✨ New rooPlayer Update Available',
    '略過此版本': 'Skip this version',
    '前往 GitHub': 'Open GitHub',
    '稍後再說': 'Later',
    '立即下載並安裝': 'Download & Install',
    '正在檢查更新...': 'Checking for updates...',
    '準備下載更新...': 'Preparing download...',
    '由 Microsoft Store 自動管理更新': 'Updates managed by Microsoft Store',
    '正在驗證 SHA-256 校驗碼...': 'Verifying SHA-256 checksum...',
    '驗證通過，正在啟動安裝程式...': 'Verified! Launching installer...',

    // ===== Roon 風格播放畫面 =====
    '動態歌詞': 'Synced Lyrics',
    '動態背景': 'Dynamic Backdrop',
    '開啟動態背景': 'Enable dynamic backdrop',
    '關閉動態背景': 'Disable dynamic backdrop',
    '專輯封面': 'Album Artwork',
    '專輯資料': 'Album Info',
    '專輯歌曲清單': 'Album Tracks',
    '收錄於': 'From',
    '藝術家：': 'Artist: ',
    '尚無此專輯的詳細介紹資料。': 'No detailed review available for this album.',
    '正在載入專輯資料...': 'Loading album info...',

    // ===== 補齊全頁面靜態文字與屬性（總覽／清單／詳情／串流／設定／DSP／編輯器） =====
    '隨機播放': 'Shuffle', '加入待播清單': 'Add to Queue',
    '清除紀錄': 'Clear History',
    '依更新時間 (最新優先)': 'Updated (newest first)',
    '依建立時間 (最新優先)': 'Created (newest first)',
    '依清單名稱 (A-Z)': 'Playlist Name (A–Z)',
    '依曲目數 (由多到少)': 'Track Count (most first)',
    '依總時長 (由長到短)': 'Duration (longest first)',
    '新增清單': 'New Playlist',
    '儲存目前隊列': 'Save Current Queue',
    '匯入清單': 'Import Playlist',
    '重新命名': 'Rename',
    '加入目前隊列': 'Add Current Queue',
    '匯出 M3U': 'Export M3U',
    '匯出 JSON': 'Export JSON',
    '刪除清單': 'Delete Playlist',
    '搜尋關鍵字：': 'Search keyword:',
    '本機端專輯': 'Local Albums',
    '線上串流 (KKBOX • TIDAL • QOBUZ • SPOTIFY)': 'Streaming (KKBOX • TIDAL • QOBUZ • SPOTIFY)',
    '正在連線檢索 KKBOX、TIDAL、QOBUZ、SPOTIFY 線上音樂作品...': 'Searching KKBOX, TIDAL, QOBUZ, and SPOTIFY...',
    '專輯介紹': 'Review',
    '製作團隊': 'Credits',
    '曲目清單 (': 'Tracks (',
    '首)': ' tracks)',
    '專輯介紹 Album Review': 'Album Review',
    '製作團隊 Credits': 'Credits',
    '讀取中...': 'Loading...',
    '尚無製作人員與詞曲詳細標籤。': 'No detailed credits or songwriting tags available.',
    '在本機音樂庫與 TIDAL 上的其他音樂作品。': 'Other releases in your local library and on TIDAL.',
    '目前本機音樂庫與 TIDAL 尚無其他音樂作品。': 'No other releases found in your local library or on TIDAL.',
    '相關專輯': 'Related Albums',
    '0 張關聯': '0 related',
    '由其他藝人演出，且與本專輯共有製作人、作曲人、作詞人、編曲人、樂手或演出者的專輯（混合比對本機無損庫與 TIDAL 曲庫；滑過封面可檢視共同人員，點擊開啟專輯）。': 'Albums by other artists sharing performers, producers, composers, lyricists, arrangers, or musicians across your local library and TIDAL (hover to inspect shared credits; click to open).',
    '全部共同人員': 'All Shared Credits',
    '製作人': 'Producer',
    '作曲': 'Composer',
    '作詞': 'Lyricist',
    '編曲': 'Arranger',
    '樂手／演奏': 'Musician',
    '指揮': 'Conductor',
    '樂團': 'Orchestra',
    '合唱團': 'Choir',
    '獨奏者': 'Soloist',
    '人員': 'People',
    '廠牌': 'Labels',
    '目前篩選發行年份：': 'Filtered year:',
    '清除篩選 ✕': 'Clear ✕',
    '歌手': 'Performer',
    '其他藝人的專輯，依相同曲目收錄、音樂類型（': 'Albums by other artists, matched by shared tracks, genre (',
    '）、語言、年代、發行廠牌與音質規格綜合判斷；關聯不足者不顯示，卡片標示原因，滑過可看完整依據。': '), language, era, label, and audio format; hover for full matching details.',
    'ARTIST PROFILE • 藝術家與音樂人總覽': 'ARTIST PROFILE',
    '本機專輯': 'Local Albums',
    '首歌曲': 'tracks',
    '歌手簡介與背景': 'Biography',
    '發行作品': 'Discography',
    '參與製作 / Credits': 'Credits',
    '本機音樂庫收藏': 'In Your Library',
    '顯示該藝術家在 TIDAL 上尚未列入收藏的專輯，可直接播放或點擊加入曲庫。': 'Albums by this artist on TIDAL not yet in your library — play directly or add to library.',
    '常共同合作的夥伴': 'Frequent Collaborators',
    '依身分角色探索作品（本機 + TIDAL）': 'Explore by Role (Local + TIDAL)',
    '全部角色': 'All Roles',
    '錄音／混音工程': 'Recording / Mixing',
    '此角色目前沒有對應的專輯紀錄。': 'No albums found for this role.',
    '參與曲目明細 (': 'Credited Tracks (',
    '張專輯': 'albums',
    '位藝術家': 'artists',
    '重新比對 TIDAL': 'Re-match TIDAL',
    '本機音樂庫收藏（該公司發行）': 'In Your Library (This Label)',
    'TIDAL 該公司發行專輯': 'TIDAL Releases by This Label',
    '正在連線 TIDAL 並比對該發行公司的專輯...': 'Matching albums from this label on TIDAL...',
    '專輯名稱': 'Album Title',
    '立刻播放': 'Play Now',
    '▶ 順序播放全部曲目': '▶ Play All Tracks',
    '🔀 隨機播放此音樂類型': '🔀 Shuffle Genre',
    '➕ 加入待播清單': '➕ Add to Queue',
    '你音樂資料庫中的專輯': 'Albums in Your Library',
    '你音樂資料庫中的藝術家': 'Artists in Your Library',
    '為 流行 / 搖滾 粉絲推薦的新作品': 'New Releases for Pop / Rock Fans',
    '推薦專輯': 'Recommended Albums',
    '掃描本機資料夾': 'Scan Local Folder',
    '選擇音樂資料夾並掃描': 'Select & Scan Music Folder',
    '匯出資料庫': 'Export Library',
    '匯入資料庫': 'Import Library',
    '新增 SAMBA / NAS 網路共用連線': 'Add SAMBA / NAS Network Share',
    '自動搜尋區域網路 SAMBA / NAS 伺服器': 'Auto-Discover LAN SAMBA / NAS Servers',
    '瀏覽區域網路共用資料夾 (UNC)': 'Browse Network Shares (UNC)',
    '手動輸入 SAMBA 連線參數': 'Manual SAMBA Connection',
    '發現的區域網路 SAMBA / NAS 伺服器': 'Discovered LAN SAMBA / NAS Servers',
    '0 台伺服器': '0 servers',
    '關閉 ✕': 'Close ✕',
    '伺服器 IP 或主機名稱 (必填)': 'Server IP or Hostname (Required)',
    '共用資料夾名稱 (選填)': 'Shared Folder Name (Optional)',
    '例如: music，不知道可留空': 'e.g. music (leave blank if unsure)',
    'NAS 上分享給其他裝置使用的資料夾': 'A folder that the NAS shares with other devices',
    '列出共用資料夾': 'List Shared Folders',
    '正在列出共用資料夾...': 'Listing shared folders...',
    '選擇存放音樂的資料夾': 'Choose the folder that holds your music',
    '子目錄路徑 (選填)': 'Subfolder Path (Optional)',
    '帳號 (選填，訪客留空)': 'Username (Optional, blank for guest)',
    '連線並掃描 SAMBA 音樂庫': 'Connect & Scan SAMBA Share',
    '正在分析 SAMBA 遠端音訊...': 'Scanning remote SAMBA audio...',
    '已連線的 SAMBA 網路資料夾': 'Connected SAMBA Network Folders',
    '已成功掛載的區域網路音樂庫，曲目已全量匯總至總覽、專輯與曲目頁面。': 'Mounted network shares are integrated into Overview, Albums, and Tracks.',
    '尚未加入任何 SAMBA 網路資料夾，請點擊上方按鈕瀏覽或手動輸入 NAS 共用設定。': 'No SAMBA network folders added yet. Click above to browse or enter NAS share details.',
    '依新增順序 (最新優先)': 'Date Added (newest first)',
    '依新增順序 (最舊優先)': 'Date Added (oldest first)',
    '依專輯名稱 (A-Z)': 'Album Title (A–Z)',
    '依藝術家名稱': 'Artist Name',
    '依發行年份 (最新)': 'Release Year (newest)',
    '依歌曲名稱 (A-Z)': 'Track Title (A–Z)',
    '依專輯名稱': 'Album Title',
    '依藝術家名稱 (A-Z)': 'Artist Name (A–Z)',
    '依專輯數量 (最多)': 'Album Count (most first)',
    '依曲目數量 (最多)': 'Track Count (most first)',
    '搜尋': 'Search',
    '登出': 'Sign Out',
    '即時排行榜': 'Live Charts',
    '精選推薦': 'Featured',
    '新歌速爆': 'New Releases',
    'KKBOX 線上曲庫模式': 'KKBOX Online Mode',
    '官方熱門榜單，支援整榜播放與加入佇列': 'Official top charts — play full charts or add to queue',
    '重新整理': 'Refresh',
    '正在載入即時排行榜...': 'Loading live charts...',
    '官方主題選品、情境音樂與類型合輯': 'Curated themes, moods, and genre collections',
    '正在載入精選歌單...': 'Loading featured playlists...',
    '華語、西洋、日韓最新焦點發行': 'Latest releases across Mandopop, Western, Japanese, and Korean',
    '正在載入新歌歌單...': 'Loading new release playlists...',
    '搜尋結果': 'Search Results',
    '返回排行榜': 'Back to Charts',
    '返回列表': 'Back to List',
    '▶ 立即播放': '▶ Play Now',
    '加入佇列': 'Add to Queue',
    '發燒推薦': 'Audiophile Picks',
    '最新發行': 'New Releases',
    '官方歌單': 'Official Playlists',
    '我的收藏': 'My Collection',
    'TIDAL 發燒無損曲庫': 'TIDAL Hi-Res Lossless',
    '尚未連線至 TIDAL': 'Not Connected to TIDAL',
    '登入您的 TIDAL 帳號，即可直接串流 24-bit Hi-Res 無損母帶並與本機音樂庫整合。': 'Sign in to your TIDAL account to stream 24-bit Hi-Res lossless audio integrated with your local library.',
    '精選 Hi-Res 高解析母帶專輯，支援直接播放與加入曲庫': 'Curated Hi-Res lossless albums — play directly or add to your library',
    '發燒名盤': 'Reference Classics',
    '發燒女聲': 'Audiophile Vocals',
    '古典交響': 'Classical & Symphony',
    '經典爵士': 'Classic Jazz',
    '西洋潮流': 'Western Pop',
    '正在載入發燒推薦專輯...': 'Loading audiophile picks...',
    '同步首發無損母帶專輯與新單曲': 'Latest lossless albums and singles',
    '正在載入最新發行專輯...': 'Loading new releases...',
    '官方編選之發燒評測、高動態母帶與主題歌單': 'Official reference, high-dynamic, and themed playlists',
    '發燒音響': 'Audiophile',
    '官方母帶': 'Master Picks',
    '發燒人聲': 'Vocals',
    '藍調爵士': 'Blues & Jazz',
    '放鬆輕音樂': 'Chill & Acoustic',
    '全球熱播': 'Global Hits',
    '正在載入官方歌單...': 'Loading official playlists...',
    '最愛專輯 (': 'Favorite Albums (',
    '最愛歌曲 (': 'Favorite Tracks (',
    '我的歌單 (': 'My Playlists (',
    '一鍵匯入全部最愛專輯至音樂庫': 'Import All Favorite Albums to Library',
    '正在載入最愛專輯...': 'Loading favorite albums...',
    '▶ 播放全部': '▶ Play All',
    '匯入至本機曲庫': 'Import to Local Library',
    '加入播放佇列': 'Add to Queue',
    '返回發燒推薦': 'Back to Audiophile Picks',
    '設定': 'Settings',
    '一般': 'General',
    '音訊裝置': 'Audio Devices',
    '外部顯示器': 'External Display',
    '支援的裝置': 'Supported Devices',
    '音訊處理流程': 'Signal Flow',
    '執行記錄': 'Log',
    '錯誤與警告': 'Errors & Warnings',
    '開啟資料夾': 'Open Folder',
    '匯出': 'Export',
    '此 電腦': 'This PC',
    '音訊輸出': 'Audio Output',
    '曲庫': 'Library',
    '串流服務': 'Streaming Services',
    '接收與擷取': 'Receive & Capture',
    '接收': 'Receive',
    '分享與顯示': 'Sharing & Display',
    '系統與視窗行為': 'System & Window Behavior',
    '程式關閉至系統狀態列': 'Minimize to System Tray on Close',
    '否': 'Off',
    '曲庫資料庫': 'Library Database',
    '播放快取': 'Playback Cache',
    '恢復預設': 'Reset',
    '預設': 'Default',
    '將 10 個頻段恢復為預設': 'Restore the 10 default bands',
    '已恢復預設頻段': 'Default bands restored',
    'TIDAL 快取上限': 'TIDAL Cache Limit',
    'TIDAL 快取資料夾': 'TIDAL Cache Folder',
    'Spotify 快取上限': 'Spotify Cache Limit',
    'Spotify 換歌不中斷（DLNA）': 'Gapless Spotify Track Changes (DLNA)',
    '換歌時不重新連線，但播放器上不會顯示歌名與封面': 'Keeps one connection across tracks, but the player will not show titles or covers',
    'Spotify 快取資料夾': 'Spotify Cache Folder',
    '不限': 'Unlimited',
    '是': 'On',
    '自動掃描歌曲資料庫': 'Auto-Scan Library Folders',
    'MusicBrainz 專輯辨識': 'MusicBrainz Album Matching',
    '選擇正確的版本': 'Choose the Right Release',
    '選擇正確的 MusicBrainz 版本': 'Choose the right MusicBrainz release',
    '貼上 MusicBrainz 版本網址': 'Paste a MusicBrainz release address',
    '就是這張': 'This one',
    '目前使用': 'In use',
    '都不是': 'None of these',
    '略過': 'Skip',
    '查看': 'View',
    '繼續': 'Resume',
    '顯示全部': 'Show All',
    '更正': 'Correct',
    '尚無候選版本': 'No suggestions yet',
    '同一首歌的其他版本': 'Other Versions of These Songs',
    '發行公司': 'Record Label',
    '只比對到歌名，詞曲作者尚未確認': 'Only the title matches; the writers are not confirmed',
    '播放這個版本': 'Play this version',
    '關聯圖': 'Relations',
    '同一首歌': 'Same Song',
    '錄音工程': 'Engineering',
    '只看已確認': 'Confirmed only',
    '詞曲': 'Songwriting',
    '製作與編曲': 'Production & Arranging',
    '同唱同奏': 'Performing',
    '團員與團體': 'Members & Bands',
    '透過他們連到的歌手': 'Artists They Lead To',
    '不列出只比對到歌名，或可能是同名者的人': 'Leave out people matched only by a song title or a name others may share',
    '回到這位藝術家': 'Back to this artist',
    '沒有關聯的人': 'No related people',
    '錄過同一首歌': 'Recorded the Same Song',
    '曲庫中找不到這首歌': 'This song is no longer in the library',
    '各自錄過同一首歌': 'Recorded the same song separately',
    '只比對到歌名': 'Only the title matches',
    '開啟藝術家頁': 'Open Artist',
    '以此人為中心': 'Center on This Person',
    '一起演唱或演奏': 'Performed together',
    '一起寫歌': 'Wrote songs together',
    '製作或編曲同一首歌': 'Produced or arranged the same song',
    '在同一首歌演奏': 'Played on the same song',
    '經由': 'Through',
    '和聲': 'Backing vocals',
    '貝斯': 'Bass',
    '吉他': 'Guitar',
    '鼓': 'Drums',
    '打擊樂器': 'Percussion',
    '鋼琴': 'Piano',
    '鍵盤': 'Keyboards',
    '小提琴': 'Violin',
    '中提琴': 'Viola',
    '大提琴': 'Cello',
    '弦樂': 'Strings',
    '薩克斯風': 'Saxophone',
    '小號': 'Trumpet',
    '長號': 'Trombone',
    '長笛': 'Flute',
    '豎琴': 'Harp',
    '程式編寫': 'Programming',
    '不列出只比對到歌名，或可能是同名者的專輯': 'Leave out albums matched only by a song title or a name others may share',
    '回到這張專輯': 'Back to this album',
    '沒有關聯專輯': 'No related albums',
    '開啟專輯': 'Open Album',
    '以這張為中心': 'Center on This Album',
    '關聯強度': 'Strength of the relation',
    '不同演出者，詞曲作者相符': 'Different performers, same writers',
    '不同演出者，只比對到歌名': 'Different performers, only the title matches',
    '同一位演出者的同一首歌': 'The same song by the same performer',
    '發行公司相同': 'Same record label',
    '中央專輯的歌手，也在這張演出': 'The artist of the center album also performs here',
    '這張的歌手，也在中央專輯演出': "This album's artist also performs on the center one",
    '中央專輯的歌手，在這張擔任': 'The artist of the center album worked here:',
    '這張的歌手，在中央專輯擔任': "This album's artist worked on the center one:",
    '可能是同名的另一個人': 'May be another person of the same name',
    '這張': 'This',
    '中央': 'Center',
    '藝人作品年表與人物關係（MusicBrainz）': 'Artist Discography and Relationships (MusicBrainz)',
    '相近藝人（TIDAL）': 'Similar Artists (TIDAL)',
    '人物關係': 'Relationships',
    '相近藝人': 'Similar Artists',
    '作品年表': 'Discography',
    '作品類型': 'Release type',
    '只看未收藏': 'Not in library only',
    '這不是我要找的藝人': 'This is not the right artist',
    '這是哪一位？': 'Which one is this?',
    '已在曲庫': 'In library',
    '其他名義': 'Also known as',
    '所屬團體': 'Member of',
    '子團體': 'Subgroups',
    '成員': 'Members',
    '現場': 'Live',
    '合輯': 'Compilation',
    '其他': 'Other',
    '重試': 'Retry',
    '合作計畫': 'Collaborations',
    '指揮的樂團': 'Orchestras conducted',
    '老師': 'Teachers',
    '學生': 'Students',
    '協力樂手': 'Supporting musicians',
    'MusicBrainz 忙碌中': 'MusicBrainz is busy',
    'TIDAL 找不到這張專輯': 'Album not found on TIDAL',
    '無法連線 TIDAL，請稍後再試': 'Cannot reach TIDAL. Try again later.',
    '自動補抓本機專輯社群評分': 'Auto-Fetch Community Album Ratings',
    '清除': 'Clear',
    '需要 RAOP 私鑰（': 'Requires RAOP private key (',
    '）以支援 iPhone / iPad 連線：': ') for iPhone / iPad connections:',
    '點擊上方連結下載': 'Click the link above to download',
    '改名為': 'rename to',
    '，放入': ', and place in',
    '（macOS 為': '(on macOS:',
    '）或執行檔同資料夾。': ') or alongside the executable.',
    '關閉再重新開啟上方「AirPlay 接收器」開關即可生效。': 'Toggle the AirPlay Receiver switch off and back on to apply.',
    '外部音訊輸入擷取': 'External Audio Capture',
    '載入裝置中...': 'Loading devices...',
    '媒體伺服器': 'Media Server',
    'OpenSubsonic / Subsonic 伺服器': 'OpenSubsonic / Subsonic Server',
    '伺服器網址': 'Server URL',
    '複製網址': 'Copy URL',
    '帳號': 'Username',
    '密碼': 'Password',
    '儲存帳密': 'Save Credentials',
    '隨機新密碼': 'Random Password',
    '串流套用 rooDSP 漸進式升頻': 'Apply rooDSP Progressive Upsampling to Streams',
    'Tailscale HTTPS 遠端存取': 'Tailscale HTTPS Remote Access',
    'HTTPS 網址': 'HTTPS URL',
    '複製 HTTPS 網址': 'Copy HTTPS URL',
    '網路串流裝置': 'Network Streaming Devices',
    '網頁顯示器': 'Web Display',
    '在支援的網頁瀏覽器中啟用一個 rooPlayer 網頁版音樂資訊顯示頁面，於區網內的電腦、平板或電視全螢幕顯示專輯封面、播放進度與同步歌詞。': 'Enable a full-screen web display page for album art, playback progress, and synced lyrics on any PC, tablet, or TV on your local network.',
    '網頁顯示器網址': 'Web Display URL',
    '複製連結': 'Copy Link',
    '在瀏覽器開啟': 'Open in Browser',
    '請確保手機、平板或電視與此電腦連線至相同的區網 (Wi-Fi / LAN)。於網頁內點擊右下角按鈕或按 F 鍵即可切換全螢幕。': 'Ensure your phone, tablet, or TV is on the same Wi-Fi / LAN. Click the bottom-right button or press F to toggle full screen.',
    '0 款 SVG 圖案': '0 SVG icons',
    '功能使用說明': 'How to Use the Features',
    'DSP 實測數據與搭配指南': 'DSP Measurements & Pairing Guide',
    '核心技術規格': 'Technical Specifications',
    '授權與開源宣告': 'License & Open Source',
    '免責聲明': 'Disclaimer',
    '動態範圍餘量管理': 'Headroom Management',
    '停用': 'Disabled',
    '取樣率轉換': 'Sample Rate Conversion',
    '濾波器': 'Filter',
    '略過所有濾波器': 'Bypass All Filters',
    '參數等化器': 'Parametric EQ',
    '溫暖厚實': 'Warm & Full',
    '明亮通透': 'Bright & Airy',
    '人聲突出': 'Vocal Forward',
    '低頻飽和': 'Deep Bass',
    '平直': 'Flat',
    '自訂': 'Custom',
    '低架': 'Low shelf',
    '峰值': 'Peak',
    '高架': 'High shelf',
    '低通': 'Low pass',
    '高通': 'High pass',
    '陷波': 'Notch',
    '增益': 'Gain',
    '頻率 (Hz)': 'Frequency (Hz)',
    '增益 (dB)': 'Gain (dB)',
    '全頻': 'Full',
    '頻率範圍': 'Frequency range',
    '縱軸範圍': 'Vertical range',
    '拖曳調整頻率與增益，滾輪調整 Q，按兩下開關頻段': 'Drag for frequency and gain, scroll for Q, double-click to switch a band on or off',
    '預設值': 'Presets',
    '啟用': 'Enabled',
    '頻率': 'Frequency',
    '類型': 'Type',
    'PCM 升頻': 'PCM Upsampling',
    'DSD 升頻': 'DSD Upsampling',
    '調變器階數': 'Modulator',
    '5 階 (CRFB)': '5th Order (CRFB)',
    '7 階 (CLANS)': '7th Order (CLANS)',
    'DSD 傳輸方式': 'DSD Transport',
    'DSF 直通': 'DSF Direct',
    'DSF 與 DFF 檔略過所有音效處理': 'DSF and DFF files skip all sound processing',
    'DSD 餘裕': 'DSD Headroom',
    '電台音質強化': 'Radio Enhancer',
    '多區群組同步': 'Multi-Room Group',
    '群組': 'Group',
    '套用群組': 'Apply Group',
    '解除群組': 'Ungroup',
    '未群組': 'Ungrouped',
    '延遲補償': 'Sync Delay',
    '類比處理與模擬': 'Analog Processing & Emulation',
    '類比處理': 'Analog Processing',
    '類比模擬': 'Analog Character',
    '黑膠': 'Vinyl',
    '盤帶': 'Open-Reel',
    '卡帶': 'Cassette',
    '強度': 'Depth',
    '底噪／抖晃': 'Noise / Wow',
    'Spotify Soloist 申請位址': 'Spotify Soloist Application',
    '輕度': 'Light',
    '標準': 'Medium',
    '強力': 'Strong',
    '削波修復': 'De-Clip',
    '目前為本機輸出（System Output），播放時將自動以 2x PCM（最高 96kHz，獨佔模式可達 4x）升頻並保留所選濾波器；原生 DSD 升頻於 DLNA 設備生效。': 'System Output active: automatically upsamples to 2x PCM (up to 96 kHz, or 4x in Exclusive mode) with your selected filter; native DSD upsampling applies to DLNA/ASIO devices.',
    '量化抖動': 'Dithering',
    'DAC 位元深度': 'DAC Bit Depth',
    '自動': 'Auto',
    '轉換濾波器': 'Resampling Filter',
    '規格指南 ↗': 'Specs Guide ↗',
    '自訂濾波器': 'Custom Filter',
    '管理': 'Manage',
    '尚無自訂濾波器 — 點「＋ 新建」設計專屬濾波器': 'No custom filters yet — click "+ New" to design one',
    '窗函數': 'Window Function',
    '止帶深度': 'Stopband Attenuation',
    'Gauss 窗寬 σ': 'Gaussian Width σ',
    '截止頻率': 'Cutoff Frequency',
    '濾波長度': 'Filter Length',
    '相位性格': 'Phase Response',
    '儲存並套用': 'Save & Apply',
    '頻率響應預覽': 'Frequency Response Preview',
    '綠＝可聽音頻保留區・黃虛線＝濾波器截止點・琥珀＝過渡帶・紅＝升頻鏡像被抑制': 'Green = Passband · Yellow Dashed = Cutoff · Amber = Transition · Red = Suppressed Images',
    '自訂濾波器以純參數儲存，引擎自動做安全驗證與夾限。': 'Custom filters are saved as parameters and automatically validated by the DSP engine.',
    '防止 DSP 等化、升頻插值與濾波產生的幀間峰值（Inter-sample Overs）導致數位削頂破音失真': 'Prevents digital clipping from inter-sample overs during EQ, upsampling, and filtering.',
    '預設動態餘量': 'Default Headroom',
    '聲道延遲': 'Channel Delay',
    '聲道調整': 'Channel Adjustments',
    '重建被切平的峰值': 'Rebuilds flattened peaks',
    '左': 'L',
    '右': 'R',
    '聲道平衡': 'Channel Balance',
    '極性反轉': 'Polarity Invert',
    'ISO 226 等響度': 'ISO 226 Loudness',
    '為什麼需要動態餘量管理？': 'Why use Headroom Management?',
    '在數位升頻 (Upsampling) 或 PEQ 增益處理時，波形重構後的峰值可能會超越 0 dBFS，造成 DAC 解碼晶片內部的運放發生硬性數位削頂。設定 -3.0 dB 至 -4.0 dB 的動態範圍餘量，可徹底避免削頂失真，呈現最純淨的微動態層次。': 'During upsampling or PEQ boost, reconstructed peaks can exceed 0 dBFS and clip inside the DAC. Setting -3.0 dB to -4.0 dB headroom eliminates clipping and preserves micro-dynamics.',
    '模擬兩聲道雙耳互饋音場，消除耳機極端左右分離度所造成的「腦中效應」與聽覺疲勞': 'Simulates speaker crossfeed to reduce in-head localization and headphone listening fatigue.',
    'Crossfeed 演算法預設模式': 'Crossfeed Preset',
    '耳機用': 'For headphones',
    'Chu Moy（中）': 'Chu Moy (Medium)',
    'Bauer（強）': 'Bauer (Strong)',
    'Jan Meier（弱）': 'Jan Meier (Light)',
    '互饋強度 (Level)': 'Crossfeed Level',
    '級': '',
    '載入脈衝響應 WAV 做分割式頻域卷積（房間校正 FIR / 喇叭・耳機校正）': 'Load an impulse response WAV for partitioned frequency-domain convolution (room / speaker / headphone correction).',
    '載入 IR 檔案…': 'Load IR File…',
    'DSD 來源自動經 88.2k 降頻路徑套用卷積 ・ 引擎 DSD 模式下 DSF 直通優先（不套卷積） ・ 設定即時套用到播放中的曲目': 'DSD sources decimate to 88.2 kHz for convolution · Native DSF bypasses convolution in DSD mode · Changes apply live',
    '在此綁定您的 KKBOX 會員帳號。rooPlayer 透過 KKBOX Open API 與音訊串流伺服器為您同步官方排行榜、精選推薦與百萬曲庫作品。': 'Connect your KKBOX account to sync official charts, curated playlists, and catalog search via the KKBOX Open API.',
    '：依據 KKBOX 官方開放平台 (Open API) 與唱片版權協議規範，所有第三方播放器透過 HTTP 串流協定獲取之官方直鏈皆為 30 秒高品質發燒試聽帶。': ': Per KKBOX Open API licensing, third-party HTTP streams provide 30-second high-quality previews.',
    '：KKBOX 完整全曲與 24-bit Hi-Res 母帶串流受': ': Full tracks and 24-bit Hi-Res masters on KKBOX are protected by',
    '加密保護，僅授權於 KKBOX 官方專用 App 或授權瀏覽器內部解密播放。': 'encryption and can only be decrypted in official KKBOX apps or authorized browsers.',
    '• 系統已為您實作原生控制器完全相容（播放/暫停、進度條拖曳、清單循環、DLNA 串流），隨選隨播！': '• Full native transport controls (play/pause, seek, repeat) are ready to use.',
    '🚪 登出此帳號': '🚪 Sign Out',
    '開啟 TIDAL 官方登入': 'Open TIDAL Sign-In',
    '等待授權完成...': 'Waiting for authorization...',
    '立即同步授權': 'Sync Authorization',
    '手動輸入 Token': 'Enter Token Manually',
    'TIDAL 已連線': 'TIDAL Connected',
    '地區: TW': 'Region: TW',
    '繁中': 'ZH',
    '儲存清單': 'Save Playlist',
    '停止串流': 'Stop Stream',
    '停止擷取': 'Stop Capture',
    '診斷': 'Diagnostics',
    '掃描日誌': 'Scan Log',
    '複製': 'Copy',
    '訊號路徑: 高音質': 'Signal Path: High Quality',
    '訊號路徑: 加強': 'Signal Path: Enhanced',
    '訊號路徑: 無損 DSD (Bit-Perfect)': 'Signal Path: Lossless DSD (Bit-Perfect)',
    '訊號路徑: 位元完美 (Bit-Perfect)': 'Signal Path: Bit-Perfect',
    '來源': 'Source',
    '64-bit 浮點電平調整': '64-bit Float Level Adjustment',
    '升頻處理': 'Upsampling',
    'DSP 音訊處理': 'DSP Processing',
    '64-bit 浮點即時超取樣升頻': '64-bit Float Real-Time Upsampling',
    '64-bit 浮點降採樣 (Decimation Filter) ➔ 24-bit 88.2kHz': '64-bit Float Decimation Filter ➔ 24-bit / 88.2 kHz',
    '作業系統混音器(OS Mixer)': 'OS Mixer',
    'Line Out 100% 輸出鎖定': 'Line Out 100% Output Lock',
    'WASAPI 獨佔輸出': 'WASAPI Exclusive Output',
    '卷積 IR': 'Convolution IR',
    '編輯專輯': 'Edit Album',
    '線上比對': 'Online Match',
    '聲音辨識': 'Sound Recognition',
    '開始辨識': 'Start',
    '繼續辨識': 'Continue',
    '辨識完成': 'Finished',
    '連結 AcoustID': 'Connect AcoustID',
    '等待核准': 'Waiting for approval',
    '更換封面': 'Replace artwork',
    '封面相同': 'Same artwork',
    '不變更專輯': 'Keep album',
    '各曲分別選擇': 'Choose per track',
    '整個資料夾的專輯': 'Album of the whole folder',
    '帶入整張': 'Use Whole Album',
    '連同製作人員、廠牌等資料帶入整張專輯': 'Fill in the whole album, including credits and label',
    '在這台電腦計算聲音指紋，只把指紋與歌曲長度送到 AcoustID 查詢': 'Fingerprints are calculated on this computer; only the fingerprint and song length are sent to AcoustID',
    '這個版本無法使用聲音辨識': 'Sound recognition is not available in this version',
    'AcoustID 需要連結帳號才能查詢': 'AcoustID requires a connected account',
    'AcoustID 忙碌中，請稍後再試': 'AcoustID is busy, please try again later',
    '無法連線到 AcoustID': 'Cannot connect to AcoustID',
    'AcoustID 帳號尚未連結': 'The AcoustID account is not connected',
    '查無資料': 'Not found',
    '無法讀取檔案': 'Cannot read file',
    '忙碌中': 'Busy',
    '套用': 'Apply',
    '製作人員': 'Credits',
    '碟片': 'Disc',
    '曲序': 'No.',
    '曲名': 'Title',
    '演出者': 'Artist',
    '長度': 'Length',
    '線上曲目': 'Online Track',
    '不對應': 'No match',
    '樂手': 'Musician',
    '工程': 'Engineering',
    '身分': 'Role',
    '姓名': 'Name',
    '樂器或說明': 'Instrument or note',
    '整張專輯': 'Whole album',
    '新增人員': 'Add Person',
    '移除': 'Remove',
    '還原': 'Undo',
    '封面': 'Artwork',
    '唱片廠牌': 'Label',
    '目錄編號': 'Catalog No.',
    '條碼': 'Barcode',
    '圖片網址': 'Image URL',
    '拖曳圖片至此，或按 Ctrl+V 貼上': 'Drop an image here or press Ctrl+V',
    '專輯封面預覽': 'Album artwork preview',
    '同步更新各曲目演出者': 'Also update track artists',
    '專輯、藝術家、條碼、MusicBrainz 或 Discogs 網址': 'Album, artist, barcode, or MusicBrainz or Discogs address',
    '未設定 Token': 'No token set',
    'Token 無效': 'Token not accepted',
    '僅更新本機資料庫，不修改音訊檔案': 'Updates the local database only; audio files are not changed',
    '相符': 'Match',
    '可能相符': 'Possible match',
    '差異較大': 'Weak match',
    '帶入': 'Use',
    '已帶入': 'In use',
    '讀取中': 'Loading',
    '搜尋中': 'Searching',
    '無法連線': 'Cannot connect',
    '忙碌中，請稍後再試': 'Busy, please try again later',
    '找不到相符的專輯': 'No matching album found',
    '將變更': 'Will change',
    '捨棄變更': 'Discard Changes',
    '捨棄': 'Discard',
    '繼續編輯': 'Keep Editing',
    '尚未儲存的變更將會捨棄。': 'Your unsaved changes will be lost.',
    '選擇圖片': 'Choose Image',
    '貼上圖片': 'Paste Image',
    '清除封面': 'Clear Artwork',
    '還原封面': 'Restore Artwork',
    '再按一次換下一張': 'Press again for the next one',
    '套用網址': 'Apply URL',
    '專輯藝術家': 'Album Artist',
    '發行年份': 'Release Year',
    '曲風': 'Genre',
    '儲存變更': 'Save Changes',
    '確認操作': 'Confirm Action',
    '提示訊息': 'Notice',
    '介面語言 / Interface language': 'Interface Language',
    // HTML attributes & tooltips
    '選擇介面語言 Language': 'Interface Language',
    '進階設定': 'Advanced Settings',
    '釘選左選單（縮小視窗時不自動收折）': 'Pin sidebar (keep open when window is narrow)',
    '取消釘選（縮小視窗時自動收折）': 'Unpin sidebar (auto-collapse when narrow)',
    '釘選左選單': 'Pin Sidebar',
    '正在向 TIDAL 查詢': 'Querying TIDAL',
    '正在向 TIDAL 查詢中...': 'Querying TIDAL...',
    'TIDAL 未連線（未登入）': 'TIDAL Disconnected (Not signed in)',
    '未連線': 'Disconnected',
    'KKBOX 已連線': 'KKBOX Connected',
    'KKBOX 未連線（目前離線）': 'KKBOX Disconnected (Offline)',
    '開啟選單': 'Open Menu',
    '收合選單': 'Collapse Menu',
    '清空播放紀錄': 'Clear Play History',
    '最愛': 'Favorite',
    '播放次數': 'Play Count',
    '播放清單排序方式': 'Sort Playlists',
    '播放清單曲目': 'Playlist Tracks',
    '小尺寸封面 (預設)': 'Small covers (Default)',
    '中尺寸封面': 'Medium covers',
    '專輯評分': 'Album Rating',
    '播放專輯': 'Play Album',
    '專輯內容分頁': 'Album Tabs',
    '依製作與詞曲角色篩選相關專輯': 'Filter related albums by credit role',
    '小尺寸頭像 (預設)': 'Small avatars (Default)',
    '中尺寸頭像': 'Medium avatars',
    '播放該歌手所有歌曲': 'Play all tracks by this artist',
    '藝術家作品分類': 'Artist Discography Tabs',
    '依參與角色篩選作品': 'Filter works by credit role',
    '音樂類型排序': 'Sort Genres',
    '更多播放選項': 'More playback options',
    '瀏覽全部專輯': 'Browse all albums',
    '展開或收合介紹': 'Expand or collapse description',
    '上一頁': 'Previous Page',
    '下一頁': 'Next Page',
    '完整匯出所有音樂資料、資料夾設定、我的最愛收藏、自訂播放清單與播放紀錄為標準 JSON 備份檔': 'Export library metadata, folders, favorites, playlists, and play history as a JSON backup',
    '例如: 192.168.1.100 或 NAS-SERVER': 'e.g. 192.168.1.100 or NAS-SERVER',
    '例如: music 或 Audio': 'e.g. music or Audio',
    '例如: FLAC 或 Hi-Res (選填)': 'e.g. FLAC or Hi-Res (Optional)',
    '使用者名稱 (選填)': 'Username (Optional)',
    '最愛專輯排序方式': 'Sort Favorite Albums',
    '最愛歌曲排序方式': 'Sort Favorite Tracks',
    '最愛藝術家排序方式': 'Sort Favorite Artists',
    '搜尋 KKBOX 歌曲、藝術家、專輯...': 'Search KKBOX tracks, artists, albums...',
    '登出並清除已記住的 KKBOX 帳號': 'Sign out and clear saved KKBOX account',
    '探索 KKBOX 官方精選推薦歌單': 'Explore official KKBOX playlists',
    '直接開啟 TIDAL 官方登入視窗': 'Open official TIDAL sign-in window',
    '探索 TIDAL 官方推薦與發燒母帶': 'Explore TIDAL curated Hi-Res releases',
    '貼上 Personal Access Token': 'Paste Personal Access Token',
    '音訊輸入裝置': 'Audio Input Device',
    '重新整理音訊輸入裝置': 'Refresh Audio Input Devices',
    '重新搜尋裝置': 'Rescan Devices',
    '返回上一頁': 'Go Back',
    '拖曳排序': 'Drag to reorder',
    '固定升頻至 705.6 kHz (16x)': 'Fixed upsampling to 705.6 kHz (16x)',
    '固定升頻至 768 kHz (16x)': 'Fixed upsampling to 768 kHz (16x)',
    '高斯精粹・線性': 'Roo-Gauss Lin',
    '高斯精粹・中間': 'Roo-Gauss Mid',
    '高斯精粹・最小': 'Roo-Gauss Min',
    '高斯短階・中間': 'Roo-Gauss Short',
    '柔順緩降・線性': 'Gauss-Smooth Lin',
    '柔順緩降・最小': 'Gauss-Smooth Min',
    '深度切趾・長階': 'Kaiser-Apod FFT',
    '百萬階・磚牆': 'Kaiser-1M FFT',
    '5 階標準': 'SDM-5',
    '7 階標準': 'SDM-7',
    '5 階超淨補償': 'EC-5 Ultra',
    '7 階超淨補償': 'EC-7 Ultra',
    '7 階雙級管線': 'MASH-7',
    '7 階級聯': 'CASCADE-7',
    '高斯': 'Gauss',
    '三角分佈': 'TPDF',
    '高通三角分佈': 'HP-TPDF',
    '基礎噪聲整形': 'NS-Basic',
    '15 階極致整形': 'NS-15',
    'SDM-5：5 階 Σ-Δ 標準調變（CRFB 雙重諧振零點，發燒高動態、噪聲外推至 100kHz）': 'SDM-5: 5th-order Σ-Δ modulator (CRFB dual-resonator, high dynamic range, noise pushed above 100 kHz)',
    'SDM-7：7 階 Σ-Δ 標準調變（CLANS 三重諧振零點，極致微動態解析與寬廣音場）': 'SDM-7: 7th-order Σ-Δ modulator (CLANS triple-resonator, high micro-detail and wide soundstage)',
    'EC-5 Ultra：5 階超淨補償調變（高 H∞=1.86 + AVX2 M=4 / L=32 Trellis，DSD64 ~ DSD256 訊噪比比 SDM-5 高約 18 dB）': 'EC-5 Ultra: 5th-order modulator (H∞=1.86 + AVX2 M=4 / L=32 Trellis, about 18 dB more SNR than SDM-5 at DSD64 to DSD256)',
    'EC-7 Ultra：7 階超淨補償調變（高 H∞=1.85 + AVX2 M=4 / L=32 Trellis，DSD64 與 DSD128 訊噪比比 SDM-7 高約 25 dB）': 'EC-7 Ultra: 7th-order modulator (H∞=1.85 + AVX2 M=4 / L=32 Trellis, about 25 dB more SNR than SDM-7 at DSD64 and DSD128)',
    'MASH-7：7+7 雙級管線調變（Stage 1 CIFF-7 + 63-tap 高斯 FIR 誤差回授 + Stage 2 H∞=1.85 TerminalCost M=4/L=32 Trellis，-3 dBFS 零壓縮）': 'MASH-7: 7+7 two-stage pipelined modulator (Stage 1 CIFF-7 + 63-tap Gaussian FIR error feedback + Stage 2 H∞=1.85 TerminalCost M=4 / L=32 Trellis, clip-free at -3 dBFS)',
    'CASCADE-7：7 階級聯漏積分器調變（7 級遞減增益級聯 + 第3→2級弱洩漏穩定 + 自適應 XOR-shift Dither，零 Trellis 延遲與極低 CPU 負載）': 'CASCADE-7: 7th-order cascaded leaky-integrator ΔΣ modulator (7 decreasing-gain stages + stage 3→2 weak leak + adaptive XOR-shift dither, zero trellis latency & ultra-low CPU)',
    'TPDF：標準三角形機率密度抖動（錄音室標準，絕對線性）': 'TPDF: Standard triangular PDF dither (studio reference, strictly linear)',
    'HP-TPDF：高通塑形三角抖動（降低人耳敏感區底噪 4.1 dB）': 'HP-TPDF: High-pass shaped triangular dither (4.1 dB lower 1–4 kHz noise floor)',
    'NS-15：取樣率自適應 15 階高階心理聲學噪聲整形（Terhardt / ISO-226）＋超聲保護階梯': 'NS-15: Sample-rate adaptive 15-tap Terhardt / ISO-226 psychoacoustic noise shaping with ultrasonic guard',
    'Off：不加抖動，直接捨入': 'Off: Rounds without dither',
    '原生 DSF 串流（DLNA 原生支援 DSD64～DSD512）': 'Native DSF streaming (DLNA native DSD64–DSD512)',
    '目前為本機輸出（System Output），播放時將自動以 2x PCM（最高 96kHz）升頻並保留所選濾波器；原生 DSD 升頻於 DLNA 設備生效。': 'System Output active: automatically upsamples to 2x PCM (up to 96 kHz) with your selected filter; native DSD upsampling applies to DLNA devices.',
    'DoP v1.1 封裝於 176.4kHz / 24-bit 無損 PCM（適用僅支援 DoP 之 DAC）': 'DoP v1.1 packed in 176.4 kHz / 24-bit lossless PCM (for DoP-only DACs)',
    'DoP v1.1 封裝於 176.4kHz / 24-bit 無損 PCM（適用僅支援 DoP 之 DAC 與 WASAPI 獨佔模式）': 'DoP v1.1 packed in 176.4 kHz / 24-bit lossless PCM (for DoP-only DACs and WASAPI Exclusive)',
    '48k/96k/192k 啟用原生整數倍 48k 家族 DSD (3.072–24.576 MHz，需 DAC 支援)': 'Enable native 48k-family DSD (3.072–24.576 MHz) for 48k/96k/192k sources (requires DAC support)',
    '滿刻度不壓縮 -4.0 dBTP 餘裕': 'No compression at full scale, -4.0 dBTP headroom',
    'SACD 標準 -3.0 dBTP 餘裕': 'SACD standard -3.0 dBTP headroom',
    '寬鬆 -6.0 dBTP 餘裕': 'Conservative -6.0 dBTP headroom',
    'SACD 標準 -3.0 dBTP 餘裕（滿刻度不壓縮）': 'SACD standard -3.0 dBTP headroom (clip-free at full scale)',
    '保守 -4.0 dBTP 餘裕': 'Conservative -4.0 dBTP headroom',
    '自迴歸模型平頂削波重建': 'Autoregressive flat-top de-clipping reconstruction',
    'TPDF：標準三角形機率密度抖動 (錄音室標準，絕對線性)': 'TPDF: Standard triangular PDF dither (studio reference, strictly linear)',
    'HP-TPDF：高頻加權三角形抖動 (降低人耳敏感區底噪 4.1 dB)': 'HP-TPDF: High-pass triangular dither (4.1 dB lower 1–4 kHz noise floor)',
    'Noise-Shaped (LNS15)：取樣率自適應 15 階 Terhardt / ISO-226 心理聲學噪聲整形 + 超聲保護階梯': 'Noise-Shaped (LNS15): Sample-rate adaptive 15-tap Terhardt / ISO-226 psychoacoustic noise shaping with ultrasonic guard',
    '關閉抖動 (直通截斷)': 'Disable dither (direct truncation)',
    '自動依輸出裝置與串流協定決定原生位元深度': 'Automatically match native bit depth of output device and transport',
    '以 16-bit 輸出，抖動依「量化抖動」的設定（適用 16-bit R2R DAC）': '16-bit output, dithered as set under Dithering (for 16-bit R2R DACs)',
    '以 18-bit 輸出，抖動依「量化抖動」的設定（適用 18-bit R2R DAC）': '18-bit output, dithered as set under Dithering (for 18-bit R2R DACs)',
    '以 20-bit 輸出，抖動依「量化抖動」的設定（適用 20-bit R2R DAC）': '20-bit output, dithered as set under Dithering (for 20-bit R2R DACs)',
    '最多以 24-bit 輸出': 'Output with at most 24 bits',
    '不減少位元數，與「自動」相同': 'No reduction, same as Auto',
    '窗函數決定「過渡帶寬度」與「鏡像抑制深度」的取捨': 'Window function trades off transition width vs. image rejection depth',
    '不可超過 1.00 × 源 Nyquist，避免升頻鏡像混疊洩漏': 'Must not exceed 1.00 × source Nyquist to avoid aliasing',
    '每相輸入取樣階數，不同升頻倍數下維持一致過渡帶寬度': 'Input taps per phase — keeps transition width consistent across ratios',
    'User ID（選填）': 'User ID (Optional)',
    '歌詞字級與翻譯調整': 'Lyrics font size and translation controls',
    '縮小歌詞字級': 'Decrease lyrics font size',
    '點擊重設為預設字級': 'Reset lyrics font size',
    '放大歌詞字級': 'Increase lyrics font size',
    '翻譯歌詞為繁體中文（雙語對照）': 'Translate lyrics to Traditional Chinese (bilingual)',
    '播放畫面顯示模式': 'Now Playing Display Mode',
    '目前播放區域': 'Active Playback Zone',
    '加入最愛': 'Add to Favorites',
    'AirPlay 接收中（點擊中斷連線）': 'AirPlay receiving (click to disconnect)',
    '中斷 AirPlay 連線': 'Disconnect AirPlay',
    'DLNA 接收中（點擊中斷連線）': 'DLNA receiving (click to disconnect)',
    '中斷 DLNA 連線': 'Disconnect DLNA',
    '外部音訊擷取中（點擊停止）': 'Audio capture active (click to stop)',
    '停止外部音訊擷取': 'Stop Audio Capture',
    '查看音訊路徑 (Signal Path)': 'View Signal Path',
    '音量控制與輸出設定': 'Volume & Output Settings',
    '播放清單隊列': 'Play Queue',
    '休眠計時器': 'Sleep Timer',
    '訊號路徑與 DSP 設定': 'Signal Path & DSP Settings',
    '區域傳輸與同步': 'Zone Transfer & Sync',
    'WASAPI 獨佔模式：繞過 Windows 混音器直接輸出': 'WASAPI Exclusive: Bypass Windows mixer for direct output',
    '降低音量': 'Volume Down',
    '提高音量': 'Volume Up',
    '輸入 IP / Port / XML (例: 192.168.1.100)': 'Enter IP / Port / XML (e.g. 192.168.1.100)',
    '檢視區網 DLNA/UPnP 探索診斷日誌': 'View LAN DLNA/UPnP discovery diagnostic log',
    '複製診斷日誌': 'Copy Diagnostic Log',
    '暫停目前播放': 'Pause Playback',
    '重新搜尋區網音響設備': 'Rescan LAN Audio Devices',
    '手動輸入 IP 連線': 'Connect Manually by IP',
    '開啟 DSP 取樣率轉換設定': 'Open DSP Sample Rate Conversion',
    '圖片網址 (https://...)': 'Image URL (https://...)',
    // Audio Capture / Process Loopback & Settings dynamic labels
    '找不到可用的音訊輸入裝置': 'No audio input devices found',
    '應用程式音訊擷取 (Process Loopback)': 'Application Audio Capture (Process Loopback)',
    '音訊輸入裝置 (VB-Cable / Line-In)': 'Audio Input Devices (VB-Cable / Line-In)',
    '系統輸出內錄 (WASAPI Loopback)': 'System Output Loopback (WASAPI Loopback)',
    '控制台': 'Control Panel',
    '音樂將會透過預設音訊裝置播放': 'Audio will play through the default system device',
    'Windows ASIO 原生驅動': 'Windows Native ASIO Driver',
    'Windows ASIO 原生硬體通道直出': 'Windows Native ASIO Hardware Direct Output',
    '尚未搜尋到區網串流裝置，請點擊右上角重新搜尋圖示。': 'No network streaming devices found. Click the refresh icon above to rescan.',
    '前往下載': 'Download',
    '前往開啟': 'Open',
    '請先登入本機 Tailscale 帳號': 'Please sign in to Tailscale on this device first',
    '已驗證': 'Verified',
    '已設定 Personal Access Token': 'Personal Access Token configured',
    '目前尚未載入裝置 SVG 圖庫。': 'Device SVG icon library not loaded.',
    '尚未選擇曲目': 'No track selected',
    '向下還原': 'Restore Down',
    '播放歌單': 'Play Playlist',
    '立即播放': 'Play Now',
    '檢視 TIDAL 帳號連線資訊與設定': 'View TIDAL account status & settings',
    '翻譯中...': 'Translating...',
    '翻譯服務暫時忙碌，請稍後再試': 'Translation service is busy, please try again later',
    '從最愛歌曲移除': 'Remove from Favorite Tracks',
    '加入最愛歌曲': 'Add to Favorite Tracks',
    '取消最愛專輯': 'Remove from Favorite Albums',
    '已在最愛專輯': 'In Favorite Albums',
    '取消最愛歌曲': 'Remove from Favorite Tracks',
    '取消最愛藝術家': 'Remove from Favorite Artists',
    '已在最愛藝術家': 'In Favorite Artists',
    '剛才': 'Just now',
    '收合': 'Collapse',
    '新增': 'Added',
    '精選推薦作品': 'Featured Release',
    '精選藝術家': 'Featured Artist',
    '尚無專輯': 'No Albums',
    '請匯入音樂庫': 'Please import your library',
    '未命名作品': 'Untitled',
    '音樂': 'Music',
    '探索音樂庫': 'Explore Library',
    '尚無可推薦作品': 'No recommendations yet',
    '尚無藝術家': 'No Artists',
    '音樂庫尚無可播放曲目': 'No playable tracks in library',
    '查看藝術家介紹': 'View artist profile',
    '前往藝術家頁面': 'Go to artist page',
    '前往專輯頁面': 'Go to album page',
    '拖曳調整此欄位寬度（連按兩下重設預設值）': 'Drag to resize column (double-click to reset)',
    'TIDAL / TiVo 專業樂評': 'TIDAL / TiVo Editorial Review',
    '線上專輯資料庫': 'Online Album Database',
    '維基百科專輯資料庫': 'Wikipedia Album Database',
    '單聲道 (Mono)': 'Mono',
    '雙聲道立體聲 (Stereo)': 'Stereo',
    '0 秒': '0 s',
    '播放整張 TIDAL 專輯': 'Play entire TIDAL album',
    '尚無詳細詞曲與製作人員資料。': 'No detailed credits available.',
    '資料來源：TIDAL Credits 資料庫': 'Source: TIDAL Credits',
    '資料來源：本機檔案內嵌標籤': 'Source: Local file tags',
    '正在比對本機標籤 / 線上資料庫...': 'Matching local tags and online databases...',
    '改由中文維基百科曲目表補齊詞曲與編曲中...': 'Enriching credits from Wikipedia...',
    '改由單曲資料庫逐首補齊詞曲與編曲中...': 'Enriching track credits...',
    '改由 MusicBrainz 資料庫補齊中...': 'Enriching credits from MusicBrainz...',
    '此專輯為合輯或尚未標註單一演出者，無其他個人作品可顯示。': 'Compilation or untagged artist — no solo discography to display.',
    '相似曲風': 'Similar Genre',
    '已在曲庫（點擊從曲庫移除）': 'In Library (click to remove)',
    '已在曲庫': 'In Library',
    '匯入 TIDAL 最愛專輯': 'Import TIDAL Favorite Albums',
    '全部匯入': 'Import All',
    '未知錯誤': 'Unknown error',
    'TIDAL 服務模組未初始化': 'TIDAL service not initialized',
    '未取得有效音訊串流': 'No valid audio stream returned',
    '音訊測試曲目': 'Audio Test Track',
    '啟用此頻段': 'Enable this band',
    '頻段類型': 'Band Type',
    '頻率 (20 Hz - 20 kHz)': 'Frequency (20 Hz – 20 kHz)',
    '增益 (-12 ~ +12 dB)': 'Gain (-12 to +12 dB)',
    'Q 值（頻寬；越大越窄）': 'Q Factor (higher = narrower)',
    '儲存名稱 (Enter)': 'Save name (Enter)',
    '取消 (Esc)': 'Cancel (Esc)',
    '確定刪除': 'Confirm Delete',
    '保留': 'Keep',
    '刪除設定': 'Delete Preset',
    '將目前 PEQ 設定儲存到此空格': 'Save current PEQ preset to this slot',
    '高': 'High',
    '隨機播放：已開啟 (點擊關閉)': 'Shuffle: On (click to turn off)',
    '隨機播放：已關閉 (點擊開啟)': 'Shuffle: Off (click to turn on)',
    '循環模式：關閉 (點擊切換為全部循環)': 'Repeat: Off (click for repeat all)',
    '循環模式：清單循環 (點擊切換為單曲循環)': 'Repeat: All (click for repeat one)',
    '循環模式：單曲循環 (點擊關閉循環)': 'Repeat: One (click to turn off)',
    '休眠計時器（點擊設定）': 'Sleep Timer (click to set)',
    '未知曲目': 'Unknown Track',
    '依序播放這個清單': 'Play playlist in order',
    '開啟並編輯這個清單': 'Open & edit playlist',
    '刪除這個清單': 'Delete playlist',
    '刪除播放清單': 'Delete Playlist',
    '上移': 'Move Up',
    '下移': 'Move Down',
    '從清單移除這首': 'Remove track from playlist',
    '匯入的清單': 'Imported Playlist',
    '在 KKBOX 搜尋': 'Search on KKBOX',
    '在 TIDAL 搜尋': 'Search on TIDAL',
    '在 QOBUZ 搜尋': 'Search on QOBUZ',
    '在 SPOTIFY 搜尋': 'Search on SPOTIFY',
    '正在搜尋區域網路中...': 'Scanning local network...',
    'SAMBA 伺服器': 'SAMBA Server',
    '移除音樂資料夾': 'Remove Music Folder',
    '移除此常用 IP 紀錄': 'Remove saved IP',
    '此區域上一首': 'Previous track in this zone',
    '此區域下一首': 'Next track in this zone',
    ' · 未載入 raop_airport.key': ' · raop_airport.key not loaded',
    '由 rooPlayer 原生控制器立即播放此曲': 'Play track immediately in rooPlayer',
    '僅帶入封面': 'Apply Artwork Only',
    '複製封面網址': 'Copy Artwork URL',
    '正在搜尋 iTunes / MusicBrainz...': 'Searching iTunes / MusicBrainz...',
    '個人評分 • 再點一次目前星等可清除': 'Personal rating • click current star again to clear',
    '再點一次清除個人評分': 'Click again to clear rating',
    '尚無紀錄，匯入音樂後將在此自動列出': 'No activity yet — import music to populate this section',
    '匯入本機音樂或連線 TIDAL 後，系統將自動為您發掘曲庫中較少聆聽的歌手、專輯與音樂類型。': 'Import local music or connect TIDAL to discover underplayed artists, albums, and genres.',
    '匯入並聆聽音樂後，系統將於每日自動為您從最常聽的歌手建立 3 組精選合輯': 'Import and listen to music to generate 3 daily mixes from your favorite artists.',
    '匯入音樂或聆聽曲目後，系統將每三天自動更新專屬播放清單': 'Import or play music to get playlists that refresh every 3 days.',
    '尚無播放紀錄，聆聽音樂後將自動顯示您最近聆聽的藝術家': 'No play history yet — recently played artists will appear here.',
    '匯入並聆聽音樂後，系統將依您的偏好推薦相關藝術家與作品': 'Import and listen to music to get personalized artist recommendations.',
    '尚未加入任何本機音樂資料夾，請點擊上方按鈕選取。': 'No local music folders added yet. Click above to add one.',
    '正在停止掃描...': 'Stopping scan...',
    '正在掃描本機檔案標籤...': 'Scanning local file tags...',
    '正在掃描 TIDAL 專輯資料...': 'Scanning TIDAL album metadata...',
    '正在檢查待補齊專輯...': 'Checking albums pending enrichment...',
    '透過 AirPlay 串流': 'Via AirPlay',
    '透過 DLNA / UPnP 串流': 'Via DLNA / UPnP',
    '透過 Squeezelite 串流': 'Via Squeezelite',
    '透過 Roo Bridge 串流': 'Via Roo Bridge',
    '透過 HQPlayer 串流': 'Via HQPlayer',
    '瀏覽': 'Browse',
  };

  // ---------------- 已知含動態内容的字串（regex → 英文，$1… 取自原文） ----------------
  const EN_MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  const SIMILAR_REASONS = [
    [/^同藝術家\s*(.*)$/, 'Same artist $1'],
    [/^收錄 (\d+) 首相同曲目$/, '$1 tracks in common'],
    [/^同為 Hi-Res 高解析版本$/, 'Both Hi-Res'],
    [/^同為 (\d+) 年發行$/, 'Both released in $1'],
    [/^相近年代 (\d+)$/, 'Similar era $1'],
    [/^同曲風 (.+)$/, 'Same genre $1'],
    [/^(.+) 相近曲風 (.+)$/, '$1 is close to $2'],
    [/^同一位製作人 (.+)$/, 'Same producer $1'],
    [/^同一位作曲家 (.+)$/, 'Same composer $1'],
    [/^同一位編曲 (.+)$/, 'Same arranger $1'],
    [/^同一位作詞人 (.+)$/, 'Same lyricist $1'],
    [/^同一位錄音師 (.+)$/, 'Same engineer $1'],
    [/^共同演出 (.+)$/, 'Both feature $1'],
    [/^共同演奏 (.+)$/, 'Both played by $1'],
    [/^同廠牌同時期 (.+)$/, 'Same label and era: $1'],
    [/^同廠牌 (.+)$/, 'Same label: $1'],
  ];
  const SIMILAR_REASON_START = /^(?:同藝術家|收錄 \d+ 首相同|同為|相近年代|同曲風|同一位|共同演|同廠牌)/;
  const translateReasons = (text) => text.split('・').map((part) => {
    const rule = SIMILAR_REASONS.find(([re]) => re.test(part));
    return rule ? part.replace(rule[0], rule[1]) : part;
  }).join(' · ');
  const NET_TOPICS = {
    '專輯辨識': 'album identification', '音樂類型': 'genres', '製作人員': 'credits', '專輯歌手': 'album artists',
    '專輯評分': 'album ratings', '介紹': 'introductions', '歌手照片': 'artist pictures', '歌詞': 'lyrics', '其他資料': 'other data',
  };
  const translateNetTopics = (text) => text.split('、').map((part) => {
    const [, name, left] = /^(.+?)(?:（剩餘 (\d+) 張）)?$/.exec(part);
    return (NET_TOPICS[name] || name) + (left ? ' (' + left + ' left)' : '');
  }).join(', ');
  const I18N_PATTERNS = [
    [/^正在上網查詢：(.+)$/, (m, topics) => 'Looking up online: ' + translateNetTopics(topics)],
    [/^已辨識 (\d+) 張・找不到 (\d+) 張(?:・剩餘 (\d+) 張)?(・資料庫忙碌中)?$/, (m, a, b, c, w) => a + ' matched · ' + b + ' not found' + (c ? ' · ' + c + ' left' : '') + (w ? ' · database busy' : '')],
    [/^待確認 (\d+) 張$/, '$1 to confirm'],
    [/^共 (\d+) 張關聯專輯$/, '$1 related albums'],
    [/^還有 (\d+) 個原因$/, '$1 more reasons'],
    [/^還有 (\d+) 首$/, '$1 more'],
    [/^共 (\d+) 位有關聯$/, '$1 related people'],
    [/^經由 (\d+) 位$/, 'through $1'],
    [/^(.+?) ?錄過 ?(.+?) ?寫的歌$/, '$1 recorded songs by $2'],
    [/^(.+?) ?參與 ?(.+?) ?的錄音$/, '$1 played on recordings by $2'],
    [/^(.+?) ?為 ?(.+?) ?(製作和編曲|製作|編曲)$/, (m, a, b, what) =>
      a + ({ 製作: ' produced ', 編曲: ' arranged ' }[what] || ' produced and arranged ') + b],
    [/^相符 (\d+)%$/, '$1% match'],
    [/^(.+) • 強度 (\d+)$/, (m, name, n) => (translateString(name) || name) + ' • Level ' + n],
    [/^共 (\d+) 張(?:・曲庫有 (\d+) 張)?$/, (m, n, own) => n + ' releases' + (own ? ' · ' + own + ' in library' : '')],
    [/^曲庫 (\d+) 張$/, '$1 in library'],
    [/^繼續載入（(\d+) \/ (\d+)）$/, 'Load more ($1 / $2)'],
    [/^(專輯|現場|合輯|其他) (\d+)$/, (m, kind, n) => ({ 專輯: 'Albums', 現場: 'Live', 合輯: 'Compilations', 其他: 'Other' })[kind] + ' ' + n],
    [new RegExp(SIMILAR_REASON_START.source + '.*$'), translateReasons],
    [/^(.+) • (\d+) 張$/, (m, roles, n) => roles.split('、').map((r) => translateString(r) || r).join(', ') + ' • ' + n + (n === '1' ? ' album' : ' albums')],
    [/^\(共 (\d+) 張專輯\)$/, '($1 albums)'],
    // 由已知片段組成的字串：各片段再查一次字典
    [/^(\d+) 月 (\d+) 日$/, (m, mo, d) => EN_MONTHS[mo - 1] + ' ' + d],
    [/^(\d+) 年 (\d+) 月(新增|播放|發行)$/, (m, y, mo, v) => ({ 新增: 'Added ', 播放: 'Played ', 發行: 'Released ' })[v] + EN_MONTHS[mo - 1] + ' ' + y],
    [/^(\d{4}) 年$/, '$1'],
    [/^(\d+) 首歌曲 • (?:(\d+) 小時 )?(\d+) 分(?: (\d+) 秒)?$/, (m, n, h, mi, s) => n + ' tracks • ' + (h ? h + ' hr ' : '') + mi + ' min' + (s ? ' ' + s + ' sec' : '')],
    [/^(\d+) 張專輯 • (\d+) 首曲目$/, (m, a, t) => a + (a === '1' ? ' album • ' : ' albums • ') + t + (t === '1' ? ' track' : ' tracks')],
    [/^顯示全部 (\d+) 首$/, 'Show all $1 tracks'],
    [/^顯示前 (\d+) 首$/, 'Show first $1 tracks'],
    [/^(.+) • (\d+) 首$/, (m, name, n) => (translateString(name) || name) + ' • ' + n + (n === '1' ? ' track' : ' tracks')],
    [/^精選自(《.+》)$/, (m, list) => 'Featuring ' + list.replace(/[《》]/g, '').replace(/、/g, ', ')],
    [/^(.+) 精選曲風$/, (m, g) => (translateString(g) || g) + ' Mix'],
    [/^(\d{4}) 年 • 延伸專輯 • (.+)$/, (m, y, g) => y + ' • More like this • ' + (translateString(g) || g)],
    [/^同風格推薦 • (.+)$/, (m, g) => 'Similar style • ' + (translateString(g) || g)],
    [/^根據你聆聽過的《(.*?)》，推薦你探索 (.*?) 的《(.*)》（(.+?) • 共 (\d+) 首）。$/, (m, a, artist, b, g, n) => 'Based on “' + a + '”, explore “' + b + '” by ' + artist + ' (' + (translateString(g) || g) + ' • ' + n + ' tracks).'],
    [/^與 (.+) 同屬「(.+)」風格$/, (m, a, g) => 'Shares “' + (translateString(g) || g) + '” genre with ' + a],
    [/^(流行 \/ 搖滾|爵士樂|節奏藍調|國際音樂|古典樂|電子音樂|民謠|[\u4e00-\u9fff]+) • (.*\(.*\))$/, (m, g, rest) => (translateString(g) || g) + ' • ' + rest],
    [/^關聯原因：(.+)｜關聯分 (-?\d+)$/, (m, reasons, score) => 'Reason: ' + reasons.split('、').map((r) => {
      const x = r.match(/^(.+?)\s*（([+-]\d+)）$/);
      if (!x) return r;
      const rule = SIMILAR_REASONS.find(([re]) => re.test(x[1]));
      return (rule ? x[1].replace(rule[0], rule[1]) : x[1]) + ' (' + x[2] + ')';
    }).join(', ') + ' | Score ' + score],
    [/^音訊路徑 \(Signal Path\): (.+)$/, (m, rest) => 'Signal path: ' + (translateString(rest) || rest)],
    [/^在 YouTube 搜尋播放「(.*)」$/, 'Search “$1” on YouTube'],
    [/^曲目 (\S+ dB) · 專輯 (\S+ dB) · 峰值 (\S+)$/, 'Track $1 · Album $2 · Peak $3'],
    [/^本機 (.+)$/, 'Local $1'],
    [/^(.+) ➔ Windows 混音器(.*)$/, (m, a, b) => (translateString(a) || a) + ' ➔ Windows mixer' + b],
    [/^Windows 混音器(.*)$/, 'Windows mixer$1'],
    [/^(?:延遲 L|平衡 [+-]|極性反轉 [LR]).*$/, (m) => m.replace('延遲', 'Delay').replace('平衡', 'Balance').replace('極性反轉', 'Inverted').replace(/、/g, ', ')],
    [/^ASIO 裝置不支援 48k DSD，改用 44\.1 kHz 系列$/, 'The ASIO device does not support 48k DSD, using the 44.1 kHz family'],
    [/^🔄 (.+) 不支援 48k DSD，改以 (.+)（(.+) MHz）播放$/, '🔄 $1 does not support 48k DSD — playing $2 ($3 MHz) instead'],
    [/^ASIO 裝置不支援 (.+)，改以 PCM 輸出$/, 'The ASIO device does not support $1, output as PCM'],
    [/^裝置不支援 (.+)$/, 'The device does not support $1'],
    [/^喇叭 (\(.+\) · .+)$/, 'Speakers $1'],
    [/^WASAPI Exclusive 獨佔模式(.*)$/, 'WASAPI Exclusive$1'],
    [/^WASAPI 獨佔模式：最高 (.+) (\d+)-bit 直出，繞過 Windows 混音器（獨佔期間系統音效暫停、音量鎖定最大）$/, 'WASAPI exclusive: up to $1 $2-bit, bypassing the Windows mixer (system sounds pause and volume locks at maximum)'],
    [/^源 Nyquist ([\d.]+)k$/, 'Source Nyquist $1k'],
    [/^截止 ([\d.]+)k ←拖曳$/, 'Cutoff $1k ←drag'],
    [/^止帶 ↓(\d+)k$/, 'Stop band ↓$1k'],
    [/^音頻帶（原音保留）$/, 'Audible band (kept as-is)'],
    [/^過渡帶$/, 'Transition band'],
    [/^鏡像衰減中$/, 'Images rolling off'],
    [/^鏡像完全抑制（止帶）$/, 'Images fully suppressed (stop band)'],
    [/^共 (\d+) 個播放清單（曲目依儲存的順序播放）$/, '$1 playlists (tracks play in the saved order)'],
    [/^最近播放的 (\d+) 首歌曲 \(依時間由最近到最久排序\)$/, 'Your last $1 tracks (newest first)'],
    [/^已緩衝 ([\d.]+) 秒音訊 \/ 目標 ([\d.]+) 秒 · ([\d.]+) MB · 已等 ([\d.]+) 秒$/, 'Buffered $1 s of audio / target $2 s · $3 MB · waiting $4 s'],
    [/^已等 ([\d.]+) 秒$/, 'waiting $1 s'],
    [/^串流準備中：已緩衝 ([\d.]+) 秒音訊$/, 'Preparing stream: $1 s of audio buffered'],
    [/^高解析度即時升頻：(.+)$/, 'Real-time high-resolution upsampling: $1'],
    [/^參數化等化器：(\d+) 段作用中$/, 'Parametric EQ: $1 bands active'],
    [/^參數化等化器：未啟用$/, 'Parametric EQ: off'],
    [/^分割式頻域卷積：IR 作用中$/, 'Partitioned frequency-domain convolution: IR active'],
    [/^分割式頻域卷積：未載入 IR$/, 'Partitioned frequency-domain convolution: no IR loaded'],
    [/^輸出至 (.+)$/, 'Output to $1'],
    [/^輸出至本機預設音訊裝置$/, 'Output to the local default audio device'],
    [/^自訂濾波器：(.+)$/, 'Custom filter: $1'],
    [/^掃描完成：(.+)$/, 'Scan complete: $1'],
    [/^播放佇列 \((\d+)\)$/, 'Play queue ($1)'],
    [/^播放佇列$/, 'Play queue'],
    [/^播放隊列 \((\d+)\)$/, 'Play queue ($1)'],
    [/^播放隊列$/, 'Play queue'],
    [/^佇列 \((\d+)\)$/, 'Queue ($1)'],
    [/^佇列$/, 'Queue'],
    [/^播放隊列 \($/, 'Play queue ('],
    [/^(\d+) 段$/, '$1 bands'],
    [/^(\d+) 段作用中$/, '$1 bands active'],
    [/^(\d+) 段未作用$/, '$1 bands inactive'],
    [/^(\d+) 個版本$/, '$1 versions'],
    [/^(\d+) 個音樂資料庫中的版本$/, '$1 in your library'],
    [/^(\d+) 個 TIDAL 中的版本$/, '$1 on TIDAL'],
    [/^(\d+) 首曲目$/, '$1 tracks'],
    [/^(\d+) 張推薦$/, '$1 recommended albums'],
    [/^(\d+) 張推薦 \(含 TIDAL\)$/, '$1 recommended (incl. TIDAL)'],
    [/^(\d+) 張作品 \(本機 (\d+)・TIDAL (\d+)\)$/, '$1 works (Local $2 · TIDAL $3)'],
    [/^(\d+) 張作品 \(TIDAL\)$/, '$1 works (TIDAL)'],
    [/^(\d+) 張作品 \(本機\)$/, '$1 works (Local)'],
    [/^(\d+) 張作品$/, '$1 works'],
    [/^(DSD\d+) • (\d+)階$/, '$1 • $2th'],
    [/^(.+) 待命中$/, '$1 Idle'],
    [/^(\d+) 位推薦$/, '$1 recommended artists'],
    [/^(\d+) 首推薦$/, '$1 recommended tracks'],
    [/^已加入 (\d+) 張專輯$/, '$1 albums added'],
    [/^已加入 (\d+) 首曲目$/, '$1 tracks added'],
    [/^(\d+) 首已加入$/, '$1 tracks added'],
    [/^🔊 音量同步 \((\d+)%\)$/, '🔊 Volume Sync ($1%)'],
    [/^支援 UPnP 雙向音量同步 \((\d+)%\)$/, 'Supports UPnP two-way volume sync ($1%)'],
    [/^找到 (\d+) 筆$/, 'Found $1 results'],
    [/^(\d+) 筆相符$/, '$1 matches'],
    [/^(\d+) 筆結果$/, '$1 results'],
    [/^國家\/地區: (\w+) \| 連線就緒$/, 'Country/region: $1 | connection ready'],
    [/^發行年份：(.+)$/, 'Released: $1'],
    [/^曲風：(.+)$/, 'Genre: $1'],
    [/^廠牌：(.+)$/, 'Label: $1'],
    [/^音訊規格：(.+)$/, 'Format: $1'],
    [/^在 (\d+) 分鐘前新增$/, 'Added $1 min ago'],
    [/^在 (\d+) 小時前新增$/, 'Added $1 hr ago'],
    [/^在 (\d+) 天前新增$/, 'Added $1 days ago'],
    [/^在 (\d+) 分鐘前播放$/, 'Played $1 min ago'],
    [/^在 (\d+) 小時前播放$/, 'Played $1 hr ago'],
    [/^在 (\d+) 天前播放$/, 'Played $1 days ago'],
    [/^在 (\d+) 天前發行$/, 'Released $1 days ago'],
    [/^如果你喜歡 (.+)$/, 'If you like $1'],
    [/^📃 (.+)$/u, (m, name) => '📃 ' + (translateString(name) || name)],
    [/^(.+(?:精選|合輯|精選曲風|精選綜合推薦)) \((\d+)\)$/, (m, name, n) => (translateString(name) || name) + ' (' + n + ')'],
    [/^(.+) 與同風格精選$/, '$1 & Similar Mix'],
    [/^(.+) 焦點合輯$/, '$1 Focus Mix'],
    [/^(.+) 延伸精選$/, '$1 Extended Mix'],
    [/^(.+) 精選曲風$/, '$1 Genre Mix'],
    [/^由 rooPlayer 建立 • (\d+) 首$/, 'By rooPlayer • $1 tracks'],
    [/^目前已是最新版本 \((v[\d.]+)\)$/, 'Up to date ($1)'],
    [/^✅ 目前已是最新版本 \((v[\d.]+)\)$/, '✅ Already up to date ($1)'],
    [/^發現新版本 (v[\d.]+)$/, 'New version available: $1'],
    [/^下載中 (\d+)%(.*)$/, 'Downloading $1%$2'],
    [/^資料來源：TIDAL \/ TiVo 專業樂評 \((.+?)\)$/, 'Source: TIDAL / TiVo Review'],
    [/^資料來源：Apple Music 編輯精選簡介 \((.+?)\)$/, 'Source: Apple Music Editorial Notes'],
    [/^資料來源：MusicBrainz 專輯典藏註記 \((.+?)\)$/, 'Source: MusicBrainz Annotation'],
    [/^資料來源：維基百科專輯資料庫 \(MusicBrainz 精準關聯\) \((.+?)\)$/, 'Source: Wikipedia (via MusicBrainz)'],
    [/^資料來源：唱片官方專輯簡介 \((.+?)\)$/, 'Source: Official Album Notes'],
    [/^資料來源：豆瓣音樂專輯簡介 \((.+?)\)$/, 'Source: Douban Music Album Notes'],
    [/^資料來源：百度百科專輯資料庫 \((.+?)\)$/, 'Source: Baidu Baike Album Database'],
    [/^資料來源：TheAudioDB 專輯資料庫 \((.+?)\)$/, 'Source: TheAudioDB Album Database'],
    [/^資料來源：維基百科專輯資料庫 \((.+?)\)$/, 'Source: Wikipedia Album Database'],
    [/^資料來源：線上專輯資料庫 \((.+?)\)$/, 'Source: Online Album Database'],
    [/^線上發行資料庫 \+ 本機母帶資訊 \(繁體中文\)$/, 'Online Release Metadata + Local Master Specs'],
    [/^本機母帶元資料摘要 \(繁體中文\)$/, 'Local Master Metadata Summary'],
    [/^🔄 瀏覽器不支援此格式，已自動改由引擎轉為 (.+) 24-bit PCM 播放$/, '🔄 Format unsupported natively — auto-converted via engine to $1 24-bit PCM'],
    [/^🔄 (.+) 不支援原輸出格式，已自動降轉為 (.+) 24-bit PCM 串流$/, '🔄 $1 rejected original format — auto-downgraded to $2 24-bit PCM'],
    [/^(.+) • (\d+) 首$/, '$1 • $2 tracks'],
    [/^同風格推薦 • (.+)$/, 'Similar Style • $1'],
    [/^延伸專輯 • (.+)$/, 'More from Artist • $1'],
    [/^探索曲庫 • (.+)$/, 'Library Discovery • $1'],
    [/^相似單曲 • (.+)$/, 'Similar Track • $1'],
    [/^同歌手遺珠 • (.+)$/, 'Artist Deep Cut • $1'],
    [/^探索單曲 • (.+)$/, 'Track Discovery • $1'],
    [/^(\d{4}) 年 • (.+)$/, '$1 • $2'],
    [/^根據你聆聽過的《(.+?)》，推薦你探索 (.+?) 的《(.+?)》（(.+?) • 共 (\d+) 首）。$/, 'Based on “$1”, explore “$3” by $2 ($4 • $5 tracks).'],
    [/^因為你聽過〈(.+?)〉，推薦聆聽 (.+?) 收錄於《(.+?)》的〈(.+?)〉。$/, 'Because you listened to “$1”, try “$4” by $2 from “$3”.'],
    [/^推薦聆聽 (.+?) 收錄於《(.+?)》的「(.+?)」風格單曲〈(.+?)〉。$/, 'Try “$4” by $1 ($3) from “$2”.'],
    [/^為您從音樂庫挑選尚未探索的 (.+?) 專輯《(.+?)》（(.+?) • 共 (\d+) 首）。$/, 'Discover “$2” by $1 from your library ($3 • $4 tracks).'],
    [/^(\d+) 款 SVG 圖案$/, '$1 SVG icons'],
    [/^(\d+) 款設備圖案・(\d+) 個廠牌分類$/, '$1 device icons · $2 brands'],
    [/^(\d+) 款$/, '$1 icons'],
    [/^(\d+) 台伺服器$/, '$1 servers'],
    [/^(\d+) 張關聯$/, '$1 related'],
    [/^(\d+) 張專輯$/, '$1 albums'],
    [/^(\d+) 張$/, '$1 albums'],
    [/^(\d+) 位$/, '$1 people'],
    [/^(\d+) 首$/, '$1 tracks'],
    [/^(\d+) 分鐘前$/, '$1 min ago'],
    [/^(\d+) 小時前$/, '$1 hr ago'],
    [/^(\d+) 天前$/, '$1 days ago'],
    [/^播放次數：(\d+) 次$/, 'Plays: $1'],
    [/^共 (\d+) 張最愛專輯$/, '$1 favorite albums'],
    [/^共 (\d+) 首最愛歌曲$/, '$1 favorite tracks'],
    [/^共 (\d+) 位最愛藝術家$/, '$1 favorite artists'],
    [/^共 (\d+) 張專輯$/, '$1 albums'],
    [/^共 (\d+) 位藝術家$/, '$1 artists'],
    [/^共 (\d+) 首曲目$/, '$1 tracks'],
    [/^共 (\d+) 首歌曲$/, '$1 tracks'],
    [/^共 (\d+) 張作品$/, '$1 works'],
    [/^共 (\d+) 張$/, '$1 albums'],
    [/^(\d+) 顆星$/, '$1 stars'],
    [/^設為個人評分 (\d+) 顆星$/, 'Rate $1 stars'],
    [/^更多 \((\d+)\)$/, 'More ($1)'],
    [/^(\d{4}) 年發行$/, 'Released $1'],
    [/^每日精選 • (\d+) 首$/, 'Daily Pick • $1 tracks'],
    [/^(\d+) 小時 (\d+) 分 (\d+) 秒$/, '$1h $2m $3s'],
    [/^(\d+) 分 (\d+) 秒$/, '$1m $2s'],
    [/^(\d+) 聲道$/, '$1 channels'],
    [/^年份: (.+)$/, 'Year: $1'],
    [/^已略過前 (\d+) 首$/, 'Skipped first $1'],
    [/^顯示全部 \((\d+)\)$/, 'Show all ($1)'],
    [/^另有 (\d+) 首$/, '$1 more'],
    [/^為 (.+?) 粉絲推薦的新作品$/, 'New Releases for $1 Fans'],
    [/^目前資料庫中尚無「(.+?)」專輯$/, 'No “$1” albums in your library yet'],
    [/^目前資料庫中尚無「(.+?)」藝術家$/, 'No “$1” artists in your library yet'],
    [/^正在探索「(.+?)」最新推薦作品\.\.\.$/, 'Exploring latest “$1” recommendations...'],
    [/^正在載入「(.+?)」推薦專輯\.\.\.$/, 'Loading recommended “$1” albums...'],
    [/^\[系統內錄\] (.+) \(([\d.]+)kHz\)$/, '[Loopback] $1 ($2kHz)'],
    [/^正在比對線上資料庫 \((\d+)\/(\d+)\)\.\.\.$/, 'Matching online databases ($1/$2)...'],
    [/^正在比對線上資料庫（剩餘 (\d+) 張專輯）\.\.\.$/, 'Matching online databases ($1 albums left)...'],
    [/^正在比對線上資料庫（剩餘 (\d+) 張專輯，另有 (\d+) 張等候忙碌的資料庫）\.\.\.$/, 'Matching online databases ($1 albums left, $2 waiting for a busy database)...'],
    [/^線上資料庫忙碌中，(\d+) 秒後繼續（剩餘 (\d+) 張專輯）\.\.\.$/, 'Online databases are busy, resuming in $1s ($2 albums left)...'],
    [/^正在掃描本機檔案標籤（已處理 (\d+) 張專輯）\.\.\.$/, 'Scanning local file tags ($1 albums processed)...'],
    [/^正在掃描 TIDAL 專輯 \((\d+)\/(\d+)\)\.\.\.$/, 'Scanning TIDAL albums ($1/$2)...'],
    [/^正在於閒置時補抓本機專輯評分（剩餘 (\d+) 張）\.\.\.$/, 'Fetching community ratings while idle ($1 remaining)...'],
    [/^透過 AirPlay 串流, (.+)$/, 'Via AirPlay, $1'],
    [/^透過 Squeezelite 串流, (.+)$/, 'Via Squeezelite, $1'],
    [/^透過 Roo Bridge 串流, (.+)$/, 'Via Roo Bridge, $1'],
    [/^透過 HQPlayer 串流, (.+)$/, 'Via HQPlayer, $1'],
    [/^HQPlayer（指令控制） \(HQPlayer\)$/, 'HQPlayer (Control)'],
    [/^已連線 (\d+) 台$/, '$1 connected'],
    [/^無法使用：TCP (\d+) 已被其他程式使用（例如 Lyrion Music Server）$/, 'Unavailable: TCP $1 is in use by another program (such as Lyrion Music Server)'],
    [/^無法使用：無法開啟 TCP (\d+)：(.+)$/, 'Unavailable: could not open TCP $1: $2'],
    [/^音量 \((\d+)%\)$/, 'Volume ($1%)'],
    [/^透過 DLNA \/ UPnP 串流, (.+)$/, 'Via DLNA / UPnP, $1'],
  ];

  // ---------------- 訊息模板（‖ 代表程式插值處，編譯成 ^…$ regex） ----------------
  // 中文模板裡的 ‖ → (.+?)；英文模板的 ‖ 依序對應 $1、$2…。
  // 較長的 Toast / 狀態文案收錄在 i18n-messages-en.js（window.I18N_MESSAGE_TEMPLATES）。
  const PH = '‖';
  const escapeLiteral = (ch) => ch.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  function templateToRegex(tpl) {
    let out = '^';
    for (const ch of tpl) out += (ch === PH) ? '(.+?)' : escapeLiteral(ch);
    return new RegExp(out + '$');
  }
  function templateToReplacement(tpl) {
    let n = 0, out = '';
    for (const ch of tpl) {
      if (ch === PH) { out += '$' + (++n); continue; }
      out += ch.replace(/\$/g, '$$$$');
    }
    return out;
  }
  const placeholderCount = (tpl) => (String(tpl).match(/‖/g) || []).length;
  // 字面文字較長的模板先試，避免「‖ 首歌曲 · 總時長 ‖」這種短模板把更長的句子吞掉。
  const literalLength = (tpl) => String(tpl).length - placeholderCount(tpl);
  const BASE_MESSAGE_TEMPLATES = [
    ['共 ‖ 個播放清單（曲目依儲存的順序播放）', '‖ playlists (tracks play in the saved order)'],
    ['最近播放的 ‖ 首歌曲 (依時間由最近到最久排序)', 'Your last ‖ tracks (newest first)'],
    ['‖ 首歌曲 · 總時長 ‖', '‖ tracks · total length ‖'],
    ['已緩衝 ‖ 秒音訊 / 目標 ‖ 秒 · ‖ MB · 已等 ‖ 秒', 'Buffered ‖ s of audio / target ‖ s · ‖ MB · waiting ‖ s'],
    ['已等 ‖ 秒', 'waiting ‖ s'],
    ['串流準備中：已緩衝 ‖ 秒音訊', 'Preparing stream: ‖ s of audio buffered'],
    ['高解析度即時升頻：‖', 'Real-time high-resolution upsampling: ‖'],
    ['參數化等化器：‖ 段作用中', 'Parametric EQ: ‖ bands active'],
    ['參數化等化器：未啟用', 'Parametric EQ: off'],
    ['分割式頻域卷積：IR 作用中', 'Partitioned frequency-domain convolution: IR active'],
    ['分割式頻域卷積：未載入 IR', 'Partitioned frequency-domain convolution: no IR loaded'],
    ['輸出至 ‖', 'Output to ‖'],
    ['輸出至本機預設音訊裝置', 'Output to the local default audio device'],
    ['自訂濾波器：‖', 'Custom filter: ‖'],
    ['掃描完成：‖', 'Scan complete: ‖'],
    ['國家/地區: ‖ | 連線就緒', 'Country/region: ‖ | connection ready'],
  ];
  let MESSAGE_PATTERNS = [];
  function rebuildMessagePatterns() {
    const merged = BASE_MESSAGE_TEMPLATES
      .concat(Array.isArray(window.I18N_MESSAGE_TEMPLATES) ? window.I18N_MESSAGE_TEMPLATES : [])
      .filter((pair) => Array.isArray(pair) && typeof pair[0] === 'string' && typeof pair[1] === 'string')
      // 插值少、字面長的先試，避免被較寬鬆的模板抢先匹配
      .sort((a, b) => (literalLength(b[0]) - literalLength(a[0])) || (placeholderCount(a[0]) - placeholderCount(b[0])));
    MESSAGE_PATTERNS = merged.map(([zh, en]) => [templateToRegex(zh), templateToReplacement(en)]);
  }
  rebuildMessagePatterns();

  // ---------------- 通用統計字串（「共 N 張專輯，N 位藝術家…」）逐段翻譯 ----------------
  // 單位寫成 [單數, 複數]，數量為 1 時用單數，避免 "1 items" 這種怪英文。
  const UNIT_MAP = {
    '張專輯': ['album', 'albums'], '張作品': ['album', 'albums'], '首歌曲': ['track', 'tracks'],
    '首曲目': ['track', 'tracks'], '位藝術家': ['artist', 'artists'],
    '種曲風': ['genre', 'genres'], '種格式': ['format', 'formats'],
    '個音樂曲風與流派': ['music style and genre', 'music styles and genres'],
    '個音樂風格與流派': ['music style and genre', 'music styles and genres'],
    '個播放清單': ['playlist', 'playlists'], '個自訂濾波器': ['custom filter', 'custom filters'],
    '個版本': ['version', 'versions'], '個端點': ['endpoint', 'endpoints'],
    '筆結果': ['result', 'results'], '筆相符': ['match', 'matches'], '筆': ['item', 'items'],
    '張最愛專輯': ['favorite album', 'favorite albums'], '首最愛歌曲': ['favorite track', 'favorite tracks'],
    '位最愛藝術家': ['favorite artist', 'favorite artists'],
    '張': ['album', 'albums'], '位': ['artist', 'artists'], '首': ['track', 'tracks'],
    '段': ['band', 'bands'], '個': ['item', 'items'],
  };
  const UNIT_KEYS = Object.keys(UNIT_MAP).sort((a, b) => b.length - a.length);
  const SEG_RE = new RegExp('^(?:共 |共)?\\s*(\\d+)\\s*(' + UNIT_KEYS.map(k => k.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|') + ')$');

  function translateSummarySegment(seg) {
    const m = SEG_RE.exec(normalize(seg));
    if (!m) return null;
    const pair = UNIT_MAP[m[2]];
    if (!pair) return null;
    return m[1] + ' ' + (Number(m[1]) === 1 ? pair[0] : pair[1]);
  }

  // 只翻「純計數」組成的字串：任何一段不認識就整串不翻，避免半中半英。
  function translateCountSummary(text) {
    const key = normalize(text);
    if (!key || !CJK.test(key)) return null;

    const wrapped = /^(\d+)\s*筆[（(](.+)[）)]$/.exec(key);
    if (wrapped) {
      const inner = translateCountSummary(wrapped[2]);
      if (inner === null) return null;
      const head = Number(wrapped[1]) === 1 ? '1 item' : wrapped[1] + ' items';
      return head + ' (' + inner + ')';
    }

    const parts = key.split(/，|,|、|·| \/ /).map(s => s.trim()).filter(Boolean);
    if (parts.length === 0) return null;
    const out = [];
    for (const part of parts) {
      const seg = translateSummarySegment(part);
      if (seg === null) return null;
      out.push(seg);
    }
    return out.join(', ');
  }

  // ---------------- 語言狀態與套用 ----------------
  const originalText = new WeakMap(); // 文字節點 → 原文（換回中文時原樣還原）
  const originalAttr = new WeakMap(); // 元素 → { attr: 原文 }
  const originalHtml = new Map();     // data-i18n-html 元素 key → 原文 innerHTML

  // 作業系統的顯示語言，例如 zh-TW、zh-Hant-TW、en-US。由 main.rs 在網頁載入前寫入；
  // 沒有時（例如直接用瀏覽器開啟）改看瀏覽器語言。時區與地區格式不等於顯示語言，不列入判斷。
  function systemLanguageTag() {
    const nav = window.navigator || {};
    return String(window.__ROO_SYSTEM_LANGUAGE || nav.language || '').toLowerCase().replace(/_/g, '-');
  }
  function detectSystemLanguage() {
    const parts = systemLanguageTag().split('-');
    if (parts.indexOf('hant') !== -1) return 'zh-TW';
    if (parts[0] !== 'zh' || parts.indexOf('hans') !== -1) return 'en';
    return ['tw', 'hk', 'mo'].some((region) => parts.indexOf(region) !== -1) ? 'zh-TW' : 'en';
  }

  function resolveInitialLanguage() {
    let saved = null;
    try { saved = localStorage.getItem(LANG_KEY); } catch (e) {}
    if (saved === 'en' || saved === 'zh-TW') return saved; // 已記住的語言優先，不再受系統語言影響
    const detected = detectSystemLanguage();
    try { localStorage.setItem(LANG_KEY, detected); } catch (e) {}
    return detected;
  }

  let currentLang = resolveInitialLanguage();

  const SKIP_TAGS = { SCRIPT: 1, STYLE: 1, TEXTAREA: 1, NOSCRIPT: 1, HEAD: 1, TITLE: 1 };
  const TRANSLATE_ATTRS = ['title', 'placeholder', 'aria-label', 'label'];

  const normalize = (s) => String(s).replace(/\s+/g, ' ').trim();

  function translateString(text) {
    const key = normalize(text);
    if (!key || !CJK.test(key)) return null;
    if (I18N_TEXT[key] !== undefined) return I18N_TEXT[key];
    // Genre legend / label with percentage (e.g. "流行 / 搖滾 90%", "爵士樂 1%")
    const pctMatch = key.match(/^(.+?) (\d+(?:\.\d+)?%)$/);
    if (pctMatch && I18N_TEXT[pctMatch[1]] !== undefined) {
      return I18N_TEXT[pctMatch[1]] + ' ' + pctMatch[2];
    }
    for (const [re, en] of I18N_PATTERNS) {
      if (re.test(key)) return key.replace(re, en);
    }
    for (const [re, en] of MESSAGE_PATTERNS) {
      if (re.test(key)) return key.replace(re, en);
    }
    return translateCountSummary(key);
  }

  function applyToTextNode(node) {
    const parent = node.parentElement;
    if (!parent || SKIP_TAGS[parent.tagName]) return;
    if (parent.closest('[data-i18n-skip]')) return;
    const raw = node.nodeValue;

    // 中文模式：先把之前翻譯過的節點原樣還原（此時節點裡是英文，不能再用「含中文」當條件）
    if (currentLang === 'zh-TW') {
      const saved = originalText.get(node);
      if (typeof saved === 'string' && normalize(saved) !== normalize(raw)) node.nodeValue = saved;
      return;
    }

    const explicitEn = parent.getAttribute && parent.getAttribute('data-i18n-en');
    let translated = explicitEn || null;

    if (!translated) {
      const key = normalize(raw);
      if (!key || !CJK.test(key)) return;
      translated = translateString(key);
    }
    if (translated === null) return;
    if (!originalText.has(node)) originalText.set(node, raw);
    const lead = (raw.match(/^[ \t\r\n\u00a0]*/) || [''])[0];
    const trail = (raw.match(/[ \t\r\n\u00a0]*$/) || [''])[0];
    node.nodeValue = lead + translated + trail;
  }

  function applyToAttributes(el) {
    if (SKIP_TAGS[el.tagName]) return;
    if (el.closest && el.closest('[data-i18n-skip]')) return;
    for (const attr of TRANSLATE_ATTRS) {
      const value = el.getAttribute && el.getAttribute(attr);
      if (!value) continue;
      const saved = originalAttr.get(el);
      if (currentLang === 'zh-TW') {
        if (saved && typeof saved[attr] === 'string' && saved[attr] !== value) el.setAttribute(attr, saved[attr]);
        continue;
      }
      if (!CJK.test(value)) continue;
      const translated = translateString(value);
      if (translated === null) continue;
      const store = saved || {};
      store[attr] = value;
      originalAttr.set(el, store);
      el.setAttribute(attr, translated);
    }
  }

  function applyToHtmlBlocks() {
    const dict = window.I18N_DOC_EN || {};
    const nodes = Array.prototype.slice.call(document.querySelectorAll('[data-i18n-html]'));
    for (const el of nodes) {
      const key = el.getAttribute('data-i18n-html');
      if (!key) continue;
      if (currentLang === 'zh-TW') {
        const saved = originalHtml.get(key);
        if (typeof saved === 'string' && el.innerHTML !== saved) el.innerHTML = saved;
        continue;
      }
      const en = dict[key];
      if (typeof en !== 'string') continue;
      if (!originalHtml.has(key)) originalHtml.set(key, el.innerHTML);
      if (el.innerHTML !== en) el.innerHTML = en;
    }
  }

  let hasTranslatedToEn = (currentLang === 'en');

  function walk(root) {
    const target = root || document.body;
    if (!target) return;
    if (target.nodeType === 3) {
      applyToTextNode(target);
      return;
    }
    if (target.nodeType === 1) {
      if (SKIP_TAGS[target.tagName]) return;
      if (target.closest && target.closest('[data-i18n-skip]')) return;
      applyToAttributes(target);
    }
    const walker = document.createTreeWalker(
      target,
      NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT,
      {
        acceptNode(node) {
          if (node.nodeType === 1) {
            if (SKIP_TAGS[node.tagName] || (node.hasAttribute && node.hasAttribute('data-i18n-skip'))) {
              return NodeFilter.FILTER_REJECT;
            }
          }
          return NodeFilter.FILTER_ACCEPT;
        }
      }
    );
    let n;
    while ((n = walker.nextNode())) {
      if (n.nodeType === 3) applyToTextNode(n);
      else if (n.nodeType === 1) applyToAttributes(n);
    }
  }

  let pending = false;
  let pendingTimer = null;
  const pendingRoots = new Set();
  function scheduleTranslate(rootNode) {
    if (rootNode) pendingRoots.add(rootNode);
    if (pending) return;
    pending = true;
    pendingTimer = setTimeout(() => {
      pendingTimer = null;
      pending = false;
      const roots = Array.from(pendingRoots);
      pendingRoots.clear();
      if (!roots.length) return;
      const rootSet = new Set(roots);
      for (const node of roots) {
        if (!node || !node.isConnected) continue;
        let dup = false;
        let p = node.parentNode;
        while (p && p !== document) {
          if (rootSet.has(p)) { dup = true; break; }
          p = p.parentNode;
        }
        if (dup) continue;
        try { walk(node); } catch (e) {}
      }
    }, 120);
  }

  let observer = null;
  function stopObserver() {
    if (pendingTimer) {
      clearTimeout(pendingTimer);
      pendingTimer = null;
    }
    pending = false;
    pendingRoots.clear();
    if (observer) {
      try { observer.disconnect(); } catch (_) {}
      observer = null;
    }
  }

  function startObserver() {
    if (currentLang !== 'en') {
      stopObserver();
      return;
    }
    if (observer || typeof MutationObserver === 'undefined' || !document.body) return;
    observer = new MutationObserver((records) => {
      if (currentLang !== 'en') return;
      for (const rec of records) {
        if (rec.type === 'attributes') {
          applyToAttributes(rec.target);
          continue;
        }
        if (rec.type === 'characterData') {
          const p = rec.target.parentElement;
          if (p && !SKIP_TAGS[p.tagName] && !p.closest('[data-i18n-skip]')) {
            scheduleTranslate(rec.target);
          }
          continue;
        }
        for (const node of rec.addedNodes) {
          if (node.nodeType === 1) {
            if (!SKIP_TAGS[node.tagName] && (!node.closest || !node.closest('[data-i18n-skip]'))) {
              scheduleTranslate(node);
            }
          } else if (node.nodeType === 3) {
            const p = node.parentElement;
            if (p && !SKIP_TAGS[p.tagName] && !p.closest('[data-i18n-skip]')) {
              scheduleTranslate(node);
            }
          }
        }
      }
    });
    observer.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: TRANSLATE_ATTRS });
  }

  let englishBundlesPromise = null;
  let englishBundlesLoaded = !!(Array.isArray(window.I18N_MESSAGE_TEMPLATES) && window.I18N_DOC_EN);
  function loadScriptOnce(src) {
    return new Promise((resolve) => {
      try {
        if (typeof document === 'undefined') { resolve(false); return; }
        const s = document.createElement('script');
        s.src = src;
        s.async = false;
        s.onload = () => resolve(true);
        s.onerror = () => resolve(false);
        (document.head || document.documentElement).appendChild(s);
      } catch (_) {
        resolve(false);
      }
    });
  }
  function ensureEnglishBundlesLoaded() {
    if (englishBundlesLoaded) return Promise.resolve(true);
    if (!englishBundlesPromise) {
      const loads = [];
      if (!Array.isArray(window.I18N_MESSAGE_TEMPLATES)) loads.push(loadScriptOnce('i18n-messages-en.js'));
      if (!window.I18N_DOC_EN) loads.push(loadScriptOnce('i18n-docs-en.js'));
      englishBundlesPromise = Promise.all(loads).then(() => {
        englishBundlesLoaded = true;
        rebuildMessagePatterns();
        if (currentLang === 'en') {
          try {
            applyToHtmlBlocks();
            if (document.body) walk(document.body);
          } catch (_) {}
        }
        return true;
      });
    }
    return englishBundlesPromise;
  }

  function applyLanguage(lang, options) {
    currentLang = (lang === 'en') ? 'en' : 'zh-TW';
    if (currentLang === 'en') hasTranslatedToEn = true;
    try { localStorage.setItem(LANG_KEY, currentLang); } catch (e) {}
    document.documentElement.setAttribute('data-lang', currentLang);
    document.documentElement.setAttribute('lang', currentLang === 'en' ? 'en' : 'zh-Hant');
    // 系統匣選單與選檔視窗不在網頁內，由 Rust 端跟著換
    const native = window.electronAPI;
    if (native && native.setUiLanguage) native.setUiLanguage(currentLang).catch(() => {});
    if (currentLang === 'en') {
      ensureEnglishBundlesLoaded();
    }
    applyToHtmlBlocks();
    if (currentLang === 'en' || hasTranslatedToEn) {
      walk(document.body);
    }
    if (currentLang === 'en') {
      startObserver();
    } else {
      stopObserver();
    }
    if (!options || options.notify !== false) {
      try {
        if (typeof window.onAppLanguageChanged === 'function') window.onAppLanguageChanged(currentLang);
      } catch (e) {}
    }
    return currentLang;
  }

  if (currentLang === 'en') {
    ensureEnglishBundlesLoaded();
  }

  window.I18N_TEXT = I18N_TEXT;
  window.I18N_PATTERNS = I18N_PATTERNS;
  // confirm / alert 是原生對話框，內容不在 DOM 裡，只能攔截傳進去的訊息文字。
  const nativeAlert = typeof window.alert === 'function' ? window.alert.bind(window) : null;
  const nativeConfirm = typeof window.confirm === 'function' ? window.confirm.bind(window) : null;
  function translateMessage(msg) {
    const text = (msg === undefined || msg === null) ? '' : String(msg);
    if (currentLang !== 'en') return text;
    const translated = translateString(text);
    return (typeof translated === 'string' && translated) ? translated : text;
  }
  window.alert = function (msg) { if (nativeAlert) nativeAlert(translateMessage(msg)); };
  window.confirm = function (msg) { return nativeConfirm ? nativeConfirm(translateMessage(msg)) : false; };

  window.I18N = {
    getLanguage: () => currentLang,
    // 依作業系統顯示語言推得的預設語言（使用者沒選過時才會套用）
    detectSystemLanguage: detectSystemLanguage,
    // 記憶的偏好優先；沒有偏好才用 detectSystemLanguage()
    resolveInitialLanguage: resolveInitialLanguage,
    setLanguage: (lang) => applyLanguage(lang),
    applyLanguage: applyLanguage,
    translate: translateString,
    // Toast / confirm / alert 這類不在 DOM 裡的訊息，用這個翻（找不到就回原字串）
    translateMessage: translateMessage,
    refresh: () => { applyToHtmlBlocks(); walk(document.body); },
    isEnglish: () => currentLang === 'en',
    // 除錯用：列出元素內各文字節點與其原文記錄
    __debugNode: (el) => {
      const target = typeof el === 'string' ? document.querySelector(el) : el;
      if (!target) return null;
      const out = [];
      const walker = document.createTreeWalker(target, NodeFilter.SHOW_TEXT, null);
      let n;
      while ((n = walker.nextNode())) {
        out.push({ text: n.nodeValue, hasOriginal: originalText.has(n), original: originalText.get(n) });
      }
      return out;
    },
  };
})();
