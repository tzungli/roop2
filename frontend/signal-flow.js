/* 設定 ➔ 音訊處理流程：各音源的 DSP 處理順序圖。
 * 內容必須與引擎的實際順序一致；更動下列檔案的處理順序時請同步修改這裡：
 *   檔案：crates/roo-streamer/src/session.rs、track_stream.rs
 *   即時音源：crates/roo-dsp/src/realtime.rs、crates/roo-output/src/wasapi_capture.rs、
 *             crates/roo-airplay/src/receiver.rs、src-tauri/src/commands/radio.rs
 *   檔案輸出到 AirPlay：crates/roo-airplay/src/manager.rs（音效同 session.rs 的 apply_track_effects）
 */
(function () {
  'use strict';

  // 站點：[名稱, 類型, 說明行, 格式]；類型 a = 一定經過、o = 開啟才作用、x = 開了也不作用
  // 泳道：col = 欄位、c = 顏色、head = 條件、tail = 分岔後的後段、from = 從哪條泳道分岔出來
  const isMac = !!window.rooIsMac;
  const winOnly = (s) => /WASAPI|ASIO/.test(s);

  const EN = {
    '全部關閉': 'Everything off', '位元完美': 'Bit-perfect', '任一處理開啟': 'Any processing on',
    '類比處理與模擬': 'Analog Processing', '其他處理全部停用': 'Everything else is off',
    '輸出到 AirPlay': 'AirPlay output', '一定會經過': 'Always applied', '開啟才作用': 'Applied when on',
    '開了也不作用': 'No effect even when on', '一般處理': 'Standard processing',
    '總覽': 'Overview', 'PCM 檔與 TIDAL': 'PCM Files & TIDAL', 'DSD 檔': 'DSD Files', '網路電台': 'Internet Radio',
    '擷取與 Spotify': 'Capture & Spotify', 'AirPlay 接收器': 'AirPlay Receiver', 'Podcast 與 KKBOX': 'Podcasts & KKBOX',
    '對照表': 'Comparison', '本機 PCM 檔': 'PCM files', 'DLNA 接收器': 'DLNA receiver', '系統音訊擷取': 'System capture',
    '檔案與 TIDAL': 'Files & TIDAL', 'KKBOX 試聽': 'KKBOX previews', '遠端 App': 'Remote app', 'WASAPI 獨佔': 'WASAPI Exclusive',
    '削波修復': 'De-Clip', '音量平衡': 'ReplayGain', '等化器': 'PEQ', '等響度': 'Loudness', '卷積': 'IR',
    '聲道調整': 'Channel', '真峰值餘裕': 'Headroom', '取樣率轉換': 'SRC', '限幅': 'Limiter', '抖動': 'Dither',
    '人聲強化（DLNA 除外）': 'Voice boost (not on DLNA)',
    '本機 PCM 檔、TIDAL、DLNA 接收器': 'PCM files, TIDAL, DLNA receiver',
    '解碼': 'Decode', '64-bit 浮點': '64-bit float', '直通': 'Pass through',
    '取樣率與數值不變': 'Rate and samples unchanged', '不加餘裕、限幅、抖動': 'No headroom, limiter, dither',
    '原取樣率 24／32-bit': 'Source rate, 24/32-bit', 'WASAPI 獨佔、ASIO': 'WASAPI Exclusive, ASIO',
    'ReplayGain 音量平衡': 'ReplayGain', '與預設動態餘量二選一': 'Or Default Headroom', '參數等化器': 'Parametric EQ', '最小或線性相位': 'Minimum or linear phase',
    '依合成曲線自動預降': 'Auto pre-gain from combined curve', 'ISO 226 等響度': 'ISO 226 Loudness', '卷積濾波器 (IR)': 'Convolution (IR)',
    '聲道延遲、平衡、極性': 'Delay, balance, polarity', '來源 48 kHz 以下略過': 'Skipped at 48 kHz or below',
    '先量整首峰值': 'Whole-track peak scan', '−0.5 或 −1 dBTP': '−0.5 or −1 dBTP', 'DSD 依「DSD 餘裕」': 'DSD uses DSD Headroom',
    '依「轉換濾波器」': 'Uses the chosen filter', '真峰值限幅': 'True-peak limiter', '量化抖動': 'Dither',
    '依「DAC 位元深度」': 'Follows DAC Bits', '24／32-bit': '24/32-bit', 'PCM 最高 768 kHz': 'PCM up to 768 kHz',
    'DSD 升頻': 'DSD upsampling', '調變器': 'Modulator', '依「調變器階數」': 'Uses Modulator Order',
    '包成 PCM 傳送': 'Carried inside PCM', '176.4 kHz／24-bit': '176.4 kHz/24-bit', 'DSD 或 DoP': 'DSD or DoP',
    'WASAPI 獨佔（僅 DoP）': 'WASAPI Exclusive (DoP only)', '電台音質強化': 'Radio Enhancer', '與類比模擬二選一': 'Or Analog Character',
    '類比模擬': 'Analog Character', '黑膠、盤帶、卡帶': 'Vinyl, tape, cassette', '轉換取樣率': 'Resample',
    '固定用高斯・長階': 'Always Gauss-L', '15 階極致整形': 'NS-15 shaping', 'ALAC 44.1 kHz／16-bit': 'ALAC 44.1 kHz/16-bit',
    '輸出': 'Output', '到這裡會再發生的事': 'What happens next',
    '取樣率與 DSD 規格不超過播放器回報的上限。音量不是 100% 時，DSD 升頻改以 4x PCM 輸出；音量 100% 時不更動數值。': 'Rate and DSD format stay within what the player reports. Below 100% volume, DSD upsampling becomes 4x PCM. Samples are unchanged at 100% volume.',
    '用原生 DSD 還是 DoP 由播放器的設定決定。音量不是 100% 或超過播放器的上限時轉成 PCM。': 'The player decides between native DSD and DoP. Files become PCM below 100% volume or above what the player supports.',
    '裝置不收 48k DSD 時，先改用 44.1 kHz 系列的 DSD。仍不收所選格式時，自動改為 88.2／96 kHz，再不行改為 48 kHz，都是 24-bit PCM。': 'If the device rejects 48k DSD, DSD of the 44.1 kHz family is tried first. If it still rejects the format, it falls back to 88.2/96 kHz, then 48 kHz, both 24-bit PCM.',
    '有處理時最高 88.2／96 kHz，DSD 升頻改以 2x PCM 輸出，之後由系統混音器再轉一次取樣率。': 'Up to 88.2/96 kHz when processing. DSD upsampling becomes 2x PCM. The system mixer then resamples again.',
    '繞過 Windows 混音器，取樣率依裝置支援選擇。DSD 升頻走 DoP，否則改以 4x PCM 輸出。': 'Bypasses the Windows mixer at a rate the device supports. DSD upsampling uses DoP, otherwise 4x PCM.',
    '裝置支援時直接送原生 DSD，不支援 48k DSD 就改用 44.1 kHz 系列，否則改 DoP 或 PCM。': 'Sends native DSD if supported, of the 44.1 kHz family if 48k DSD is not, otherwise DoP or PCM.',
    '或開啟 DSF 直通': 'or DSF Direct on',
    '無法傳送 DSD。開啟 DSF 直通時只轉成 PCM，不套用音效。': 'Cannot carry DSD. With DSF Direct on, files are only converted to PCM, with no effects.',
    'DSD 傳輸方式選 DoP 才能直通，而且只限 DSD64 的 .dsf，其他檔案轉成 PCM。': 'Direct output needs DSD Transport set to DoP and a DSD64 .dsf file. Other files are converted to PCM.',
    '裝置支援時直接送原生 DSD。沒開啟 DSF 直通時，從中間開始播放會轉成 PCM。': 'Sends native DSD if supported. Without DSF Direct, starting mid-track converts to PCM.',
    '無法傳送 DSD。開啟 DSF 直通時只轉成 44.1 kHz，不套用音效。': 'Cannot carry DSD. With DSF Direct on, files are only converted to 44.1 kHz, with no effects.', '不解碼、不降採樣': 'No decoding or decimation', '僅 .dsf 的 DSD64': 'DSD64 .dsf only',
    '位元不變': 'Bits unchanged', '原生 DSD 或 DoP': 'Native DSD or DoP',
    '在本機播放': 'Local playback', '降採樣': 'Decimate', '88.2／96 kHz PCM': '88.2/96 kHz PCM',
    '削波修復到聲道調整': 'De-Clip to channel', '八項處理，順序與': 'Eight stages, same', 'PCM 檔相同': 'order as PCM files',
    '對 DSD 檔不作用': 'No effect on DSD files', '固定 5 階標準調變器': 'Always SDM-5', '限幅與三角分佈抖動': 'Limiter, TPDF dither',
    '沒走 DoP 時': 'When not using DoP', '88.2／96 kHz 24-bit': '88.2/96 kHz 24-bit', 'PCM 或 DoP': 'PCM or DoP',
    'System Output（PCM）': 'System Output (PCM)', '在 DLNA 或 Squeezelite': 'DLNA or Squeezelite', '且任一處理開啟': 'with any processing on',
    '依「DSD 餘裕」': 'Uses DSD Headroom', 'DSD 升頻或 DoP': 'DSD upsampling or DoP',
    '限幅與抖動': 'Limiter and dither', 'PCM 88.2／96 kHz': 'PCM 88.2/96 kHz',
    '低取樣率補足': 'Raise low rates', '只有低於 44.1 kHz 的電台自動經過': 'Automatic, only for stations below 44.1 kHz',
    '44.1／48 kHz': '44.1/48 kHz', '電台前處理': 'Radio conditioning',
    '有損電台自動經過：柔化削波、−1.5 dB、緩慢調平音量': 'Automatic for lossy stations: soften clipping, −1.5 dB, slow leveling',
    '只有無損電台': 'Lossless stations only', 'Spotify 只在無損 44.1 kHz': 'Spotify: lossless 44.1 kHz only', '削波修復開啟時至少 −4 dB': 'At least −4 dB with De-Clip on',
    '不再更動': 'No further changes', '只有最小相位': 'Minimum phase only', '取樣率轉換開啟時預設 −3 dB': 'Default −3 dB with SRC on', 'DSD 升頻時至少 −4 dB': 'At least −4 dB with DSD upsampling', '最高 384 kHz': 'Up to 384 kHz',
    '只在 DLNA 與 Squeezelite': 'DLNA and Squeezelite only', '256 kbps 以上最多輕度': 'Light at most from 256 kbps',
    '無損電台不作用': 'Off for lossless stations', '開啟時上列處理停用': 'When on, the above are off', '開啟時其他處理停用': 'When on, the rest are off',
    '百萬階 Sinc 改用切趾・陡降': 'Sinc-1M/2M use Apod-3',
    '電台做完音效後直接轉成 44.1 kHz，經限幅與 15 階極致整形，以 16-bit ALAC 送出。': 'After the effects, radio is resampled straight to 44.1 kHz, limited, NS-15 shaped and sent as 16-bit ALAC.',
    '取樣率轉換最高 96 kHz，之後經過系統混音器。': 'Sample rate conversion up to 96 kHz, then the system mixer.',
    '取樣率轉換最高 88.2 kHz，之後經過系統混音器。': 'Sample rate conversion up to 88.2 kHz, then the system mixer.',
    '系統音訊擷取、實體輸入、Spotify Connect': 'System capture, physical inputs, Spotify Connect',
    '擷取': 'Capture', 'Windows 混音器的取樣率，32-bit 浮點': 'Windows mixer rate, 32-bit float', '音量': 'Volume',
    'Spotify 的音量與淡入淡出': 'Spotify volume and fades', '濾除直流': 'DC blocker', '只有實體輸入自動經過': 'Physical inputs only',
    '音量不是 100% 時': 'Below 100% volume,', '才限幅並加抖動': 'limiter and dither apply', 'Spotify 不支援': 'Not for Spotify',
    '手機或電腦以 AirPlay 送來': 'Sent from a phone or computer', '解碼 ALAC': 'Decode ALAC', '44.1 kHz／16-bit': '44.1 kHz/16-bit',
    '傳送端音量': 'Sender volume', '只有 WASAPI 獨佔與 ASIO 在這裡調整': 'Applied here only for WASAPI Exclusive and ASIO',
    '44.1 kHz 24／32-bit': '44.1 kHz 24/32-bit', '遠端 App 播放曲庫': 'Remote apps playing the library',
    '不套用 rooDSP': 'rooDSP off', '套用 rooDSP': 'rooDSP on', '原始檔直接送出': 'Original file is sent', '原始檔': 'Original file',
    'PCM 或 DSD 升頻': 'PCM or DSD upsampling', '限幅與量化抖動': 'Limiter and dither', 'PCM 才有': 'PCM only', 'PCM 或 DSD': 'PCM or DSD',
    'Podcast 與 KKBOX 試聽': 'Podcasts & KKBOX previews', 'Podcast 在本機': 'Podcast, local', 'Podcast 在 DLNA': 'Podcast, DLNA', 'Podcast 在 Squeezelite': 'Podcast, Squeezelite', '人聲強化': 'Voice boost',
    '80 Hz 以下濾除': 'Cut below 80 Hz', '3 kHz 提升、7.5 kHz 降低': '3 kHz up, 7.5 kHz down', '動態壓縮': 'Compression', '播放速度': 'Playback speed',
    '裝置直接向節目網站': 'Device reads the original', '讀取原始檔': 'from the podcast site', '30 秒 AAC 試聽': '30-second AAC preview',
    'PCM 檔、TIDAL': 'PCM, TIDAL', '檔案到 AirPlay': 'Files to AirPlay', '擷取、Spotify': 'Capture, Spotify',
    '預設動態餘量': 'Default Headroom', '動態餘量': 'Headroom', 'DSD 餘裕': 'DSD Headroom', 'DAC 位元深度': 'DAC Bits',
    '可用': 'Yes', '僅 DLNA': 'DLNA only', '固定': 'Fixed', '固定 44.1 kHz': 'Fixed 44.1 kHz', '固定 −4 dB': 'Fixed −4 dB', '至少 −4 dB': 'At least −4 dB',
    '音源': 'Source', '處理流程圖': 'signal flow'
  };
  // 圖中完整名稱與總覽縮寫共用同一個中文詞時，流程圖改用完整英文
  const EN_LONG = {
    '真峰值餘裕': 'True-peak headroom', '取樣率轉換': 'Sample Rate Conversion'
  };
  const isEn = () => document.documentElement.getAttribute('data-lang') === 'en';
  const T = (s) => (isEn() ? (EN[s] || s) : s);
  const TL = (s) => (isEn() ? (EN_LONG[s] || EN[s] || s) : s);
  const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');

  const LOCAL = ['DLNA', 'Squeezelite', 'System Output', 'WASAPI 獨佔、ASIO'];
  const ANALOG = ['類比處理與模擬', '其他處理全部停用'];
  const FILE_FX = [
    ['削波修復', 'o'], ['預設動態餘量', 'o'], ['ReplayGain 音量平衡', 'o', ['與預設動態餘量二選一']],
    ['參數等化器', 'o', ['最小或線性相位', '依合成曲線自動預降']],
    ['ISO 226 等響度', 'o'], ['Crossfeed', 'o'], ['卷積濾波器 (IR)', 'o'],
    ['聲道延遲、平衡、極性', 'o']
  ];
  const AIRPLAY_FILE = [
    ...FILE_FX, ['電台音質強化', 'o', ['開啟時上列處理停用']],
    ['轉換取樣率', 'a', ['固定用高斯・長階'], '44.1 kHz'], ['類比模擬', 'o', ['開啟時上列處理停用']],
    ['真峰值餘裕', 'a', ['−0.5 dBTP']], ['15 階極致整形', 'a', [], '16-bit']
  ];
  const DECLIP = ['削波修復', 'o'];
  const LIVE_EFFECTS = [
    ['參數等化器', 'o', ['只有最小相位']], ['ISO 226 等響度', 'o'], ['Crossfeed', 'o'], ['卷積濾波器 (IR)', 'o'],
    ['聲道延遲、平衡、極性', 'o']
  ];
  const LIVE_FX = [
    ...LIVE_EFFECTS,
    ['預設動態餘量', 'o', ['取樣率轉換開啟時預設 −3 dB', 'DSD 升頻時至少 −4 dB', '削波修復開啟時至少 −4 dB']],
    ['取樣率轉換', 'o', ['百萬階 Sinc 改用切趾・陡降'], '最高 384 kHz']
  ];
  const LIVE_PCM = { head: 'PCM', st: [['真峰值限幅', 'a', ['−0.5 dBTP']], ['量化抖動', 'a', ['依「DAC 位元深度」'], '24／32-bit']] };
  const LIVE_DSD = { col: 2, from: 1, c: 'main', head: ['DSD 升頻', '只在 DLNA 與 Squeezelite'], st: [['調變器', 'a', ['依「調變器階數」'], '1-bit DSD64–512']], out: ['DSD', 'DLNA', 'Squeezelite'] };
  const liveAnalog = (enhancerNotes) => [
    ['電台音質強化', 'o', enhancerNotes], ['類比模擬', 'o', ['黑膠、盤帶、卡帶']], ['真峰值限幅', 'a', ['−0.5 dBTP']], ['量化抖動', 'a', [], '24／32-bit']
  ];
  const DC = ['濾除直流', 'o', ['只有實體輸入自動經過']];
  const DECIMATE = ['降採樣', 'a', [], '88.2／96 kHz PCM'];
  const SEVEN = ['削波修復到聲道調整', 'o', ['八項處理，順序與', 'PCM 檔相同']];
  const LOCAL_DOP = ['DSD64 DoP', 'o', ['固定 5 階標準調變器'], '176.4 kHz／24-bit'];

  const SLIM_DSD = '取樣率與 DSD 規格不超過播放器回報的上限。音量不是 100% 時，DSD 升頻改以 4x PCM 輸出；音量 100% 時不更動數值。';

  const ROUTES = [
    {
      id: 'pcm', nav: 'PCM 檔與 TIDAL', src: '本機 PCM 檔、TIDAL、DLNA 接收器',
      trunk: [['解碼', 'a', ['64-bit 浮點']]],
      lanes: [
        { col: 0, c: 'bit', head: ['全部關閉', '位元完美'], st: [['直通', 'a', ['取樣率與數值不變', '不加餘裕、限幅、抖動']]], out: ['原取樣率 24／32-bit', ...LOCAL] },
        {
          col: 1, c: 'main', head: ['任一處理開啟'],
          st: [...FILE_FX, ['真峰值餘裕', 'a', ['先量整首峰值', '−0.5 或 −1 dBTP', 'DSD 依「DSD 餘裕」']], ['取樣率轉換', 'o', ['依「轉換濾波器」']]],
          tail: { head: 'PCM', st: [['真峰值限幅', 'a', ['−0.1 dBTP']], ['量化抖動', 'a', ['依「DAC 位元深度」'], '24／32-bit']] },
          out: ['PCM 最高 768 kHz', ...LOCAL]
        },
        { col: 2, from: 1, c: 'main', head: ['DSD 升頻'], st: [['調變器', 'a', ['依「調變器階數」'], '1-bit DSD64–512'], ['DSD64 DoP', 'o', ['包成 PCM 傳送'], '176.4 kHz／24-bit']], out: ['DSD 或 DoP', 'DLNA', 'Squeezelite', 'ASIO', 'WASAPI 獨佔（僅 DoP）'] },
        { col: 3, c: 'ana', head: ANALOG, st: [['電台音質強化', 'o', ['與類比模擬二選一']], ['真峰值餘裕', 'a', ['−0.5 dBTP']], ['類比模擬', 'o', ['黑膠、盤帶、卡帶']], ['真峰值限幅', 'a', ['−0.1 dBTP']], ['量化抖動', 'a', [], '24／32-bit']], out: ['原取樣率 24／32-bit', ...LOCAL] },
        { col: 4, c: 'air', head: ['輸出到 AirPlay'], st: AIRPLAY_FILE, out: ['ALAC 44.1 kHz／16-bit', 'AirPlay'] }
      ],
      table: [
        ['DLNA', '裝置不收 48k DSD 時，先改用 44.1 kHz 系列的 DSD。仍不收所選格式時，自動改為 88.2／96 kHz，再不行改為 48 kHz，都是 24-bit PCM。'],
        ['Squeezelite', SLIM_DSD],
        ['System Output', '有處理時最高 88.2／96 kHz，DSD 升頻改以 2x PCM 輸出，之後由系統混音器再轉一次取樣率。'],
        ['WASAPI 獨佔', '繞過 Windows 混音器，取樣率依裝置支援選擇。DSD 升頻走 DoP，否則改以 4x PCM 輸出。'],
        ['ASIO', '裝置支援時直接送原生 DSD，不支援 48k DSD 就改用 44.1 kHz 系列，否則改 DoP 或 PCM。']
      ]
    },
    {
      id: 'dsd', nav: 'DSD 檔', src: '.dsf / .dff',
      lanes: [
        { col: 0, c: 'bit', head: ['全部關閉', '或開啟 DSF 直通'], st: [['直通', 'a', ['不解碼、不降採樣']], ['DSD64 DoP', 'o', ['僅 .dsf 的 DSD64', '位元不變'], '176.4 kHz／24-bit']], out: ['原生 DSD 或 DoP', 'DLNA', 'Squeezelite', 'ASIO', 'WASAPI 獨佔（僅 DoP）'] },
        { col: 1, c: 'main', head: ['在本機播放'], st: [DECIMATE, SEVEN, ['真峰值餘裕', 'a'], ['取樣率轉換', 'x', ['對 DSD 檔不作用']], ...(isMac ? [] : [LOCAL_DOP]), ['限幅與三角分佈抖動', 'a', isMac ? [] : ['沒走 DoP 時'], '88.2／96 kHz 24-bit']], out: [isMac ? 'PCM' : 'PCM 或 DoP', 'System Output（PCM）', 'WASAPI 獨佔、ASIO'] },
        { col: 2, c: 'main', head: ['在 DLNA 或 Squeezelite', '且任一處理開啟'], st: [DECIMATE, SEVEN, ['真峰值餘裕', 'a', ['依「DSD 餘裕」']], ['取樣率轉換', 'o', ['依「轉換濾波器」']]], tail: { head: 'PCM', st: [['限幅與抖動', 'a', [], '24-bit']] }, out: ['PCM', 'DLNA', 'Squeezelite'] },
        { col: 3, from: 2, c: 'main', head: ['DSD 升頻或 DoP'], st: [['調變器', 'a', ['依「調變器階數」'], '1-bit DSD64–512']], out: ['DSD 或 DoP', 'DLNA', 'Squeezelite'] },
        { col: 4, c: 'ana', head: ANALOG, st: [DECIMATE, ['電台音質強化', 'o', ['與類比模擬二選一']], ['真峰值餘裕', 'a'], ['類比模擬', 'o', ['黑膠、盤帶、卡帶']], ['限幅與抖動', 'a', [], '24-bit']], out: ['PCM 88.2／96 kHz', 'Squeezelite', 'System Output', 'WASAPI 獨佔、ASIO'] },
        { col: 5, c: 'air', head: ['輸出到 AirPlay'], st: [DECIMATE, ...AIRPLAY_FILE], out: ['ALAC 44.1 kHz／16-bit', 'AirPlay'] }
      ],
      table: [
        ['Squeezelite', '用原生 DSD 還是 DoP 由播放器的設定決定。音量不是 100% 或超過播放器的上限時轉成 PCM。'],
        ['System Output', '無法傳送 DSD。開啟 DSF 直通時只轉成 PCM，不套用音效。'],
        ['WASAPI 獨佔', 'DSD 傳輸方式選 DoP 才能直通，而且只限 DSD64 的 .dsf，其他檔案轉成 PCM。'],
        ['ASIO', '裝置支援時直接送原生 DSD。沒開啟 DSF 直通時，從中間開始播放會轉成 PCM。'],
        ['AirPlay', '無法傳送 DSD。開啟 DSF 直通時只轉成 44.1 kHz，不套用音效。']
      ]
    },
    {
      id: 'radio', nav: '網路電台', src: '網路電台',
      trunk: [['解碼', 'a'], ['削波修復', 'o', ['只有無損電台']], ['低取樣率補足', 'o', ['只有低於 44.1 kHz 的電台自動經過'], '44.1／48 kHz'], ['電台前處理', 'o', ['有損電台自動經過：柔化削波、−1.5 dB、緩慢調平音量']]],
      lanes: [
        { col: 0, c: 'bit', head: ['全部關閉'], st: [['直通', 'a', ['不再更動']]], out: ['原取樣率 24／32-bit', ...LOCAL, 'AirPlay'] },
        { col: 1, c: 'main', head: ['任一處理開啟'], st: LIVE_FX, tail: LIVE_PCM, out: ['PCM', ...LOCAL, 'AirPlay'] },
        LIVE_DSD,
        { col: 3, c: 'ana', head: ANALOG, st: liveAnalog(['256 kbps 以上最多輕度', '無損電台不作用']), out: ['原取樣率 24／32-bit', ...LOCAL, 'AirPlay'] }
      ],
      table: [
        ['AirPlay', '電台做完音效後直接轉成 44.1 kHz，經限幅與 15 階極致整形，以 16-bit ALAC 送出。'],
        ['Squeezelite', SLIM_DSD],
        ['System Output', '取樣率轉換最高 96 kHz，之後經過系統混音器。']
      ]
    },
    {
      id: 'capture', win: true, nav: '擷取與 Spotify', src: '系統音訊擷取、實體輸入、Spotify Connect',
      trunk: [['擷取', 'a', ['Windows 混音器的取樣率，32-bit 浮點']], ['音量', 'o', ['Spotify 的音量與淡入淡出']]],
      lanes: [
        { col: 0, c: 'bit', head: ['全部關閉'], st: [DC, ['直通', 'a', ['音量不是 100% 時', '才限幅並加抖動']]], out: ['原取樣率 24／32-bit', ...LOCAL] },
        { col: 1, c: 'main', head: ['任一處理開啟'], st: [['削波修復', 'o', ['Spotify 只在無損 44.1 kHz']], DC, ...LIVE_FX], tail: LIVE_PCM, out: ['PCM', ...LOCAL] },
        LIVE_DSD,
        { col: 3, c: 'ana', head: ANALOG, st: [DC, ...liveAnalog(['與類比模擬二選一'])], out: ['原取樣率 24／32-bit', ...LOCAL] },
        { col: 4, c: 'air', head: ['輸出到 AirPlay', 'Spotify 不支援'], st: [DECLIP, DC, ['類比處理與模擬', 'o', ['開啟時其他處理停用']], ...LIVE_EFFECTS, ['預設動態餘量', 'o', ['取樣率轉換開啟時預設 −3 dB', '削波修復開啟時至少 −4 dB']], ['轉換取樣率', 'a', [], '44.1 kHz'], ['真峰值限幅', 'a', ['−0.5 dBTP']], ['15 階極致整形', 'a', [], '16-bit']], out: ['ALAC 44.1 kHz／16-bit', 'AirPlay'] }
      ],
      table: [['Squeezelite', SLIM_DSD], ['System Output', '取樣率轉換最高 96 kHz，之後經過系統混音器。']]
    },
    {
      id: 'airplay', nav: 'AirPlay 接收器', src: '手機或電腦以 AirPlay 送來',
      trunk: [['解碼 ALAC', 'a', [], '44.1 kHz／16-bit'], ...(isMac ? [] : [['傳送端音量', 'o', ['只有 WASAPI 獨佔與 ASIO 在這裡調整']]])],
      lanes: [
        { col: 0, c: 'bit', head: ['全部關閉'], st: [['直通', 'a', ['不再更動']]], out: ['44.1 kHz 24／32-bit', ...LOCAL] },
        { col: 1, c: 'main', head: ['任一處理開啟'], st: [DECLIP, ...LIVE_FX], tail: LIVE_PCM, out: ['PCM', ...LOCAL] },
        LIVE_DSD,
        { col: 3, c: 'ana', head: ANALOG, st: liveAnalog(['與類比模擬二選一']), out: ['44.1 kHz 24／32-bit', ...LOCAL] }
      ],
      table: [['Squeezelite', SLIM_DSD], ['System Output', '取樣率轉換最高 88.2 kHz，之後經過系統混音器。']]
    },
    {
      id: 'subsonic', nav: 'OpenSubsonic', src: '遠端 App 播放曲庫',
      lanes: [
        { col: 0, c: 'bit', head: ['不套用 rooDSP'], st: [['直通', 'a', ['原始檔直接送出']]], out: ['原始檔', '遠端 App'] },
        { col: 1, c: 'main', head: ['套用 rooDSP'], st: [['解碼', 'a'], ['預設動態餘量', 'o'], ['參數等化器', 'o'], ['卷積濾波器 (IR)', 'o'], ['真峰值餘裕', 'a'], ['取樣率轉換', 'o', ['PCM 或 DSD 升頻']], ['限幅與量化抖動', 'a', ['PCM 才有']]], out: ['PCM 或 DSD', '遠端 App'] }
      ]
    },
    {
      id: 'online', nav: 'Podcast 與 KKBOX', src: 'Podcast 與 KKBOX 試聽',
      lanes: [
        { col: 0, c: 'trunk', head: ['Podcast 在本機'], st: [['人聲強化', 'o', ['80 Hz 以下濾除', '3 kHz 提升、7.5 kHz 降低', '動態壓縮']], ['播放速度', 'o']], out: ['System Output'] },
        { col: 1, c: 'trunk', head: ['Podcast 在 DLNA'], st: [['直通', 'a', ['裝置直接向節目網站', '讀取原始檔']]], out: ['DLNA'] },
        { col: 2, c: 'trunk', head: ['Podcast 在 Squeezelite'], st: [['解碼', 'a'], ['播放速度', 'o'], ['人聲強化', 'o', ['80 Hz 以下濾除', '3 kHz 提升、7.5 kHz 降低', '動態壓縮']]], out: ['PCM', 'Squeezelite'] },
        { col: 3, c: 'trunk', head: ['KKBOX 試聽'], st: [['直通', 'a', ['30 秒 AAC 試聽']]], out: ['System Output'] }
      ]
    }
  ].filter((r) => !(isMac && r.win));

  const COLS = ['削波修復', '動態餘量', '音量平衡', '等化器', '等響度', 'Crossfeed', '卷積', '聲道調整', '真峰值餘裕', '取樣率轉換', '限幅', '抖動'];
  const OUTS = ['DLNA', 'Squeezelite', 'System Output', 'WASAPI 獨佔', 'ASIO'];
  const LINES = [
    { c: 'main', src: ['本機 PCM 檔', 'DSD 檔', 'TIDAL', 'DLNA 接收器'], on: 'ooooooooaoaa', out: OUTS },
    { c: 'main', src: ['網路電台', ...(isMac ? [] : ['系統音訊擷取', 'Spotify Connect']), 'AirPlay 接收器'], on: 'oo.ooooo.oaa', out: OUTS },
    { c: 'main', src: ['OpenSubsonic'], on: '.o.o..o.aoaa', out: ['遠端 App'] },
    { c: 'air', src: ['檔案與 TIDAL'], on: 'oooooooo.aaa', out: ['AirPlay'] },
    { c: 'trunk', src: ['Podcast'], on: '', out: ['System Output', 'DLNA', 'Squeezelite'], mid: '人聲強化（DLNA 除外）' },
    { c: 'trunk', src: ['KKBOX 試聽'], on: '', out: ['System Output'] }
  ];

  const Y = '可用', N = '–', D = '僅 DLNA', F = '固定', F4 = '固定 −4 dB', P4 = '至少 −4 dB';
  const CAPTURE_COL = 5;
  const MATRIX = [
    ['', 'PCM 檔、TIDAL', 'DSD 檔', '檔案到 AirPlay', '網路電台', '擷取、Spotify', 'AirPlay 接收器', 'OpenSubsonic'],
    ['削波修復', Y, Y, Y, Y, Y, Y, N],
    ['預設動態餘量', Y, Y, Y, Y, Y, Y, Y],
    ['ReplayGain 音量平衡', Y, Y, Y, N, N, N, N],
    ['參數等化器', Y, Y, Y, Y, Y, Y, Y],
    ['ISO 226 等響度', Y, Y, Y, Y, Y, Y, N],
    ['Crossfeed', Y, Y, Y, Y, Y, Y, N],
    ['卷積濾波器 (IR)', Y, Y, Y, Y, Y, Y, Y],
    ['聲道延遲、平衡、極性', Y, Y, Y, Y, Y, Y, N],
    ['取樣率轉換', Y, D, '固定 44.1 kHz', Y, Y, Y, Y],
    ['DSD 升頻', Y, D, N, D, D, D, Y],
    ['DSD 餘裕', Y, Y, N, P4, P4, P4, F4],
    ['量化抖動', Y, D, F, Y, Y, Y, Y],
    ['DAC 位元深度', Y, Y, N, Y, Y, Y, N],
    ['類比處理與模擬', Y, Y, Y, Y, Y, Y, N]
  ].map((row) => (isMac ? row.filter((_, i) => i !== CAPTURE_COL) : row));

  const color = (c) => `var(--sf-${c})`;

  function dot(x, y, type, c) {
    if (type === 'x') {
      return `<circle cx="${x}" cy="${y}" r="9" fill="var(--bg-main)" stroke="var(--sf-bad)" stroke-width="3"/>`
        + `<path d="M${x - 4} ${y - 4}l8 8M${x + 4} ${y - 4}l-8 8" stroke="var(--sf-bad)" stroke-width="3"/>`;
    }
    return type === 'a'
      ? `<circle cx="${x}" cy="${y}" r="9" fill="${color(c)}"/>`
      : `<circle cx="${x}" cy="${y}" r="7.5" fill="var(--bg-main)" stroke="${color(c)}" stroke-width="4"/>`;
  }

  function drawOverview() {
    const X = (i) => 184 + i * 46;
    const endX = X(COLS.length - 1) + 26;
    const W = endX + 146;
    let g = '';
    let y = 64;
    const rows = LINES.map((line) => {
      const out = isMac ? line.out.filter((s) => !winOnly(s)) : line.out;
      const half = Math.max(line.src.length, out.length, 1.6) * 12;
      const cy = y + half;
      y = cy + half + 18;
      return { ...line, out, y: cy };
    });
    COLS.forEach((t, i) => {
      const ty = i % 2 ? 20 : 40;
      g += `<text x="${X(i)}" y="${ty}" text-anchor="middle" class="sf-r">${esc(T(t))}</text>`
        + `<path d="M${X(i)} ${ty + 6}V${y - 10}" stroke="var(--border-color)"/>`;
    });
    rows.forEach((r) => {
      const c = color(r.c);
      r.src.forEach((s, i) => {
        const sy = r.y + (i - (r.src.length - 1) / 2) * 24;
        g += `<text x="116" y="${sy + 5}" text-anchor="end" class="sf-n">${esc(T(s))}</text>`
          + `<path d="M124 ${sy}C144 ${sy} 144 ${r.y} 166 ${r.y}" fill="none" stroke="${c}" stroke-width="3"/>`;
      });
      g += `<path d="M164 ${r.y}H${endX}" stroke="${c}" stroke-width="7"/>`;
      r.out.forEach((s, i) => {
        const oy = r.y + (i - (r.out.length - 1) / 2) * 24;
        g += `<path d="M${endX - 2} ${r.y}C${endX + 18} ${r.y} ${endX + 14} ${oy} ${endX + 34} ${oy}" fill="none" stroke="${c}" stroke-width="3"/>`
          + `<path d="M${endX + 32} ${oy - 5}l8 5-8 5z" fill="${c}"/><text x="${endX + 46}" y="${oy + 5}" class="sf-o">${esc(T(s))}</text>`;
      });
      Array.from(r.on).forEach((k, i) => { if (k !== '.') g += dot(X(i), r.y, k, r.c); });
      if (r.mid) g += dot(X(2), r.y, 'o', r.c) + `<text x="${X(2) + 16}" y="${r.y - 10}" class="sf-r">${esc(T(r.mid))}</text>`;
    });
    return svg(W, y, T('總覽'), g);
  }

  const svg = (w, h, label, body) =>
    `<svg width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" role="img" aria-label="${esc(label)}">${body}</svg>`;

  function drawStations(list, x, y, c) {
    let g = '';
    list.forEach(([name, type, notes = [], format]) => {
      g += dot(x, y, type, c) + `<text x="${x + 20}" y="${y + 5}" class="sf-n${type === 'x' ? ' sf-bad' : ''}">${esc(TL(name))}</text>`;
      let ty = y + 24;
      notes.forEach((s) => { g += `<text x="${x + 20}" y="${ty}" class="sf-s">${esc(T(s))}</text>`; ty += 18; });
      if (format) {
        const label = T(format);
        const w = Array.from(label).reduce((a, ch) => a + (ch.charCodeAt(0) > 0x2fff ? 13 : 7.6), 16);
        g += `<rect x="${x + 20}" y="${ty - 12}" width="${w}" height="22" rx="2" fill="var(--overview-tonal)"/><text x="${x + 28}" y="${ty + 4}" class="sf-r">${esc(label)}</text>`;
        ty += 24;
      }
      y = ty + 16;
    });
    return [g, y];
  }

  function drawRoute(route) {
    const LANE_W = 214;
    const PAD = 14;
    const x = (i) => PAD + 10 + i * LANE_W;
    const lanes = route.lanes;
    let g = `<text x="${PAD}" y="20" class="sf-src">${esc(T(route.src))}</text>`;
    let height = 0;
    const [trunk, trunkEnd] = drawStations(route.trunk || [], x(0), 68, 'trunk');
    const forkY = trunkEnd + 4;
    const lastX = x(Math.max(...lanes.filter((l) => l.from === undefined).map((l) => l.col)));
    g += `<path d="M${x(0)} 38V${forkY}" stroke="var(--sf-trunk)" stroke-width="7"/>`
      + `<path d="M${x(0)} ${forkY}H${lastX - 18}" stroke="var(--sf-trunk)" stroke-width="7" stroke-linecap="square"/>${trunk}`;
    const forks = [];
    lanes.forEach((lane, idx) => {
      const lx = x(lane.col);
      const c = color(lane.c);
      const branched = lane.from !== undefined;
      const start = branched ? forks[lane.from] : forkY;
      const fromX = branched ? x(lanes[lane.from].col) : lx - 18;
      if (lane.col) {
        g += `<path d="M${fromX} ${start}H${lx - 18}Q${lx} ${start} ${lx} ${start + 18}" fill="none" stroke="${c}" stroke-width="7"/>`;
      }
      let hy = start + 34;
      let body = '';
      const heading = (s) => { body += `<text x="${lx + 20}" y="${hy}" class="sf-h" style="fill:${c}">${esc(TL(s))}</text>`; hy += 21; };
      lane.head.forEach(heading);
      let [stations, end] = drawStations(lane.st, lx, hy + 12, lane.c);
      body += stations;
      if (lane.tail) {
        forks[idx] = end;
        hy = end + 34;
        heading(lane.tail.head);
        [stations, end] = drawStations(lane.tail.st, lx, hy + 12, lane.c);
        body += stations;
      }
      g += `<path d="M${lx} ${start + (lane.col ? 18 : 0)}V${end}" stroke="${c}" stroke-width="7"/>`
        + `<path d="M${lx - 11} ${end - 2}h22l-11 15z" fill="${c}"/>${body}`;
      const out = isMac ? lane.out.filter((s) => !winOnly(s)) : lane.out;
      const boxH = 18 + out.length * 20;
      g += `<rect x="${lx - 10}" y="${end + 18}" width="${LANE_W - 16}" height="${boxH}" rx="2" fill="var(--overview-tonal)"/>`;
      out.forEach((s, i) => { g += `<text x="${lx + 2}" y="${end + 42 + i * 20}" class="${i ? 'sf-s' : 'sf-n'}">${esc(T(s))}</text>`; });
      height = Math.max(height, end + 22 + boxH);
    });
    const width = PAD + LANE_W * (1 + Math.max(...lanes.map((l) => l.col))) + 4;
    return svg(width, height, `${T(route.nav)} ${T('處理流程圖')}`, g);
  }

  function outputTable(rows) {
    const shown = (rows || []).filter(([name]) => !(isMac && winOnly(name)));
    if (!shown.length) return '';
    return `<table class="sf-table"><thead><tr><th>${T('輸出')}</th><th>${T('到這裡會再發生的事')}</th></tr></thead><tbody>${
      shown.map(([a, b]) => `<tr><th>${esc(T(a))}</th><td>${esc(T(b))}</td></tr>`).join('')}</tbody></table>`;
  }

  function matrixTable() {
    const cell = (v) => `<td class="${v === N ? 'sf-none' : ''}">${esc(T(v))}</td>`;
    return `<table class="sf-table sf-matrix"><thead><tr>${MATRIX[0].map((h) => `<th>${esc(T(h))}</th>`).join('')}</tr></thead><tbody>${
      MATRIX.slice(1).map((r) => `<tr><th>${esc(TL(r[0]))}</th>${r.slice(1).map(cell).join('')}</tr>`).join('')}</tbody></table>`;
  }

  function legend() {
    const icon = (type) => `<svg width="20" height="20" aria-hidden="true">${dot(10, 10, type, 'trunk')}</svg>`;
    const line = (c) => `<svg width="26" height="8" aria-hidden="true"><rect y="1" width="26" height="6" fill="${color(c)}"/></svg>`;
    return [
      [icon('a'), '一定會經過'], [icon('o'), '開啟才作用'], [icon('x'), '開了也不作用'],
      [line('bit'), '全部關閉'], [line('main'), '一般處理'], [line('ana'), '類比處理與模擬'], [line('air'), '輸出到 AirPlay']
    ].map(([i, t]) => `<li>${i}${esc(T(t))}</li>`).join('');
  }

  const root = document.getElementById('signalFlowRoot');
  if (!root) return;
  let current = 'overview';

  function render() {
    const tabs = [['overview', '總覽'], ...ROUTES.map((r) => [r.id, r.nav]), ['matrix', '對照表']];
    const route = ROUTES.find((r) => r.id === current);
    const content = current === 'matrix' ? matrixTable() : (route ? drawRoute(route) : drawOverview());
    root.innerHTML = `<div class="sf-tabs" role="group" aria-label="${T('音源')}">${
      tabs.map(([id, t]) => `<button type="button" class="sf-tab${id === current ? ' active' : ''}" data-sf="${id}" aria-pressed="${id === current}">${esc(T(t))}</button>`).join('')}</div>`
      + (current === 'matrix' ? '' : `<ul class="sf-legend">${legend()}</ul>`)
      + `<div class="sf-scroll" tabindex="0">${content}</div>${route ? outputTable(route.table) : ''}`;
  }

  root.addEventListener('click', (e) => {
    const btn = e.target.closest('[data-sf]');
    if (!btn) return;
    current = btn.getAttribute('data-sf');
    render();
    root.querySelector(`[data-sf="${current}"]`).focus({ preventScroll: true });
  });
  new MutationObserver(render).observe(document.documentElement, { attributes: true, attributeFilter: ['data-lang'] });
  render();
})();
