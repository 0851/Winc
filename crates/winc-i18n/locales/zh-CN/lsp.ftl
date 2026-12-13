## 状态栏。状态项写作「名称 · 状态」，尚未确定服务器时名称为「语言服务器」。

lsp-idle = 语言服务器 · 未启动
lsp-idle-name = { $server } · 未启动
lsp-status-searching = 语言服务器 · 正在查找…
lsp-status-missing = 语言服务器 · 未找到
lsp-unavailable-short = 语言服务器 · 不可用
lsp-ready-more = { $server } +{ $count }
lsp-starting = { $server } · 正在启动…
lsp-stopping = { $server } · 正在停止…
lsp-progress = { $server } · 正在处理…
lsp-progress-percent = { $server } · { $percent }%
lsp-failed = { $server } · 无法启动
lsp-elsewhere-short = { $server } · 另一个窗口

## 状态项的悬停提示和查找结果。

lsp-searching = 正在查找语言服务器…
lsp-missing = 未找到语言服务器
lsp-large-file = 语言服务器不支持大文件
lsp-unavailable = 此文档无法使用语言服务器
lsp-ready = { $server } · { $errors } 个错误、{ $warnings } 个警告
lsp-progress-title = { $server } · { $title }
lsp-progress-title-percent = { $server } · { $title } · { $percent }%
lsp-failed-reason = 无法启动「{ $server }」：{ $error }
lsp-elsewhere = 此文件在另一个窗口中由语言服务器提供功能
lsp-origin-project = 使用「{ $project }」的语言服务器

## 状态栏菜单和问题列表。

lsp-menu = 语言服务器
lsp-log = 查看服务器日志
lsp-log-name = 「{ $server }」日志
lsp-problems = 查看问题
lsp-no-problems = 暂无语言服务器报告的问题
lsp-problem-line = 第 { $line } 行
lsp-problems-hidden = 另有 { $count } 个问题未列出
lsp-revoke = 停用此项目的语言服务器
lsp-silence = 不再为此项目询问

## 启用提示。

lsp-offer = 要为「{ $project }」启用「{ $server }」吗？
lsp-offer-trust = 语言服务器可能运行此项目中的代码
lsp-enable = 启用

## 服务器启动失败与退出。

lsp-exited = 语言服务器已退出
lsp-command-empty = 语言服务器命令为空
lsp-command-relative = 语言服务器命令须为绝对路径或程序名
lsp-command-invalid = 语言服务器命令无效：{ $error }
lsp-command-not-found = 未找到语言服务器命令「{ $command }」
lsp-host-unavailable = 无法查询语言服务器所在的主机
lsp-start-failed = 无法启动语言服务器：{ $error }
lsp-fell-back = 「{ $from }」无法启动：{ $reason }。可改用「{ $to }」
lsp-typescript-no-tsserver = TypeScript 7 不再提供「typescript-language-server」所需的 tsserver.js。请在项目中或全局安装 typescript 7 以使用它自带的语言服务器（「tsc --lsp --stdio」），或安装 5.x 或 6.x 版本的 typescript
lsp-vue-typescript-missing = Vue 的脚本功能需要「typescript-language-server」，请先安装
lsp-vue-typescript-7 = Vue 的脚本功能需要「typescript-language-server」与 5.x 或 6.x 版本的 typescript，TypeScript 7 的语言服务器无法加载 Vue 插件
lsp-vue-plugin-missing = 未找到「@vue/typescript-plugin」，请重新安装「@vue/language-server」

## 设置页中的命令状态。

lsp-cannot-run = 无法运行
lsp-command-missing = 未找到此命令
lsp-server-detail = { $path } · { $detail }

## 格式化、代码操作和重命名。

lsp-format-failed = 语言服务器无法格式化此文本
lsp-no-actions = 此位置无可用的代码操作
lsp-quick-fix = 快速修复
lsp-diagnostic-copied = 已复制诊断信息
lsp-actions-refactor = 重构
lsp-actions-other = 其他
lsp-rename-hint = { common-key-enter } 重命名 · Esc 取消
lsp-renaming = 正在重命名…
lsp-rename-unavailable = 语言服务器无法重命名此位置的符号
lsp-edit-failed = 无法应用语言服务器返回的修改
