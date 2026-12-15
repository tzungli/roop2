# Project Rules for rooPlayer

## 純問答模式前綴（Read-Only Q&A Prefix: `???`）

當使用者的 prompt 開頭帶有連續三個問號 **`???`** 時，代表**單純問問題／討論，嚴禁修改任何程式碼或檔案**（僅可進行唯讀查詢與分析，不得執行 `write_file`、`edit_file` 或任何會改動檔案／Git 狀態的指令）。

## 資料庫與儲存格式異動規範與強制通知（Database & Schema Change Alert & Seamless Upgrade）

**鐵律：即使變更資料庫或儲存結構，都必須讓舊版使用者無痛升級（Zero-Data-Loss Seamless Upgrade）**：

- **嚴禁破壞性升級**：不得要求舊版使用者手動刪除資料庫、重建曲庫、重新匯入資料夾，或導致既有曲庫、歌單、最愛、評分、聆聽紀錄與設定遺失。
- **強制向下相容遷移**：所有異動必須採漸進式、冪等遷移（例如 `CREATE TABLE IF NOT EXISTS`、`ALTER TABLE ... ADD COLUMN`、`CREATE INDEX IF NOT EXISTS`、合理預設值或背景自動補齊），於升級 `PRAGMA user_version` 前**自動建立資料庫備份**（如 `.db.bak-v*`），並補上舊版資料庫升級的自動化單元測試驗證無資料遺失。

只要有任何會動到資料庫格式或儲存結構的修改（包含但不限於 SQLite 資料表、欄位、索引、`PRAGMA user_version` 遷移、`.json` 匯入／匯出結構，或影響舊版相容性的本機儲存鍵值／欄位設計）：

- **必須主動在回覆最顯眼處使用「紅色粗體字」通知使用者**（在支援 KaTeX 的聊天介面請使用 `$\textcolor{#dc2626}{\textbf{【資料庫格式異動通知】...}}$` 呈現紅色粗體）。
- 通知內容必須明確說明：
  1. 變動了哪個資料庫／資料表／欄位或格式版本。
  2. 對舊版軟體使用者與既有資料的影響（是否向下／向上相容、是否會自動備份遷移）。
  3. 匯入／匯出或升級時是否需要使用者額外注意事項。

## 介面簡潔規範（No Unsolicited UI Explanatory Text）

寫程式與實作介面時，**不要主動加入多餘的功能說明文字**：

- 除非使用者明確要求，否則不要在頁面、分頁、標題或設定區塊下方擅自新增介紹性的說明段落（例如「以下列出……」「本功能可以……」等導讀文字）、重複性欄位前綴（如「歌手：」「年份：」）或冗餘狀態文字（如「未評分」）。
- 介面預設應保持乾淨簡潔，僅在無資料空狀態（empty state）、錯誤訊息或懸停提示（`title`）確有必要時才顯示精簡文字。

## 全介面 Tonal Studio 視覺一致規範（Unified Tonal Studio Design System）

所有新增或修改的頁面、彈出視窗、卡片、按鈕、標籤與表單控制項，**必須一律遵循 Tonal Studio 設計語言（同時支援深色與 `[data-theme="light"]` 淺色主題）**：

- **平面色塊與微圓角**：統一採用無外框純色塊表面（`var(--overview-tonal)` / `var(--overview-tonal-hover)`）與 `2px` 微圓角，避免舊式 `8px`/`12px` 圓角框線、`999px` 膠囊外框、圓形描邊按鈕或過度發光陰影。
- **主色調與控制項一致**：啟用狀態、強調數值與自訂控制項一律使用既有主色調變數（如 `var(--album-accent)`），不可留下未客製化的瀏覽器預設原生滑桿（`<input type="range">` 須採 `4px` 細軌道＋`2px` 微圓角方型滑塊＋動態填色進度）或混用衝突色系。
- **字級與對齊**：保持乾淨的等寬數值（`font-variant-numeric: tabular-nums`）、明確的左右／置中對齊與低雜訊停用狀態。

## GitHub 說明文件語言規範（GitHub Documentation & Release Notes in Traditional Chinese）

所有發布或更新至 GitHub 的面向使用者說明內容，**必須一律使用繁體中文（台灣用語）撰寫**，不可使用英文或簡體中文作為主要說明語言：

- **適用範圍**：包含 GitHub Releases 的更新說明（Release Notes / `--notes` / `--notes-file`）、版本公告、`README.md` 功能與下載說明段落，以及其他面向使用者的 GitHub 專案說明。
- **格式一致性**：程式碼識別字、指令、檔案名稱、版本號與 CLI 旗標（如 `/S`、`SHA256SUMS.txt`、`xattr -cr`）可保留原文，其餘說明文字、標題與安裝／操作指引皆須以繁體中文撰寫。
