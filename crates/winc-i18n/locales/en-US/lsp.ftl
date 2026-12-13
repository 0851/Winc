## Status bar. Items read “name · state”; the name is “Language server” until a server is found.

lsp-idle = Language server · Not started
lsp-idle-name = { $server } · Not started
lsp-status-searching = Language server · Searching…
lsp-status-missing = Language server · Not found
lsp-unavailable-short = Language server · Unavailable
lsp-ready-more = { $server } +{ $count }
lsp-starting = { $server } · Starting…
lsp-stopping = { $server } · Stopping…
lsp-progress = { $server } · Working…
lsp-progress-percent = { $server } · { $percent }%
lsp-failed = { $server } · Could not start
lsp-elsewhere-short = { $server } · Another window

## Status item tooltips and search results.

lsp-searching = Finding a language server…
lsp-missing = Language server not found
lsp-large-file = Language servers don’t support large files
lsp-unavailable = Language servers can’t be used with this document
lsp-ready = { $server } · { $errors ->
    [one] { $errors } error
   *[other] { $errors } errors
}, { $warnings ->
    [one] { $warnings } warning
   *[other] { $warnings } warnings
}
lsp-progress-title = { $server } · { $title }
lsp-progress-title-percent = { $server } · { $title } · { $percent }%
lsp-failed-reason = Could not start “{ $server }”: { $error }
lsp-elsewhere = Language server features for this file are provided in another window
lsp-origin-project = Using the language server from { $project }

## Status bar menu and problem list.

lsp-menu = Language Server
lsp-log = Show Server Log
lsp-log-name = “{ $server }” Log
lsp-problems = Show Problems
lsp-no-problems = No problems reported by language servers
lsp-problem-line = Line { $line }
lsp-problems-hidden = { $count ->
    [one] { $count } more problem not listed
   *[other] { $count } more problems not listed
}
lsp-revoke = Disable Language Server for This Project
lsp-silence = Don’t Ask for This Project

## Enable prompt.

lsp-offer = Enable “{ $server }” for “{ $project }”?
lsp-offer-trust = Language servers may run code from this project
lsp-enable = Enable

## Server start failures and exits.

lsp-exited = The language server exited
lsp-command-empty = The language server command is empty
lsp-command-relative = The language server command must be an absolute path or a program name
lsp-command-invalid = Invalid language server command: { $error }
lsp-command-not-found = Language server command “{ $command }” not found
lsp-host-unavailable = Cannot query the language server’s host
lsp-start-failed = Could not start the language server: { $error }
lsp-fell-back = “{ $from }” could not start: { $reason }. “{ $to }” is available instead
lsp-typescript-no-tsserver = TypeScript 7 no longer includes the tsserver.js that “typescript-language-server” needs. Install typescript 7 in the project or globally to use its own language server (“tsc --lsp --stdio”), or install typescript 5.x or 6.x
lsp-vue-typescript-missing = Vue script features need “typescript-language-server”; install it first
lsp-vue-typescript-7 = Vue script features need “typescript-language-server” with typescript 5.x or 6.x. TypeScript 7’s language server can’t load the Vue plugin
lsp-vue-plugin-missing = Couldn’t find “@vue/typescript-plugin”; reinstall “@vue/language-server”

## Command status on the settings page.

lsp-cannot-run = Cannot run
lsp-command-missing = Command not found
lsp-server-detail = { $path } · { $detail }

## Formatting, code actions, and renaming.

lsp-format-failed = The language server could not format this text
lsp-no-actions = No code actions available at this position
lsp-quick-fix = Quick Fix
lsp-diagnostic-copied = Copied the diagnostic
lsp-actions-refactor = Refactor
lsp-actions-other = Other
lsp-rename-hint = { common-key-enter } Rename · Esc Cancel
lsp-renaming = Renaming…
lsp-rename-unavailable = The language server can’t rename the symbol at this position
lsp-edit-failed = Could not apply the edits from the language server
