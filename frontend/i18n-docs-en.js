/* rooPlayer 說明頁（About）的英文版本
 * index.html 的說明頁各區塊都標了 data-i18n-html="key"；語言選到 English 時，
 * i18n.js 會把這些區塊整段換成下面對應的英文（換回中文時原樣還原）。
 * 這裡的英文與中文內容一段對一段，結構（badge / h4 / ul / strong / code）保持一致。
 */
(function () {
  'use strict';

  const DOC_EN = {
    // ================= 說明頁：各選單操作手冊 =================
    'about.manual.title': `<span class="title-icon">📖</span>
              <h3>Menu Features &amp; User Manual</h3>`,

    'about.manual.intro': `
              rooPlayer combines high-performance Rust + Tauri v2 native architecture with local lossless library management, dedicated rooDSP processing, <span class="win-only">WASAPI Exclusive bit-perfect output, </span>and DLNA network streaming. Key features are summarized below:
            `,

    'about.manual.langnote': `
              <strong>Language &amp; Adaptive Window</strong>: Toggle between Traditional Chinese and English, or Dark and Light themes from the top bar. Window dimensions are constrained to a minimum of 840 × 680 with responsive layout to prevent button collisions.
            `,

    'about.manual.m1': `<div class="manual-item-header">
                  <span class="item-badge">Overview</span>
                  <h4>Home Overview (Overview)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Central music dashboard integrating local files and online streaming:</p>
                  <ul>
                    <li><strong>Library Statistics</strong>: Real-time count of albums, tracks, and Hi-Res formats.</li>
                    <li><strong>Recently Played</strong>: Displays recent listening history with one-click resume.</li>
                    <li><strong>Daily Picks &amp; Spotlight</strong>: Curated audiophile recommendations and artist spotlights refreshed daily.</li>
                  </ul>
                </div>`,

    'about.manual.m2': `<div class="manual-item-header">
                  <span class="item-badge">Browsing</span>
                  <h4>Albums, Artists &amp; Tracks (Library)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Multi-dimensional library browsing with customizable layout:</p>
                  <ul>
                    <li><strong>Sorting</strong>: Sort by date added, title A-Z, artist, release year, or play count.</li>
                    <li><strong>Cover Sizing</strong>: Toggle between small, medium, and large grids with per-page persistence.</li>
                    <li><strong>Clean Metadata</strong>: Elegant presentation of artist, record label, year, and track details.</li>
                  </ul>
                </div>`,

    'about.manual.m3': `<div class="manual-item-header">
                  <span class="item-badge">Favorites</span>
                  <h4>Favorites (Albums / Tracks / Artists)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Personal audiophile favorites library:</p>
                  <ul>
                    <li><strong>One-Click Favoriting</strong>: Click the heart icon (♡) on any album, track, or artist.</li>
                    <li><strong>Quick Playback</strong>: Play all favorites in order or shuffle with one click.</li>
                    <li><strong>Backup &amp; Migration</strong>: Export favorites or import them with lossless de-duplication.</li>
                  </ul>
                </div>`,

    'about.manual.m4': `<div class="manual-item-header">
                  <span class="item-badge" style="background: rgba(139, 92, 246, 0.16); color: #a78bfa; border: 1px solid rgba(139, 92, 246, 0.35);">Playlists</span>
                  <h4>Playlists (Create / Edit / Import)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Organize and customize track playback order:</p>
                  <ul>
                    <li><strong>Save &amp; Create</strong>: Save the current playback queue into a named playlist or create a blank one.</li>
                    <li><strong>Track Reordering</strong>: Move tracks up/down, remove individual songs, or rename playlists.</li>
                    <li><strong>Import &amp; Export</strong>: Full support for <code>.m3u</code>, <code>.m3u8</code>, and <code>.json</code> formats.</li>
                  </ul>
                </div>`,

    'about.manual.m5': `<div class="manual-item-header">
                  <span class="item-badge" style="background: rgba(0, 229, 255, 0.15); color: #00e5ff; border: 1px solid rgba(0, 229, 255, 0.3);">Hi-Res Streaming</span>
                  <h4>TIDAL Streaming Explorer (TIDAL Hi-Res)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Direct integration with master-quality TIDAL Hi-Res MAX streaming:</p>
                  <ul>
                    <li><strong>Audiophile Picks</strong>: Filter reference albums, vocals, classical, and jazz in one tap.</li>
                    <li><strong>New Releases &amp; Mixes</strong>: Stream latest high-dynamic releases and official playlists.</li>
                    <li><strong>Cloud Sync &amp; Library Integration</strong>: Sync TIDAL favorites or add online albums directly to local library.</li>
                  </ul>
                </div>`,

    'about.manual.m6': `<div class="manual-item-header">
                  <span class="item-badge" style="background: rgba(37, 213, 255, 0.15); color: #25d5ff; border: 1px solid rgba(37, 213, 255, 0.3);">Online Streaming</span>
                  <h4>KKBOX Streaming Center (KKBOX)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Streamlined access to Mandarin and global pop catalogs:</p>
                  <ul>
                    <li><strong>Live Charts</strong>: Real-time charts across Mandarin, Western, Asian pop, rock, and jazz.</li>
                    <li><strong>Featured &amp; New Releases</strong>: Curated mood playlists and trending hits.</li>
                    <li><strong>Chart Playback &amp; Search</strong>: One-click chart playback, queue integration, and live search.</li>
                  </ul>
                </div>`,

    'about.manual.m7': `<div class="manual-item-header">
                  <span class="item-badge">Storage &amp; Maintenance</span>
                  <h4>Storage &amp; Database Maintenance</h4>
                </div>
                <div class="manual-item-body">
                  <p>Local folder indexing and database backup:</p>
                  <ul>
                    <li><strong>Fast Scanning</strong>: High-speed metadata and artwork extraction for FLAC, WAV, DSF, and DFF.</li>
                    <li><strong>Read-Only Safety</strong>: Scans audio files in read-only mode without modifying original files.</li>
                    <li><strong>Backup &amp; Restore</strong>: Export library data and favorites as JSON with smart de-duplication on import.</li>
                  </ul>
                </div>`,

    'about.manual.m8': `<div class="manual-item-header">
                  <span class="item-badge" style="background: rgba(168, 85, 247, 0.15); color: #c084fc; border: 1px solid rgba(168, 85, 247, 0.35);">Dedicated DSP Processor</span>
                  <h4>Dedicated rooDSP Processor (rooDSP)</h4>
                </div>
                <div class="manual-item-body">
                  <p>Full-page audiophile DSP tuning environment with preset management:</p>
                  <ul>
                    <li><strong>Headroom Management</strong>: Set 0 to -24dB pre-attenuation to prevent clipping distortion with built-in clip indicator.</li>
                    <li><strong>Sample Rate Conversion (SRC)</strong>:
                      <br>• <strong>PCM Upsampling</strong>: 2x/4x integer upsampling with high-grade FIR filter phases (Pure-Flat, Linear/Minimum phase, Gaussian, PS-EXT2 with up to -180dB stopband attenuation).
                      <br>• <strong>1-bit DSD Modulation</strong>: 2nd, 5th, and 7th-order resonant noise-shaping Delta-Sigma modulators (DSD64 to DSD512).
                    </li>
                    <li><strong>Crossfeed</strong>: Blends stereo channels to alleviate headphone "in-head" effect and recreate a natural frontal soundstage.</li>
                    <li><strong>Parametric EQ (PEQ)</strong>: Interactive drag-and-drop curve editor with multi-band biquads and 6 named user preset slots.</li>
                    <li><strong>Convolution (IR)</strong>: Load room correction or headphone impulse-response WAVs with 64-bit floating partitioned FFT.</li>
                    <li><strong>Ultrasonic Protection</strong>: Optional 30k / 40k low-pass that removes ultrasonic content from hi-res sources. Off by default; bypassed for 44.1k / 48k sources.</li>
                  </ul>
                </div>`,

    'about.manual.m9': `<div class="manual-item-header">
                  <span class="item-badge">Output &amp; Signal Path</span>
                  <h4>Signal Path &amp; Audio Zones</h4>
                </div>
                <div class="manual-item-body">
                  <p>Audiophile bit-perfect delivery and network streaming:</p>
                  <ul>
                    <li><strong>Signal Path</strong>: Click the purple status dot to inspect the live chain ("Source ➔ Decoder ➔ DSP ➔ Output") with Bit-Perfect verification.</li>
                    <li class="win-only"><strong>WASAPI Exclusive Mode</strong>: Bypasses the Windows mixer with a dedicated thread directly to the USB DAC for pure bit-perfect playback.</li>
                    <li><strong>DLNA / UPnP Streaming</strong>: Auto-discover or probe LAN network streamers (Eversolo, WiIM, Linn, etc.) with lossless PCM and DSF pass-through.</li>
                    <li><strong>Progressive Flow Control</strong>: Multi-core parallel generation streams audio on the fly with instant start and buffer clearing on track changes.</li>
                  </ul>
                </div>`,

    'about.manual.m10': `<div class="manual-item-header">
                  <span class="item-badge">Smart Search</span>
                  <h4>Global Real-Time Search</h4>
                </div>
                <div class="manual-item-body">
                  <p>Instant millisecond search across libraries:</p>
                  <ul>
                    <li><strong>Unified Search</strong>: Query local library and online catalogs (TIDAL / KKBOX) simultaneously.</li>
                    <li><strong>Filter Tabs</strong>: Quickly switch between All, Local, and Streaming results.</li>
                  </ul>
                </div>`,

    'about.manual.m11': `<div class="manual-item-header">
                  <span class="item-badge">Playback Experience</span>
                  <h4>Player Controls &amp; Adaptive UI</h4>
                </div>
                <div class="manual-item-body">
                  <p>Immersive audiophile player and responsive window layout:</p>
                  <ul>
                    <li><strong>Audiophile Bottom Bar</strong>: Full playback controls, repeat/shuffle modes, volume slider, and live Hi-Res format badge.</li>
                    <li><strong>Full-Screen Now Playing</strong>: Click cover art to open full-screen view featuring synced lyrics, large album artwork, album info, and tracklist.</li>
                    <li><strong>840 × 680 Window Protection</strong>: Minimum window boundary locked to 840 × 680 with responsive element layout to eliminate button collisions.</li>
                    <li><strong>Smart Resume</strong>: Automatically restores the last played track upon launch.</li>
                  </ul>
                </div>`,

    // ================= 使用授權範圍 =================
    'about.license.title': `<span class="title-icon">📜</span>
              <h3>License &amp; Scope of Use</h3>`,

    'about.license.b1': `<h4>1. Personal and Non-Commercial Use</h4>
                <p>
                  rooPlayer is developed in the spirit of the MIT license, for personal music lovers and audiophiles to play audio, manage master digital files, and run digital signal processing (DSP) on a personal computer or home network.
                </p>`,

    'about.license.b2': `<h4>2. Third-Party Components &amp; Open-Source Notices</h4>
                <p>This software combines industry-standard open-source technologies with proprietary native modules:</p>
                <ul>
                  <li><strong>Rust + Tauri v2</strong>: Modern native runtime delivering ultra-low memory footprint and 0% idle CPU usage.</li>
                  <li class="win-only"><strong>WASAPI Exclusive (cpal / windows-rs)</strong>: Low-level Windows audio exclusive mode for bit-perfect output.</li>
                  <li><strong>rooDSP Native Kernel (Rust)</strong>: 64-bit floating polyphase FIR upsampler, Crossfeed, PEQ biquad chain, partitioned FFT convolution (IR), and 1-bit Delta-Sigma DSD modulators.</li>
                  <li><strong>@wasm-audio-decoders/flac</strong>: High-performance pure-local WebAssembly FLAC decoding.</li>
                  <li><strong>music-metadata</strong>: Audio header parsing and master metadata extraction.</li>
                </ul>`,

    'about.license.b3': `<h4>3. Streaming Platform API Terms</h4>
                <p>
                  The online catalog features use the public interfaces of KKBOX Open API and TIDAL. All track rights, cover images, and preview clips remain the property of the platforms and record labels. This program does not decrypt or record DRM-protected audio without authorization.
                </p>`,

    // ================= 免責聲明 =================
    'about.disclaimer.title': `<span class="title-icon">⚖️</span>
              <h3>Disclaimer</h3>`,

    'about.disclaimer.b1': `<h4>1. Audio Hardware Output &amp; Volume Protection</h4>
                <p>
                  High sample rates (such as 384 kHz, DSD256, DSD512) produce wide frequency response and high-frequency energy. Before switching upsampling mode or changing DAC settings, <strong>please set amplifier volume to a safe level</strong> to prevent damage to equipment or hearing caused by transient spikes.
                </p>`,

    'about.disclaimer.b2': `<h4>2. Safety of Local Audio Files</h4>
                <p>
                  rooPlayer reads your original lossless audio files in <strong>read-only</strong> mode. Removing folders from the database only deletes internal index caches; no audio file on disk is modified or deleted.
                </p>`,

    'about.disclaimer.b3': `<h4>3. Software Provided AS-IS</h4>
                <p>
                  This software is provided “as is”, without any express or implied warranty, including but not limited to fitness for a particular purpose or error-free operation.
                </p>`,

    // ================= 核心技術與發燒音訊規格 =================
    'about.tech.title': `<span class="title-icon">⚙️</span>
              <h3>Core Technology &amp; Audiophile Specifications</h3>`,

    'about.tech.s1': `<span class="spec-label">Supported Audio Formats</span>
                <span class="spec-value">FLAC (24/192), WAV (32-bit Float), AIFF, DSF (DSD64/128/256/512), DFF, MP3, M4A, AAC, OGG</span>`,

    'about.tech.s2': `<span class="spec-label">PCM Upsampling Engine</span>
                <span class="spec-value">Proprietary 64-bit floating rooUpscaler polyphase FIR &amp; Partitioned FFT convolution core: 2x–16x integer upsampling, 96k–768k DXD; 11 filters including Sinc-2M, Sinc-1M, Apod-3, Gauss-XL, and Gauss-L (residue above 22.05 kHz as low as -255 dB)</span>`,

    'about.tech.s3': `<span class="spec-label">DSD Modulator</span>
                <span class="spec-value">7 rooUpscaler 1-bit modulators: SDM-5/7, EC-5/7, EC-5/7 Ultra, and Trellis-7 M8 (DSD64 to DSD512, SNR up to 232.4 dB)</span>`,

    'about.tech.s4': `<span class="spec-label">Dedicated rooDSP</span>
                <span class="spec-value">Radio Enhancer (FM pilot notch &amp; harmonic BWE), Analog Character (Vinyl / Open-Reel / Cassette with toggleable noise &amp; wow/flutter), Crossfeed, 6-band PEQ (6 preset slots), Convolution (IR), headroom (-12–0 dB), 30k/40k ultrasonic filter (optional)</span>`,

    'about.tech.s5': `<span class="spec-label">Audio Output Architecture</span>
                <span class="spec-value"><span class="win-only">WASAPI Exclusive Mode, native ASIO output, </span>DLNA / UPnP MediaRenderer (progressive HTTP streaming with native DSF pass-through), AirPlay<span class="win-only"> &amp; Spotify Connect</span> receiver streaming</span>`,

    'about.tech.s6': `<span class="spec-label">Local Database</span>
                <span class="spec-value">High-speed JSON index cache, multi-level path/metadata de-duplication, full favorites and play-count synchronization</span>`,

    'about.tech.s7': `<span class="spec-label">Window &amp; Runtime Architecture</span>
                <span class="spec-value">Rust + Tauri v2 native window, 840×680 adaptive boundary protection, Dark/Light high-contrast themes, seamless bilingual switching</span>`,

    'about.filter_report': `<div class="about-card-title">
              <span class="title-icon">🔬</span>
              <h3>DSP Core Algorithm Benchmark Validation &amp; Audiophile Synergy Guide</h3>
            </div>
            <div class="manual-item-body" style="font-size: 13px; line-height: 1.7; color: var(--text-sub);">
              <p>
                In rooPlayer's bit-perfect digital audio processing chain, two defensive layers form an uncompromised high-fidelity barrier, with an optional ultrasonic filter:
                <br>• <strong>First Line of Defense (SRC Filter)</strong>: Accurately eliminates ultrasonic spectral images during polyphase oversampling, eliminating aliasing fold-back.
                <br>• <strong>Second Line of Defense (Sigma-Delta Modulator)</strong>: Utilizes 5th-order (CRFB) or 7th-order (CLANS) multi-feedback noise shaping to push 1-bit quantization noise into ultra-high frequencies.
                <br>• <strong>Ultrasonic Filter (optional, off by default)</strong>: Removes ultrasonic content already present in hi-res source files, before upsampling and modulation. It does not remove the quantization noise that Sigma-Delta modulation adds afterwards; the DAC's analog filter handles that.
              </p>

              <!-- Section 1: 11 Core rooUpscaler SRC Filters: Principles, Sonic Character & Benchmarks -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">1. rooUpscaler 11 Core Sample Rate Conversion (SRC) Filters: Principles, Sonic Character &amp; Benchmarks</h4>
              <p style="font-size: 12.5px; margin-bottom: 8px;">
                <code>rooUpscaler</code> combines four foundational orthogonal profiles (<strong>Frequency Roll-off</strong> &times; <strong>Phase Profile</strong>) with seven flagship long-tap linear-phase filters, each tuned with a distinct sonic signature:
                <br>• <strong>Kaiser-Lin</strong>: Kaiser-window linear-phase FIR (&beta; &approx; 14.47, A<sub>s</sub> &ge; 140 dB), dead-flat 0–20 kHz with absolute zero phase distortion. <strong>Sonic Character</strong>: Neutral, transparent, wide soundstage with surgical imaging—ideal for reference monitoring and orchestral works.
                <br>• <strong>Kaiser-Min</strong>: Kaiser-window minimum-phase FIR with only 0.08 ms of pre-ringing. <strong>Sonic Character</strong>: Explosive transient snap on drums and plucked strings, tight punchy bass, and focused front-to-back impact.
                <br>• <strong>Spline-Lin</strong>: Smooth Gaussian-roll-off linear-phase FIR cutting ringing duration by about 55%. <strong>Sonic Character</strong>: Silky treble, relaxed natural harmonics, zero digital glare, and an airy, effortless hall presence.
                <br>• <strong>Spline-Min</strong>: Very short pre-ringing (0.06 ms) plus short post-ringing aligned with psychoacoustic masking. <strong>Sonic Character</strong>: Warm, organic, fatigue-free analog character reminiscent of classic vinyl—superb for vocals and jazz.
                <br>• <strong>Gauss-S</strong>: Short-transient pure Gaussian polyphase linear-phase filter tailored for 88.2/96/192 kHz hi-res masters. <strong>Sonic Character</strong>: Ultra-short natural ringing, agile micro-dynamics, and light, open airiness.
                <br>• <strong>Gauss-L</strong>: Pure Gaussian window (&sigma; = 0.17L) with 449 input taps, flat through 20 kHz, -166.6 dB at Nyquist, and smooth ringing envelope with no sharp truncation edges. <strong>Sonic Character</strong>: Versatile all-rounder balancing high resolution with lush vocals and a spacious 3D stage.
                <br>• <strong>Gauss-XL</strong>: Ultra-long apodizing Gaussian linear-phase filter (<strong>16,385 taps</strong> at 4x / <strong>65,537 taps</strong> at 16x), flat to 21 kHz and -253.5 dB by 21.6 kHz. <strong>Sonic Character</strong>: Pairs Gaussian smoothness with deep apodizing cleanup of early-CD harshness for a refined, velvety presentation.
                <br>• <strong>Apod-2</strong>: 1,281-tap extended apodizing brickwall (A<sub>s</sub> = 175 dB), flat to 20.8 kHz (0.000 dB) and -183.0 dB right at Nyquist. <strong>Sonic Character</strong>: High micro-detail density, crisp articulation, and crystal-clear spatial layering.
                <br>• <strong>Apod-3</strong>: Ultra-long steep apodizing brickwall (<strong>16,385 taps</strong> at 4x / <strong>65,537 taps</strong> at 16x, A<sub>s</sub> = 195 dB) via 16k-pt Partitioned FFT (<strong>7.65 ms/s at 4x</strong>). Flat to <strong>21.00 kHz</strong>, plunging to <strong>-210.2 dB by 21.60 kHz</strong> (-227.3 dB at 22.05 kHz). <strong>Sonic Character</strong>: Rescues 1980s/1990s CD masters by erasing legacy ADC pre-ringing and digital grain for a silky, pitch-black background.
                <br>• <strong>Sinc-1M</strong>: <strong>Partitioned FFT Polyphase Convolution</strong> with 65,535 taps/phase (<strong>1,048,545 taps</strong> at 16x), flat to 22.02 kHz and -191.0 dB at 22.05 kHz (17.0 ms/s at 4x). <strong>Sonic Character</strong>: Pinpoint imaging, cavernous hall decay, and dramatic instrument separation.
                <br>• <strong>Sinc-2M</strong>: 262,144-pt <strong>Partitioned FFT Overlap-Save Polyphase Convolution</strong> with <strong>131,071 taps/phase</strong> (<strong>2,097,121 taps</strong> at 16x), flat to <strong>22.03 kHz</strong> and <strong>-196.0 dB</strong> at 22.05 kHz (14.0 ms/s at 4x). <strong>Sonic Character</strong>: Flagship reference brickwall delivering holographic 3D soundstage depth and lifelike room envelopment.
              </p>

              <!-- Tables 1-1 and 1-2: Frequency Response and Ringing -->
              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 1-1: Measured Frequency Response (44.1 kHz input, 4x upsampling to 176.4 kHz, impulse-response FFT)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">SRC Filter</th>
                      <th style="padding: 8px 10px;">18 kHz</th>
                      <th style="padding: 8px 10px;">20 kHz</th>
                      <th style="padding: 8px 10px;">21 kHz</th>
                      <th style="padding: 8px 10px;">22.05 kHz (Nyquist)</th>
                      <th style="padding: 8px 10px;">24 kHz</th>
                      <th style="padding: 8px 10px;">30 kHz</th>
                      <th style="padding: 8px 10px;">Highest residue above 22.05 kHz</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Kaiser-Lin</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-5.373 dB</td>
                      <td style="padding: 8px 10px;">-142.6 dB</td>
                      <td style="padding: 8px 10px;">-150.7 dB</td>
                      <td style="padding: 8px 10px;">-160.5 dB</td>
                      <td style="padding: 8px 10px;">-141.2 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Kaiser-Min</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-5.373 dB</td>
                      <td style="padding: 8px 10px;">-142.4 dB</td>
                      <td style="padding: 8px 10px;">-152.3 dB</td>
                      <td style="padding: 8px 10px;">-163.4 dB</td>
                      <td style="padding: 8px 10px;">-141.1 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Spline-Lin</td>
                      <td style="padding: 8px 10px;">-0.016 dB</td>
                      <td style="padding: 8px 10px;">-7.902 dB</td>
                      <td style="padding: 8px 10px;">-29.8 dB</td>
                      <td style="padding: 8px 10px;">-77.6 dB</td>
                      <td style="padding: 8px 10px;">-73.4 dB</td>
                      <td style="padding: 8px 10px;">-84.7 dB</td>
                      <td style="padding: 8px 10px;">-70.5 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Spline-Min</td>
                      <td style="padding: 8px 10px;">-0.016 dB</td>
                      <td style="padding: 8px 10px;">-7.902 dB</td>
                      <td style="padding: 8px 10px;">-29.8 dB</td>
                      <td style="padding: 8px 10px;">-77.1 dB</td>
                      <td style="padding: 8px 10px;">-73.5 dB</td>
                      <td style="padding: 8px 10px;">-87.7 dB</td>
                      <td style="padding: 8px 10px;">-70.4 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Gauss-S</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-4.919 dB</td>
                      <td style="padding: 8px 10px;">-42.4 dB</td>
                      <td style="padding: 8px 10px;">-137.9 dB</td>
                      <td style="padding: 8px 10px;">-166.1 dB</td>
                      <td style="padding: 8px 10px;">-180.1 dB</td>
                      <td style="padding: 8px 10px;">-137.9 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Gauss-L</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-6.339 dB</td>
                      <td style="padding: 8px 10px;">-166.6 dB</td>
                      <td style="padding: 8px 10px;">-210.8 dB</td>
                      <td style="padding: 8px 10px;">-217.8 dB</td>
                      <td style="padding: 8px 10px;">-166.6 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Gauss-XL</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-268.3 dB</td>
                      <td style="padding: 8px 10px;">-267.3 dB</td>
                      <td style="padding: 8px 10px;">-281.1 dB</td>
                      <td style="padding: 8px 10px;">-255.1 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Apod-2</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-183.0 dB</td>
                      <td style="padding: 8px 10px;">-204.9 dB</td>
                      <td style="padding: 8px 10px;">-209.0 dB</td>
                      <td style="padding: 8px 10px;">-182.6 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Apod-3</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-227.3 dB</td>
                      <td style="padding: 8px 10px;">-229.6 dB</td>
                      <td style="padding: 8px 10px;">-235.5 dB</td>
                      <td style="padding: 8px 10px;">-214.4 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Sinc-1M</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-191.0 dB</td>
                      <td style="padding: 8px 10px;">-226.7 dB</td>
                      <td style="padding: 8px 10px;">-237.2 dB</td>
                      <td style="padding: 8px 10px;">-191.0 dB</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Sinc-2M</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">0.000 dB</td>
                      <td style="padding: 8px 10px;">-196.0 dB</td>
                      <td style="padding: 8px 10px;">-240.8 dB</td>
                      <td style="padding: 8px 10px;">-254.6 dB</td>
                      <td style="padding: 8px 10px;">-196.0 dB</td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 1-2: Measured Roll-off Points and Ringing Length (same conditions; ringing is the time above -60 dB before and after the main peak)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">SRC Filter</th>
                      <th style="padding: 8px 10px;">-0.1 dB point</th>
                      <th style="padding: 8px 10px;">-3 dB point</th>
                      <th style="padding: 8px 10px;">-100 dB point</th>
                      <th style="padding: 8px 10px;">Pre-ringing</th>
                      <th style="padding: 8px 10px;">Post-ringing</th>
                      <th style="padding: 8px 10px;">Phase</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Kaiser-Lin</td>
                      <td style="padding: 8px 10px;">20,519 Hz</td>
                      <td style="padding: 8px 10px;">20,896 Hz</td>
                      <td style="padding: 8px 10px;">21,840 Hz</td>
                      <td style="padding: 8px 10px;">1.247 ms</td>
                      <td style="padding: 8px 10px;">1.247 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Kaiser-Min</td>
                      <td style="padding: 8px 10px;">20,519 Hz</td>
                      <td style="padding: 8px 10px;">20,896 Hz</td>
                      <td style="padding: 8px 10px;">21,840 Hz</td>
                      <td style="padding: 8px 10px;">0.079 ms</td>
                      <td style="padding: 8px 10px;">2.925 ms</td>
                      <td style="padding: 8px 10px;">Minimum phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Spline-Lin</td>
                      <td style="padding: 8px 10px;">18,409 Hz</td>
                      <td style="padding: 8px 10px;">19,501 Hz</td>
                      <td style="padding: 8px 10px;">21,980 Hz</td>
                      <td style="padding: 8px 10px;">0.567 ms</td>
                      <td style="padding: 8px 10px;">0.567 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Spline-Min</td>
                      <td style="padding: 8px 10px;">18,409 Hz</td>
                      <td style="padding: 8px 10px;">19,501 Hz</td>
                      <td style="padding: 8px 10px;">22,375 Hz</td>
                      <td style="padding: 8px 10px;">0.062 ms</td>
                      <td style="padding: 8px 10px;">0.947 ms</td>
                      <td style="padding: 8px 10px;">Minimum phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Gauss-S</td>
                      <td style="padding: 8px 10px;">19,190 Hz</td>
                      <td style="padding: 8px 10px;">19,855 Hz</td>
                      <td style="padding: 8px 10px;">21,707 Hz</td>
                      <td style="padding: 8px 10px;">0.862 ms</td>
                      <td style="padding: 8px 10px;">0.862 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Gauss-L</td>
                      <td style="padding: 8px 10px;">20,572 Hz</td>
                      <td style="padding: 8px 10px;">20,891 Hz</td>
                      <td style="padding: 8px 10px;">21,778 Hz</td>
                      <td style="padding: 8px 10px;">1.536 ms</td>
                      <td style="padding: 8px 10px;">1.536 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Gauss-XL</td>
                      <td style="padding: 8px 10px;">21,248 Hz</td>
                      <td style="padding: 8px 10px;">21,288 Hz</td>
                      <td style="padding: 8px 10px;">21,399 Hz</td>
                      <td style="padding: 8px 10px;">5.363 ms</td>
                      <td style="padding: 8px 10px;">5.363 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Apod-2</td>
                      <td style="padding: 8px 10px;">21,395 Hz</td>
                      <td style="padding: 8px 10px;">21,473 Hz</td>
                      <td style="padding: 8px 10px;">21,673 Hz</td>
                      <td style="padding: 8px 10px;">3.872 ms</td>
                      <td style="padding: 8px 10px;">3.872 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Apod-3</td>
                      <td style="padding: 8px 10px;">21,222 Hz</td>
                      <td style="padding: 8px 10px;">21,248 Hz</td>
                      <td style="padding: 8px 10px;">21,315 Hz</td>
                      <td style="padding: 8px 10px;">6.173 ms</td>
                      <td style="padding: 8px 10px;">6.173 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Sinc-1M</td>
                      <td style="padding: 8px 10px;">22,022 Hz</td>
                      <td style="padding: 8px 10px;">22,023 Hz</td>
                      <td style="padding: 8px 10px;">22,027 Hz</td>
                      <td style="padding: 8px 10px;">6.774 ms</td>
                      <td style="padding: 8px 10px;">6.774 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Sinc-2M</td>
                      <td style="padding: 8px 10px;">22,036 Hz</td>
                      <td style="padding: 8px 10px;">22,037 Hz</td>
                      <td style="padding: 8px 10px;">22,039 Hz</td>
                      <td style="padding: 8px 10px;">7.069 ms</td>
                      <td style="padding: 8px 10px;">7.069 ms</td>
                      <td style="padding: 8px 10px;">Linear phase</td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <!-- Section 2: rooUpscaler 7 DSD Modulators: Sonic Character & Benchmarks -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">2. rooUpscaler 7 DSD Modulators: Sonic Character &amp; Benchmarks (DSD64 ~ DSD512)</h4>
              <p style="font-size: 12.5px; margin-bottom: 8px;">
                rooPlayer features a pure 64-bit floating-point <strong>Three-Stage Polyphase Anti-Imaging Sigma-Delta Architecture</strong>: <strong>Stage 1</strong> upsamples to 352.8 kHz via the selected FIR / Partitioned FFT filter &rarr; <strong>Stage 1B</strong> upsamples 4x to <strong>1.4112 MHz</strong> via an <strong>AVX2 4-phase 16-tap Kaiser Anti-Imaging FIR</strong> (0.00000 dB flat 0–50 kHz, -135.44 dB image suppression) &rarr; <strong>Stage 2</strong> feeds parallel AVX2 modulators into native DSD rates:
                <br>• <strong>SDM-5</strong>: 5th-order CRFB modulator (H<sub>&infin;</sub> = 1.55), ultra-low CPU load (3.7x real-time at DSD512). <strong>Sonic Character</strong>: Warm, full-bodied midrange with inviting analog musicality.
                <br>• <strong>SDM-7</strong>: 7th-order CLANS modulator (H<sub>&infin;</sub> = 1.50, <strong>52.6 dB/oct</strong> noise-shaping slope). <strong>Sonic Character</strong>: Pitch-black background, crisp micro-dynamics, and expanded soundstage width.
                <br>• <strong>EC-5</strong>: High-gain 5th-order NTF (H<sub>&infin;</sub> = 1.88) with AVX2 M=4 / L=32 Trellis error compensation (20–50 kHz noise 12.6 to 12.7 dB below SDM-5 at DSD64 to DSD256). <strong>Sonic Character</strong>: Preserves 5th-order warmth while markedly improving treble clarity and tonal density.
                <br>• <strong>EC-5 Ultra</strong>: 5th-order Trellis with stronger noise shaping (H<sub>&infin;</sub> = 1.86) that also weighs the integrator states when it chooses a path, so it stays more stable than EC-5 at full scale. Audio-band noise is about 4 dB below EC-5 at every rate (<strong>200.8 dB SNR</strong> at DSD256). <strong>Sonic Character</strong>: Smooth, musical 5th-order tone with a lower noise floor.
                <br>• <strong>EC-7</strong>: High-gain 7th-order NTF (H<sub>&infin;</sub> = 1.78) with 4-wide AVX2 M=4 / L=32 Trellis (232.3 dB SNR at DSD256). <strong>Sonic Character</strong>: Ultra-pure transparency with lifelike room reverberation and micro-detail.
                <br>• <strong>EC-7 Ultra</strong>: Flagship 7th-order Trellis with stronger noise shaping (H<sub>&infin;</sub> = 1.85) and the same path selection as EC-5 Ultra. Audio-band noise is about 4 dB below EC-7 at every rate (<strong>205.9 dB SNR</strong> at DSD128). At DSD64 its 50–100 kHz noise is about 6 dB above EC-7. <strong>Sonic Character</strong>: Maximum resolution and the deepest soundstage, best at DSD128 and above.
                <br>• <strong>Trellis-7 M8</strong>: 7th-order dual-band asymmetric resonator with AVX2 dual <strong>M=8 / L=64 8-path look-ahead Trellis</strong> (DSD64–DSD256). <strong>Sonic Character</strong>: Deepest look-ahead optimization for the lowest switching noise, supreme low-level linearity, and tactile, holographic air.
              </p>

              <!-- Tables 2-1 and 2-2: DSD Modulators and DSD Headroom -->
              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 2-1: Measurements of the 7 DSD Modulators (44.1 kHz source, 1 kHz at -6 dBFS, Kaiser-Lin, HP-Gauss dither, full playback path)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">Rate</th>
                      <th style="padding: 8px 10px;">Modulator</th>
                      <th style="padding: 8px 10px;">SNR (20 Hz–20 kHz)</th>
                      <th style="padding: 8px 10px;">THD</th>
                      <th style="padding: 8px 10px;">20–50 kHz noise</th>
                      <th style="padding: 8px 10px;">Silence noise (20 Hz–20 kHz)</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td rowspan="7" style="padding: 8px 10px; font-weight: 600; color: var(--text-main); vertical-align: top;">DSD64<br>(2.82 MHz)</td>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-5</td>
                      <td style="padding: 8px 10px;">116.2 dB</td>
                      <td style="padding: 8px 10px;">-136.0 dB</td>
                      <td style="padding: 8px 10px;">-57.9 dB</td>
                      <td style="padding: 8px 10px;">-134.9 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-7</td>
                      <td style="padding: 8px 10px;">135.2 dB</td>
                      <td style="padding: 8px 10px;">-155.9 dB</td>
                      <td style="padding: 8px 10px;">-51.3 dB</td>
                      <td style="padding: 8px 10px;">-153.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5</td>
                      <td style="padding: 8px 10px;">130.3 dB</td>
                      <td style="padding: 8px 10px;">-153.4 dB</td>
                      <td style="padding: 8px 10px;">-70.6 dB</td>
                      <td style="padding: 8px 10px;">-143.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5 Ultra</td>
                      <td style="padding: 8px 10px;">134.5 dB</td>
                      <td style="padding: 8px 10px;">-155.1 dB</td>
                      <td style="padding: 8px 10px;">-73.2 dB</td>
                      <td style="padding: 8px 10px;">-146.9 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7</td>
                      <td style="padding: 8px 10px;">156.6 dB</td>
                      <td style="padding: 8px 10px;">-180.3 dB</td>
                      <td style="padding: 8px 10px;">-71.2 dB</td>
                      <td style="padding: 8px 10px;">-169.8 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7 Ultra</td>
                      <td style="padding: 8px 10px;">161.1 dB</td>
                      <td style="padding: 8px 10px;">-185.3 dB</td>
                      <td style="padding: 8px 10px;">-71.5 dB</td>
                      <td style="padding: 8px 10px;">-174.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Trellis-7 M8</td>
                      <td style="padding: 8px 10px;">160.7 dB</td>
                      <td style="padding: 8px 10px;">-184.1 dB</td>
                      <td style="padding: 8px 10px;">-75.6 dB</td>
                      <td style="padding: 8px 10px;">-174.0 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td rowspan="7" style="padding: 8px 10px; font-weight: 600; color: var(--text-main); vertical-align: top;">DSD128<br>(5.64 MHz)</td>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-5</td>
                      <td style="padding: 8px 10px;">149.2 dB</td>
                      <td style="padding: 8px 10px;">-168.5 dB</td>
                      <td style="padding: 8px 10px;">-91.0 dB</td>
                      <td style="padding: 8px 10px;">-167.7 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-7</td>
                      <td style="padding: 8px 10px;">180.5 dB</td>
                      <td style="padding: 8px 10px;">-197.9 dB</td>
                      <td style="padding: 8px 10px;">-96.3 dB</td>
                      <td style="padding: 8px 10px;">-198.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5</td>
                      <td style="padding: 8px 10px;">163.3 dB</td>
                      <td style="padding: 8px 10px;">-185.8 dB</td>
                      <td style="padding: 8px 10px;">-103.7 dB</td>
                      <td style="padding: 8px 10px;">-175.7 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5 Ultra</td>
                      <td style="padding: 8px 10px;">167.6 dB</td>
                      <td style="padding: 8px 10px;">-190.7 dB</td>
                      <td style="padding: 8px 10px;">-107.7 dB</td>
                      <td style="padding: 8px 10px;">-180.2 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7</td>
                      <td style="padding: 8px 10px;">201.8 dB</td>
                      <td style="padding: 8px 10px;">-226.1 dB</td>
                      <td style="padding: 8px 10px;">-116.1 dB</td>
                      <td style="padding: 8px 10px;">-214.8 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7 Ultra</td>
                      <td style="padding: 8px 10px;">205.9 dB</td>
                      <td style="padding: 8px 10px;">-229.5 dB</td>
                      <td style="padding: 8px 10px;">-119.7 dB</td>
                      <td style="padding: 8px 10px;">-219.3 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Trellis-7 M8</td>
                      <td style="padding: 8px 10px;">195.1 dB</td>
                      <td style="padding: 8px 10px;">-219.9 dB</td>
                      <td style="padding: 8px 10px;">-122.0 dB</td>
                      <td style="padding: 8px 10px;">-208.7 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td rowspan="7" style="padding: 8px 10px; font-weight: 600; color: var(--text-main); vertical-align: top;">DSD256<br>(11.29 MHz)</td>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-5</td>
                      <td style="padding: 8px 10px;">182.4 dB</td>
                      <td style="padding: 8px 10px;">-202.2 dB</td>
                      <td style="padding: 8px 10px;">-124.0 dB</td>
                      <td style="padding: 8px 10px;">-200.7 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-7</td>
                      <td style="padding: 8px 10px;">224.7 dB</td>
                      <td style="padding: 8px 10px;">-243.7 dB</td>
                      <td style="padding: 8px 10px;">-141.3 dB</td>
                      <td style="padding: 8px 10px;">-243.7 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5</td>
                      <td style="padding: 8px 10px;">196.5 dB</td>
                      <td style="padding: 8px 10px;">-218.3 dB</td>
                      <td style="padding: 8px 10px;">-136.6 dB</td>
                      <td style="padding: 8px 10px;">-208.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5 Ultra</td>
                      <td style="padding: 8px 10px;">200.8 dB</td>
                      <td style="padding: 8px 10px;">-223.9 dB</td>
                      <td style="padding: 8px 10px;">-141.0 dB</td>
                      <td style="padding: 8px 10px;">-213.2 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7</td>
                      <td style="padding: 8px 10px;">232.3 dB</td>
                      <td style="padding: 8px 10px;">-270.2 dB</td>
                      <td style="padding: 8px 10px;">-160.0 dB</td>
                      <td style="padding: 8px 10px;">-259.9 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7 Ultra</td>
                      <td style="padding: 8px 10px;">232.3 dB</td>
                      <td style="padding: 8px 10px;">-272.3 dB</td>
                      <td style="padding: 8px 10px;">-162.7 dB</td>
                      <td style="padding: 8px 10px;">-264.3 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Trellis-7 M8</td>
                      <td style="padding: 8px 10px;">229.2 dB</td>
                      <td style="padding: 8px 10px;">-257.1 dB</td>
                      <td style="padding: 8px 10px;">-164.5 dB</td>
                      <td style="padding: 8px 10px;">-245.4 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td rowspan="6" style="padding: 8px 10px; font-weight: 600; color: var(--text-main); vertical-align: top;">DSD512<br>(22.58 MHz)</td>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-5</td>
                      <td style="padding: 8px 10px;">215.5 dB</td>
                      <td style="padding: 8px 10px;">-233.5 dB</td>
                      <td style="padding: 8px 10px;">-156.6 dB</td>
                      <td style="padding: 8px 10px;">-234.1 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">SDM-7</td>
                      <td style="padding: 8px 10px;">232.4 dB</td>
                      <td style="padding: 8px 10px;">-277.5 dB</td>
                      <td style="padding: 8px 10px;">-165.9 dB</td>
                      <td style="padding: 8px 10px;">-288.7 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5</td>
                      <td style="padding: 8px 10px;">227.9 dB</td>
                      <td style="padding: 8px 10px;">-252.4 dB</td>
                      <td style="padding: 8px 10px;">-164.4 dB</td>
                      <td style="padding: 8px 10px;">-241.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-5 Ultra</td>
                      <td style="padding: 8px 10px;">230.0 dB</td>
                      <td style="padding: 8px 10px;">-255.4 dB</td>
                      <td style="padding: 8px 10px;">-165.3 dB</td>
                      <td style="padding: 8px 10px;">-246.4 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7</td>
                      <td style="padding: 8px 10px;">232.4 dB</td>
                      <td style="padding: 8px 10px;">-278.0 dB</td>
                      <td style="padding: 8px 10px;">-165.9 dB</td>
                      <td style="padding: 8px 10px;">-302.7 dBFS</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">EC-7 Ultra</td>
                      <td style="padding: 8px 10px;">232.4 dB</td>
                      <td style="padding: 8px 10px;">-277.9 dB</td>
                      <td style="padding: 8px 10px;">-165.9 dB</td>
                      <td style="padding: 8px 10px;">-309.4 dBFS</td>
                    </tr>
                  </tbody>
                </table>
                <div style="font-size: 12px; margin-top: 6px;">SNR, THD and 20–50 kHz noise are relative to the 1 kHz tone. At DSD512 several modulators stop at 232.4 dB and -165.9 dB; that is the residue of the upsampling filter, not the limit of the modulator. The 7th-order family plays 0.35 dB lower than the 5th-order family.</div>
              </div>

              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 2-2: DSD Headroom and Distortion of Full-Scale Signals (DSD64 to DSD512, same for every modulator)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">DSD headroom</th>
                      <th style="padding: 8px 10px;">1 kHz full-scale sine</th>
                      <th style="padding: 8px 10px;">60 Hz + 1 kHz + 7 kHz full-scale mix</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">-6 dB</td>
                      <td style="padding: 8px 10px;">Below -116 dB</td>
                      <td style="padding: 8px 10px;">Below -112 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">-4 dB (default)</td>
                      <td style="padding: 8px 10px;">Below -117 dB</td>
                      <td style="padding: 8px 10px;">Below -113 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">-3 dB</td>
                      <td style="padding: 8px 10px;">-36.6 dB (1.5%)</td>
                      <td style="padding: 8px 10px;">-44.8 dB (0.6%)</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">-0.5 dB</td>
                      <td style="padding: 8px 10px;">-18.9 dB (11%)</td>
                      <td style="padding: 8px 10px;">-21.5 dB (8.4%)</td>
                    </tr>
                  </tbody>
                </table>
                <div style="font-size: 12px; margin-top: 6px;">Peaks above the DSD modulation ceiling first pass a soft limiter, so only passages close to full scale show this distortion.</div>
              </div>

              <!-- Section 3: Ultrasonic Protection Filter Benchmarks -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">3. Ultrasonic Filter Benchmarks</h4>
              <p style="font-size: 12.5px; margin-bottom: 8px;">
                Some hi-res recordings at 88.2 kHz and above carry equipment noise or spurious tones above 20 kHz. This <strong>129-tap linear-phase FIR low-pass</strong> removes them before upsampling and modulation, leaving everything up to 20 kHz untouched.
                44.1 kHz / 48 kHz sources have no ultrasonic content to remove and always bypass it. Ultrasonic noise added at the output by DSD modulation or noise shaping is outside its scope.
              </p>

              <!-- Table 3-1: Ultrasonic Filter Specs -->
              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 3-1: Ultrasonic Filter Attenuation (192 kHz source)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">Setting</th>
                      <th style="padding: 8px 10px;">-6 dB Cutoff</th>
                      <th style="padding: 8px 10px;">20 kHz Atten.</th>
                      <th style="padding: 8px 10px;">40 kHz Atten.</th>
                      <th style="padding: 8px 10px;">50 kHz Atten.</th>
                      <th style="padding: 8px 10px;">When to Use</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid rgba(255,255,255,0.05);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-muted);">Off (default)</td>
                      <td style="padding: 8px 10px;">None (Direct)</td>
                      <td style="padding: 8px 10px;">0.00 dB</td>
                      <td style="padding: 8px 10px;">0.00 dB</td>
                      <td style="padding: 8px 10px;">0.00 dB</td>
                      <td style="padding: 8px 10px;">General listening and all 44.1 kHz / 48 kHz sources.</td>
                    </tr>
                    <tr style="border-bottom: 1px solid rgba(255,255,255,0.05);">
                      <td style="padding: 8px 10px; font-weight: 600; color: #34d399;">30 kHz</td>
                      <td style="padding: 8px 10px;">30,000 Hz</td>
                      <td style="padding: 8px 10px;">0.00 dB</td>
                      <td style="padding: 8px 10px;">-133.7 dB</td>
                      <td style="padding: 8px 10px;">-127.2 dB</td>
                      <td style="padding: 8px 10px;">Hi-res sources with obvious ultrasonic noise, or amplifiers and tweeters sensitive to it.</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: #38bdf8;">40 kHz</td>
                      <td style="padding: 8px 10px;">40,000 Hz</td>
                      <td style="padding: 8px 10px;">0.00 dB</td>
                      <td style="padding: 8px 10px;">-6.02 dB</td>
                      <td style="padding: 8px 10px;">-142.3 dB</td>
                      <td style="padding: 8px 10px;">Same, while keeping more high-frequency extension.</td>
                    </tr>
                  </tbody>
                </table>
              </div>

              <!-- Section 4: Quantization Dither & Noise Shaping Benchmarks -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">4. Quantization Dither &amp; Noise Shaping: Principles &amp; Benchmarks</h4>
              <p style="font-size: 12.5px; margin-bottom: 8px;">
                When reducing 64-bit floating-point audio to 24-bit/16-bit PCM or feeding a 1-bit Delta-Sigma DSD modulator, wordlength reduction is required.
                Without dither, quantization error correlates strongly with the input signal, creating severe harmonic distortion and audible harshness at low signal levels.
                By Lipshitz &amp; Vanderkooy's Theorem, applying the correct Probability Density Function (PDF) completely decorrelates error from signal:
                <br>• <strong>Off</strong>: Zero-dither direct truncation; only for testing or 32-bit native pass-through.
                <br>• <strong>TPDF</strong>: Standard 2 LSB triangular PDF dither (THD 26 dB below Off at -90 dBFS). <strong>Sonic Character</strong>: Neutral, uncolored studio linearity.
                <br>• <strong>HP-TPDF</strong>: High-pass shaped triangular dither lowering sensitive 1–4 kHz noise by <strong>4.1 dB</strong>. <strong>Sonic Character</strong>: Quieter vocal midrange and finer treble texture.
                <br>• <strong>NS-15</strong>: Sample-rate adaptive 15-tap Terhardt / ISO-226 psychoacoustic noise shaping with ultrasonic guard. <strong>Sonic Character</strong>: Inky-black audible background revealing room decay and micro-details.
                <br>• <strong>Pole-Zero</strong>: 15-tap shaping at 44.1/48 kHz; 6th/8th-order Chebyshev-Butterworth pole-zero shaping at &ge;88.2 kHz (in-band noise below TPDF by 21.8 dB at 88.2 kHz, 52.7 dB at 176.4 kHz and 89.5 dB at 384 kHz) with anti-windup. <strong>Sonic Character</strong>: Reference density and deep silence for high-rate PCM and 16/18/20-bit R2R DACs. (Same result as Pole-Zero Safe at 44.1/48 kHz output.)
                <br>• <strong>Pole-Zero Safe</strong>: Tweeter-safe dual-band pole-zero shaping with in-band noise 42.1 dB below TPDF at 176.4 kHz and 20–50 kHz noise 4.6 dB below Pole-Zero (6.3 dB at 88.2 kHz). <strong>Sonic Character</strong>: Pitch-black background with gentle ultrasonic energy ideal for ribbon/electrostatic tweeters and tube amps. (Same result as Pole-Zero at 44.1/48 kHz output.)
                <br>• <strong>HP-Gauss</strong>: 256-bit Xoshiro256++ high-pass Gaussian dither. <strong>Sonic Character</strong>: Warm, grain-free presentation. For DSD, the SNR differs by less than 0.5 dB between dither modes.
              </p>

              <!-- Table 4-1: Dither -->
              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 4-1: Measured Distortion and Noise when Quantizing to 16 Bits (1 kHz at -90 dBFS)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">Dither mode</th>
                      <th style="padding: 8px 10px;">THD (44.1 kHz output)</th>
                      <th style="padding: 8px 10px;">1–4 kHz noise (44.1 kHz)</th>
                      <th style="padding: 8px 10px;">20 Hz–20 kHz noise (44.1 kHz)</th>
                      <th style="padding: 8px 10px;">1–4 kHz noise (upsampled to 176.4 kHz)</th>
                      <th style="padding: 8px 10px;">20 Hz–20 kHz noise (176.4 kHz)</th>
                      <th style="padding: 8px 10px;">20–50 kHz noise (176.4 kHz)</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Off</td>
                      <td style="padding: 8px 10px;">-12.3 dB</td>
                      <td style="padding: 8px 10px;">-118.7 dBFS</td>
                      <td style="padding: 8px 10px;">-108.0 dBFS</td>
                      <td style="padding: 8px 10px;">-129.3 dBFS</td>
                      <td style="padding: 8px 10px;">-121.0 dBFS</td>
                      <td style="padding: 8px 10px;">-109.4 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">TPDF</td>
                      <td style="padding: 8px 10px;">-38.5 dB</td>
                      <td style="padding: 8px 10px;">-102.0 dBFS</td>
                      <td style="padding: 8px 10px;">-93.8 dBFS</td>
                      <td style="padding: 8px 10px;">-108.0 dBFS</td>
                      <td style="padding: 8px 10px;">-99.8 dBFS</td>
                      <td style="padding: 8px 10px;">-98.0 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">HP-TPDF</td>
                      <td style="padding: 8px 10px;">-43.0 dB</td>
                      <td style="padding: 8px 10px;">-106.1 dBFS</td>
                      <td style="padding: 8px 10px;">-94.1 dBFS</td>
                      <td style="padding: 8px 10px;">-112.8 dBFS</td>
                      <td style="padding: 8px 10px;">-103.9 dBFS</td>
                      <td style="padding: 8px 10px;">-99.0 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">NS-15</td>
                      <td style="padding: 8px 10px;">-51.6 dB</td>
                      <td style="padding: 8px 10px;">-117.3 dBFS</td>
                      <td style="padding: 8px 10px;">-84.9 dBFS</td>
                      <td style="padding: 8px 10px;">-136.5 dBFS</td>
                      <td style="padding: 8px 10px;">-126.0 dBFS</td>
                      <td style="padding: 8px 10px;">-93.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Pole-Zero</td>
                      <td style="padding: 8px 10px;">-56.0 dB</td>
                      <td style="padding: 8px 10px;">-118.0 dBFS</td>
                      <td style="padding: 8px 10px;">-84.0 dBFS</td>
                      <td style="padding: 8px 10px;">-163.3 dBFS</td>
                      <td style="padding: 8px 10px;">-152.5 dBFS</td>
                      <td style="padding: 8px 10px;">-80.6 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Pole-Zero Safe</td>
                      <td style="padding: 8px 10px;">-56.0 dB</td>
                      <td style="padding: 8px 10px;">-118.0 dBFS</td>
                      <td style="padding: 8px 10px;">-84.0 dBFS</td>
                      <td style="padding: 8px 10px;">-149.7 dBFS</td>
                      <td style="padding: 8px 10px;">-141.9 dBFS</td>
                      <td style="padding: 8px 10px;">-85.2 dBFS</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">HP-Gauss</td>
                      <td style="padding: 8px 10px;">-38.5 dB</td>
                      <td style="padding: 8px 10px;">-100.7 dBFS</td>
                      <td style="padding: 8px 10px;">-92.5 dBFS</td>
                      <td style="padding: 8px 10px;">-106.8 dBFS</td>
                      <td style="padding: 8px 10px;">-98.6 dBFS</td>
                      <td style="padding: 8px 10px;">-96.8 dBFS</td>
                    </tr>
                  </tbody>
                </table>
                <div style="font-size: 12px; margin-top: 6px;">With dither on, the THD reading is limited by the noise floor. Noise shaping moves noise out of 1–4 kHz, so total noise is higher at 44.1 kHz output and drops only when upsampling.</div>
              </div>

              <!-- Section 5: Audiophile Synergy Matching Guide -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">5. Full-Chain Audiophile Acoustic Synergy Matching Guide</h4>
              <ul>
                <li><strong>Ultimate Master Monitoring (Flagship Default)</strong>: <code>Kaiser-Lin</code> &rarr; <code>SDM-7</code> &rarr; <code>TPDF / HP-Gauss</code> &rarr; <code>DSD128 / DSD256</code> &rarr; <code>Off</code>. Absolute zero phase distortion, &gt;140 dB stopband rejection, pitch-black background, and surgical imaging for orchestral works.</li>
                <li><strong>Inky Black Background &amp; Micro-Detail (PCM / R2R)</strong>: <code>Kaiser-Lin</code> &rarr; <code>4x / 8x PCM</code> &rarr; <code>NS-15 / Pole-Zero</code> &rarr; <code>Off</code>. High-order psychoacoustic and pole-zero shaping digs deep into the audible floor to expose delicate hall decay.</li>
                <li><strong>Rhythmic Drive &amp; Percussion Attack</strong>: <code>Kaiser-Min</code> &rarr; <code>SDM-7</code> &rarr; <code>HP-TPDF</code> &rarr; <code>DSD128</code> &rarr; <code>Off</code>. Very short pre-ringing concentrates energy right at transient onset for tight, punchy bass and explosive slam.</li>
                <li><strong>Lush Vocals &amp; Acoustic Strings</strong>: <code>Spline-Lin</code> &rarr; <code>SDM-5</code> &rarr; <code>HP-Gauss</code> &rarr; <code>DSD128 / DSD256</code> &rarr; <code>Off</code>. Velvety treble and natural harmonics without digital hardness.</li>
                <li><strong>Classic Analog &amp; Vinyl Warmth</strong>: <code>Spline-Min</code> &rarr; <code>SDM-5</code> &rarr; <code>HP-Gauss</code> &rarr; <code>DSD64 / DSD128</code> &rarr; <code>Off</code>. Very short pre-ringing plus short post-ringing for organic, fatigue-free warmth.</li>
                <li><strong>Versatile Spacious Synergy</strong>: <code>Gauss-L</code> &rarr; <code>EC-7</code> &rarr; <code>HP-Gauss</code> &rarr; <code>DSD128 / DSD256</code> &rarr; <code>Off</code>. Smooth Gaussian envelope paired with 7th-order Trellis for natural timbre and wide 3D staging.</li>
                <li><strong>Early CD Master Rescue</strong>: <code>Apod-3 / Gauss-XL</code> &rarr; <code>EC-7 Ultra / Trellis-7 M8</code> &rarr; <code>HP-Gauss</code> &rarr; <code>DSD256</code>. Deep pre-Nyquist apodizing erases legacy ADC ringing and harshness.</li>
                <li><strong>Dual-Flagship Reference Synergy</strong>: <code>Sinc-2M</code> &rarr; <code>EC-7 Ultra</code> &rarr; <code>HP-Gauss</code> &rarr; <code>DSD512 / DSD256</code> &rarr; <code>Off</code>. 262k-pt FFT 2.1M-tap brickwall paired with the 7th-order Ultra Trellis (232.4 dB SNR at DSD512) for holographic 3D soundstage depth.</li>
              </ul>

              <!-- Section 6: Radio Enhancer & Analog Character Modules -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">6. Radio Enhancer &amp; Analog Character Modules</h4>
              <p style="font-size: 12.5px; margin-bottom: 8px;">
                Available in real time across local playback, <span class="win-only">WASAPI Exclusive, ASIO, </span>DLNA, <span class="win-only">AirPlay Receiver, Spotify Connect, and external audio capture</span><span class="mac-only">and AirPlay Receiver</span> (bit-exact zero-cost bypass when Off):
              </p>
              <ul>
                <li><strong>Radio Enhancer</strong>: Four-stage time-domain restoration chain tailored for FM broadcasts, internet radio, and low-bitrate streams (48–128 kbps), combining a <strong>19 kHz FM pilot notch</strong>, <strong>adaptive HF de-hiss</strong>, <strong>12–20 kHz harmonic bandwidth extension (BWE)</strong>, and <strong>micro-dynamic expansion</strong>. Offers <code>Light</code> (gentle air restoration), <code>Medium</code> (balanced harmonics and punch), and <code>Strong</code> (rescues dull 48–64 kbps streams).</li>
                <li><strong>Analog Character — Vinyl</strong>: Side-channel elliptical high-pass filter below 140 Hz (focused mono bass), warm phono low-mid body, 4x oversampled asymmetric saturation, and smooth cartridge HF roll-off. <strong>Sonic Character</strong>: Tight, centered bass and rich, dense vocals free of digital glare.</li>
                <li><strong>Analog Character — Open-Reel (15 ips)</strong>: Classic 78 Hz tape head bump, dynamic high-frequency flux compression, and symmetric magnetic hysteresis saturation. <strong>Sonic Character</strong>: Crisp at low levels while naturally taming hot treble transients for effortless studio-master glue.</li>
                <li><strong>Analog Character — Cassette</strong>: Warm 105 Hz low-mid focus, 52 Hz sub-cut, vintage ~11.5 kHz roll-off, richer magnetic saturation, and subtle narrow-track stereo crosstalk. <strong>Sonic Character</strong>: Nostalgic, warm, fatigue-free midrange charm.</li>
                <li><strong>Independent Depth &amp; Physical Texture</strong>: Adjust <strong>Depth (10%–100%)</strong> per mode and toggle <strong>Noise / Wow</strong> independently (off by default; when enabled, adds 33⅓ RPM eccentricity wow, pink surface noise, and sparse dust crackle for Vinyl, or wow/flutter and tape hiss for Open-Reel/Cassette, fading smoothly during digital silence).</li>
              </ul>

              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 6-1: Radio Enhancer Measurements (44.1 kHz signal cut off above 11 kHz)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">Setting</th>
                      <th style="padding: 8px 10px;">12–16 kHz restored</th>
                      <th style="padding: 8px 10px;">16–20 kHz restored</th>
                      <th style="padding: 8px 10px;">6–16 kHz hiss</th>
                      <th style="padding: 8px 10px;">Dynamic range</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Light</td>
                      <td style="padding: 8px 10px;">+4.7 dB</td>
                      <td style="padding: 8px 10px;">+7.0 dB</td>
                      <td style="padding: 8px 10px;">-2.2 dB</td>
                      <td style="padding: 8px 10px;">+0.5 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Medium</td>
                      <td style="padding: 8px 10px;">+8.5 dB</td>
                      <td style="padding: 8px 10px;">+11.4 dB</td>
                      <td style="padding: 8px 10px;">-3.0 dB</td>
                      <td style="padding: 8px 10px;">+0.9 dB</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Strong</td>
                      <td style="padding: 8px 10px;">+11.9 dB</td>
                      <td style="padding: 8px 10px;">+15.3 dB</td>
                      <td style="padding: 8px 10px;">-3.6 dB</td>
                      <td style="padding: 8px 10px;">+1.4 dB</td>
                    </tr>
                  </tbody>
                </table>
                <div style="font-size: 12px; margin-top: 6px;">A 19 kHz pilot tone in a 48 kHz source drops by more than 160 dB at all three settings.</div>
              </div>

              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 6-2: Analog Character Measurements (65% depth, other settings at default; response relative to 1 kHz)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">Mode</th>
                      <th style="padding: 8px 10px;">100 Hz</th>
                      <th style="padding: 8px 10px;">12 kHz</th>
                      <th style="padding: 8px 10px;">20 kHz</th>
                      <th style="padding: 8px 10px;">2nd / 3rd harmonic (1 kHz at -6 dBFS)</th>
                      <th style="padding: 8px 10px;">Crosstalk (1 kHz)</th>
                      <th style="padding: 8px 10px;">Wow/flutter (slider 65%)</th>
                      <th style="padding: 8px 10px;">Noise (slider 65%)</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Vinyl</td>
                      <td style="padding: 8px 10px;">+0.95 dB</td>
                      <td style="padding: 8px 10px;">-0.22 dB</td>
                      <td style="padding: 8px 10px;">-0.49 dB</td>
                      <td style="padding: 8px 10px;">-44.4 / -36.7 dB</td>
                      <td style="padding: 8px 10px;">-38.6 dB (-10.2 dB at 60 Hz)</td>
                      <td style="padding: 8px 10px;">±0.14%</td>
                      <td style="padding: 8px 10px;">-53.9 dBFS</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Open-Reel</td>
                      <td style="padding: 8px 10px;">+1.01 dB</td>
                      <td style="padding: 8px 10px;">-1.19 dB</td>
                      <td style="padding: 8px 10px;">-2.42 dB</td>
                      <td style="padding: 8px 10px;">-68.5 / -31.0 dB</td>
                      <td style="padding: 8px 10px;">None</td>
                      <td style="padding: 8px 10px;">±0.14%</td>
                      <td style="padding: 8px 10px;">-59.1 dBFS</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Cassette</td>
                      <td style="padding: 8px 10px;">+1.44 dB</td>
                      <td style="padding: 8px 10px;">-3.50 dB</td>
                      <td style="padding: 8px 10px;">-9.89 dB</td>
                      <td style="padding: 8px 10px;">-58.1 / -31.3 dB</td>
                      <td style="padding: 8px 10px;">-34.6 dB</td>
                      <td style="padding: 8px 10px;">±0.57%</td>
                      <td style="padding: 8px 10px;">-51.8 dBFS</td>
                    </tr>
                  </tbody>
                </table>
                <div style="font-size: 12px; margin-top: 6px;">The 1 kHz level drops by 1.2 to 1.5 dB. The noise disappears completely during digital silence.</div>
              </div>

              <!-- Section 7: PEQ, Convolution & Acoustics -->
              <h4 style="color: var(--text-main); margin-top: 22px; margin-bottom: 8px;">7. PEQ, Convolution &amp; Acoustics Measurements</h4>
              <p style="font-size: 12.5px; margin-bottom: 8px;">Values measured with test signals during file playback.</p>
              <ul>
                <li><strong>Bit-perfect pass-through</strong>: With all processing off, every output sample of 16-bit / 44.1 kHz and 24-bit / 96 kHz files equals the source.</li>
                <li><strong>Parametric EQ (PEQ)</strong>: Peaking and shelf bands at 40 Hz–20 kHz, ±12 dB and Q 0.5–1.41 stay within 0.24 dB of the standard analog curve up to 20 kHz for 44.1 kHz sources and within 0.20 dB for 48 and 96 kHz sources. Minimum phase and linear phase give the same result, and linear phase leaves the signal phase unchanged.</li>
                <li><strong>Convolution (IR)</strong>: IR files at 44.1, 48, 96 and 192 kHz give the same level on 44.1 kHz music (within 0.01 dB). IR gain is adjusted so that the highest gain is 0 dB, so an IR with boost lowers the overall level instead of overloading. The lead-in delay of a linear-phase IR is removed (0.00 ms for a 65,536-tap IR), and the time difference between left and right is kept. The first 10 seconds of an IR are used.</li>
                <li><strong>Loudness</strong>: At -15 dB, 1 kHz drops by 6.0 dB and 20 Hz rises by 1.9 dB. Relative to 1 kHz the compensation is 7.9 dB at 20 Hz, 4.6 dB at 100 Hz and 3.5 dB at 16 kHz. At 0 dB the sound is unchanged.</li>
                <li><strong>Time alignment, balance and polarity</strong>: Delays of 0.01–20 ms are accurate to within 0.0001 ms with no level change up to 20 kHz. Balance only lowers the other channel; a 3 dB setting gives 3.00 dB.</li>
                <li><strong>DAC bit depth</strong>: With 16, 18, 20 or 24 bit selected, the number of effective output bits equals the setting.</li>
                <li><strong>Default headroom</strong>: When on, it lowers the level by a fixed 0–12 dB, added to ReplayGain. If that leaves enough room, true-peak protection lowers the level no further.</li>
                <li><strong>De-Clip</strong>: For a tone mix that should peak at 1.2 times full scale but was cut flat, the error against the original drops from -28.7 dB to -59.5 dB, with a rebuilt peak of 1.195. The rebuilt peaks exceed full scale, so the whole track is lowered by 2.05 dB. The denser the signal, the smaller the gain: clipped noise improves by only about 1 dB.</li>
                <li><strong>Gain and true-peak protection</strong>: Gain is accurate to within 0.001 dB. When gain would overload, it is reduced and the output peak stops at -0.5 dBFS. A signal with +3 dB inter-sample peaks stops at -0.50 dBFS after 8x upsampling, or -1.00 dBFS with Apod-2 and Sinc-1M.</li>
                <li><strong>Live sources (radio, <span class="win-only">Spotify, audio capture, </span>AirPlay Receiver)</strong>: Everything above applies except ReplayGain and the Ultrasonic Filter, and PEQ always uses minimum phase. With full-scale music and the Radio Enhancer on Strong, the peak drops from 0.5 dB over full scale to -0.5 dBTP, and quieter passages keep their level. De-Clip adds about 52 ms of delay, Gauss-XL and Apod-3 about 46–70 ms. Sinc-1M and Sinc-2M would add over 0.7 s, so Apod-3 is used instead.</li>
                <li><strong>AirPlay output</strong>: All effects and Analog Processing apply. The format is fixed at 44.1 kHz / 16-bit, so the sample rate conversion, dither and DAC bit depth settings have no effect.</li>
              </ul>

              <div style="overflow-x: auto; margin-bottom: 16px;">
                <div style="font-weight: 600; font-size: 12px; color: var(--text-main); margin-bottom: 4px;">Table 7-1: Crossfeed Measurements (level 5)</div>
                <table style="width: 100%; border-collapse: collapse; font-size: 12px; text-align: left; font-variant-numeric: tabular-nums;">
                  <thead>
                    <tr style="border-bottom: 1px solid var(--border-color); color: var(--text-main);">
                      <th style="padding: 8px 10px;">Preset</th>
                      <th style="padding: 8px 10px;">Opposite channel at 300 Hz</th>
                      <th style="padding: 8px 10px;">Opposite channel at 2 kHz</th>
                      <th style="padding: 8px 10px;">Opposite channel at 10 kHz</th>
                      <th style="padding: 8px 10px;">Opposite-channel delay</th>
                      <th style="padding: 8px 10px;">Centre image at 10 kHz</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Chu Moy</td>
                      <td style="padding: 8px 10px;">-6.9 dB</td>
                      <td style="padding: 8px 10px;">-17.2 dB</td>
                      <td style="padding: 8px 10px;">-30.2 dB</td>
                      <td style="padding: 8px 10px;">0.21 ms</td>
                      <td style="padding: 8px 10px;">-1.48 dB</td>
                    </tr>
                    <tr style="border-bottom: 1px solid var(--border-color);">
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Bauer</td>
                      <td style="padding: 8px 10px;">-5.5 dB</td>
                      <td style="padding: 8px 10px;">-15.9 dB</td>
                      <td style="padding: 8px 10px;">-29.0 dB</td>
                      <td style="padding: 8px 10px;">0.21 ms</td>
                      <td style="padding: 8px 10px;">-1.75 dB</td>
                    </tr>
                    <tr>
                      <td style="padding: 8px 10px; font-weight: 600; color: var(--text-main);">Jan Meier</td>
                      <td style="padding: 8px 10px;">-10.5 dB</td>
                      <td style="padding: 8px 10px;">-20.8 dB</td>
                      <td style="padding: 8px 10px;">-33.8 dB</td>
                      <td style="padding: 8px 10px;">0.21 ms</td>
                      <td style="padding: 8px 10px;">-1.06 dB</td>
                    </tr>
                  </tbody>
                </table>
                <div style="font-size: 12px; margin-top: 6px;">Each level step from 1 to 10 changes the opposite channel by about 0.7 dB.</div>
              </div>

            </div>`,
  };

  window.I18N_DOC_EN = DOC_EN;
})();
