## 狀態列。狀態項寫作「名稱 · 狀態」，尚未確定伺服器時名稱為「語言伺服器」。

lsp-idle = 語言伺服器 · 未啟動
lsp-idle-name = { $server } · 未啟動
lsp-status-searching = 語言伺服器 · 正在查詢…
lsp-status-missing = 語言伺服器 · 未找到
lsp-unavailable-short = 語言伺服器 · 不可用
lsp-ready-more = { $server } +{ $count }
lsp-starting = { $server } · 正在啟動…
lsp-stopping = { $server } · 正在停止…
lsp-progress = { $server } · 正在處理…
lsp-progress-percent = { $server } · { $percent }%
lsp-failed = { $server } · 無法啟動
lsp-elsewhere-short = { $server } · 另一個視窗

## 狀態項的懸停提示和查詢結果。

lsp-searching = 正在查詢語言伺服器…
lsp-missing = 未找到語言伺服器
lsp-large-file = 語言伺服器不支援大檔案
lsp-unavailable = 此文件無法使用語言伺服器
lsp-ready = { $server } · { $errors } 個錯誤、{ $warnings } 個警告
lsp-progress-title = { $server } · { $title }
lsp-progress-title-percent = { $server } · { $title } · { $percent }%
lsp-failed-reason = 無法啟動「{ $server }」：{ $error }
lsp-elsewhere = 此檔案在另一個視窗中由語言伺服器提供功能

## 狀態列選單和問題列表。

lsp-menu = 語言伺服器
lsp-log = 檢視伺服器日誌
lsp-log-name = 「{ $server }」日誌
lsp-problems = 檢視問題
lsp-no-problems = 暫無語言伺服器報告的問題
lsp-problem-line = 第 { $line } 行
lsp-problems-hidden = 另有 { $count } 個問題未列出
lsp-revoke = 停用此專案的語言伺服器
lsp-silence = 不再為此專案詢問

## 啟用提示。

lsp-offer = 要為「{ $project }」啟用「{ $server }」嗎？
lsp-offer-trust = 語言伺服器可能執行此專案中的程式碼
lsp-enable = 啟用

## 伺服器啟動失敗與退出。

lsp-exited = 語言伺服器已退出
lsp-command-empty = 語言伺服器命令為空
lsp-command-relative = 語言伺服器命令須為絕對路徑或程式名
lsp-command-invalid = 語言伺服器命令無效：{ $error }
lsp-command-not-found = 未找到語言伺服器命令「{ $command }」
lsp-host-unavailable = 無法查詢語言伺服器所在的主機
lsp-start-failed = 無法啟動語言伺服器：{ $error }
lsp-fell-back = 「{ $from }」無法啟動：{ $reason }。可改用「{ $to }」
lsp-typescript-no-tsserver = TypeScript 7 不再提供「typescript-language-server」所需的 tsserver.js。請在專案中或全域性安裝 typescript 7 以使用它自帶的語言伺服器（「tsc --lsp --stdio」），或安裝 5.x 或 6.x 版本的 typescript
lsp-vue-typescript-missing = Vue 的指令碼功能需要「typescript-language-server」，請先安裝
lsp-vue-typescript-7 = Vue 的指令碼功能需要「typescript-language-server」與 5.x 或 6.x 版本的 typescript，TypeScript 7 的語言伺服器無法載入 Vue 外掛
lsp-vue-plugin-missing = 未找到「@vue/typescript-plugin」，請重新安裝「@vue/language-server」

## 設定頁中的命令狀態。

lsp-cannot-run = 無法執行
lsp-command-missing = 未找到此命令
lsp-server-detail = { $path } · { $detail }

## 格式化、程式碼操作和重新命名。

lsp-format-failed = 語言伺服器無法格式化此文字
lsp-no-actions = 此位置無可用的程式碼操作
lsp-quick-fix = 快速修復
lsp-diagnostic-copied = 已複製診斷資訊
lsp-actions-refactor = 重構
lsp-actions-other = 其他
lsp-rename-hint = { common-key-enter } 重新命名 · Esc 取消
lsp-renaming = 正在重新命名…
lsp-rename-unavailable = 語言伺服器無法重新命名此位置的符號
lsp-edit-failed = 無法應用語言伺服器返回的修改
