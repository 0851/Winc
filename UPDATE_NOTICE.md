# 更新提示

这一版从上游 `DEEIX-AI/Winc` 的 `dev` 同步了 20 个非合并提交（含合并提交共 23 个），主要内容：

- 差异视图：并排差异支持按改动对齐，点击直接定位到行，光标在差异中平滑移动，并可从差异视图复制代码引用（左侧旧行号会换算到右侧文件）；查找匹配改为淡黄/亮橙琥珀双层对比，概览标尺使用独立颜色，查找匹配不再与选区底色叠加。
- 编辑器与命令：新增「转到最后一个标签页」命令（`SelectLastTab`），可导入 VS Code 的 `lastEditorInGroup`；Vim 普通模式 `K` 显示 LSP 悬停信息；格式化与修复命令支持 `{winc-dir}` 占位符（仅本机工具）；文件树在 IDEA、VS Code、Eclipse 预设中统一绑定剪切快捷键；最近打开目录上限提高到 150，最近文件仍为 50。
- 主题：自定义主题新增 `tintedRows` 开关，关闭时文件树、搜索结果和 Git 列表的选中行使用中性灰；调整差异底色与查找高亮配色。
- 终端与平台：Windows 支持 Git Bash 与 MSYS2 的 shell 集成，识别 MSYS 安装并在 Windows 路径与 POSIX 路径之间换算；Windows 环境变量名按不区分大小写处理；Windows 便携版按数据目录派生 `AppUserModelID`，任务栏图标按目录独立分组；修复 macOS 系统菜单取消后的上下文菜单残留。
- 预览与页面：Mermaid 连线不再穿过其他连线的文字；插件页面文字批注按词边界折行；页面字段缓存在两帧之间变大时按当前容量重新结算。

本分支同时补充了这些改动的回归测试：`diff_view` 的旧新行号映射与对齐模式、格式化 `{winc-dir}` 展开、MSYS 路径与 shell 识别、自定义主题 `tintedRows`、最近目录/文件上限、文件树剪切快捷键与 `SelectLastTab` 元数据、Vim `K` 悬停命令、复制代码引用的选区行号，以及插件页面字段缓存结算；`winc-app` 增加了「转到最后一个标签页」与差异视图复制引用的快照测试。

验证：`cargo test -p winc-editor -p winc-pty -p winc-theme -p winc-config -p winc-keymap -p winc-vim -p winc-typeset -p winc-app --lib --locked` 全部通过（8 个测试目标，1222 个用例通过、17 个忽略）；`cargo test -p winc-vim --test commands --locked` 5 个用例全部通过；改动文件通过 `rustfmt --check` 与 `git diff --check`。

这是本地 fork 的自用构建，版本号仍为 `0.3.1030`，以文件名中的提交号区分；adhoc 签名、不检查更新、未打包 Windows 远端服务程序。
