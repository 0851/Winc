# 更新提示

这一版从上游 `DEEIX-AI/Winc` 的 `dev` 同步了 3 个 CI 提交：新增按贡献者限制同时打开与 24 小时内新建 PR 数量的 `PR rate limit` 与 `workflow_dispatch` 全仓扫描、抽出共享的维护者/所有者身份判定 `maintainers.js`，并让 `Drafts` 尊重维护者手动标记 ready 或重新打开的操作；`CONTRIBUTING.md` 补上了相应规则说明。

本分支同时补了 `.github/scripts/tests/maintainers.test.js`：用 `node --test .github/scripts/tests/maintainers.test.js` 运行，14 个用例直接驱动 `maintainers.js` 与 `pr-limit.js`，覆盖权限缓存、手动全仓扫描、并发与 24 小时上限、机器人与维护者豁免、已有机器人评论复用。

这是本地 fork 的自用构建，版本号仍为 `0.3.1030`，以文件名中的提交号区分；adhoc 签名、不检查更新、未打包 Windows 远端服务程序。
