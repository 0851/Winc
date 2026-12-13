//! 按语言服务器的候选顺序和目标主机上的可用工具选择安装命令。

use super::{INSTALLS, Install, Path, Platform, Way, fits_platform, way};
use crate::format::{Formatter, ToolPlace, command};
use winc_i18n::t;
use winc_lsp::Server;

const fn server(program: &'static str, ways: &'static [Way], url: &'static str) -> Install {
    Install {
        program,
        ways,
        url,
        note: None,
        package: None,
    }
}

const SERVERS: &[Install] = &[
    server(
        "rust-analyzer",
        &[way("rustup", "rustup component add rust-analyzer")],
        "https://rust-analyzer.github.io/book/installation.html",
    ),
    server(
        "basedpyright-langserver",
        &[
            way("uv", "uv tool install basedpyright"),
            way("pipx", "pipx install basedpyright"),
        ],
        "https://docs.basedpyright.com/",
    ),
    server(
        "pyright-langserver",
        &[way("npm", "npm install -g pyright")],
        "https://github.com/microsoft/pyright",
    ),
    server(
        "ty",
        &[way("uv", "uv tool install ty")],
        "https://docs.astral.sh/ty/",
    ),
    server(
        "pylsp",
        &[
            way("uv", "uv tool install python-lsp-server"),
            way("pipx", "pipx install python-lsp-server"),
        ],
        "https://github.com/python-lsp/python-lsp-server",
    ),
    server(
        "clangd",
        &[
            way("brew", "brew install llvm"),
            way("winget", "winget install LLVM.LLVM"),
        ],
        "https://clangd.llvm.org/installation",
    ),
    server(
        "gopls",
        &[way("go", "go install golang.org/x/tools/gopls@latest")],
        "https://go.dev/gopls/",
    ),
    Install {
        program: winc_lsp::TYPESCRIPT_SERVER,
        // 服务需要 TypeScript 6 的 tsserver.js；TypeScript 7 使用自己的语言服务器。
        ways: &[way(
            "npm",
            "npm install -g typescript-language-server typescript@6",
        )],
        note: Some(|| t!("lsp-install-note-typescript")),
        url: "https://github.com/typescript-language-server/typescript-language-server",
        package: None,
    },
    server(
        "oxlint",
        &[way("npm", "npm install -g oxlint")],
        "https://oxc.rs/docs/guide/usage/linter/editors",
    ),
    server(
        "vue-language-server",
        &[way("npm", "npm install -g @vue/language-server")],
        "https://github.com/vuejs/language-tools",
    ),
    server(
        "texlab",
        &[
            way("brew", "brew install texlab"),
            way("cargo", "cargo install --locked texlab"),
        ],
        "https://github.com/latex-lsp/texlab",
    ),
    server(
        "lua-language-server",
        &[
            way("brew", "brew install lua-language-server"),
            way("winget", "winget install LuaLS.lua-language-server"),
        ],
        "https://luals.github.io/",
    ),
];

/// 缺少内置服务器时可用的安装方式。包管理器不存在时只显示命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspInstall {
    /// 要安装的内置服务器。
    pub server: &'static Server,
    /// 运行命令所需的程序。
    pub via: &'static str,
    /// 供用户查看并在终端执行的命令。
    pub command: &'static str,
    /// 目标主机上是否已找到所需程序。
    pub available: bool,
}

impl LspInstall {
    /// 返回安装前应告知用户的补充说明，按当前语言生成。
    #[must_use]
    pub fn note(&self) -> Option<&'static str> {
        install_of(self.server)?.note.map(|note| note())
    }
}

fn install_of(server: &Server) -> Option<&'static Install> {
    SERVERS
        .iter()
        .chain(INSTALLS)
        .find(|install| install.program == server.name)
}

fn candidates(language: &str, configured: Option<&str>, platform: Platform) -> Vec<LspInstall> {
    let mut choices = Vec::new();
    let explicit = configured.and_then(|line| {
        winc_lsp::server_with_command(language, line).or_else(|| {
            let args = command::split(line, None).ok()?;
            let program = args.first()?.as_str();
            if program.contains(['/', '\\']) {
                return None;
            }
            let name = program.strip_suffix(".exe").unwrap_or(program);
            winc_lsp::servers_for(language).find(|server| server.name == name)
        })
    });
    let automatic = winc_lsp::auto_servers(language).filter(|_| configured.is_none());
    for server in explicit.into_iter().chain(automatic) {
        // 同时提供格式化功能的服务器共用安装方式。
        let Some(install) = install_of(server) else {
            continue;
        };
        for way in install
            .ways
            .iter()
            .filter(|w| fits_platform(w.via, platform))
        {
            choices.push(LspInstall {
                server,
                via: way.via,
                command: way.command,
                available: false,
            });
        }
    }
    choices
}

impl Formatter {
    /// 在后台批量查找目标主机的包管理器。
    /// 无法查询时不提供安装操作。
    pub fn lsp_install(
        &self,
        dir: &Path,
        language: &str,
        configured: Option<&str>,
        platform: Platform,
    ) -> Option<LspInstall> {
        let choices = candidates(language, configured, platform);
        let fallback = *choices.first()?;
        let mut names = Vec::new();
        for choice in &choices {
            if !names.iter().any(|name| name == choice.via) {
                names.push(choice.via.to_owned());
            }
        }
        let paths = self.search(&ToolPlace::of(dir), &names)?;
        let mut choices = choices.into_iter();
        let found = choices.find(|choice| {
            names
                .iter()
                .zip(&paths)
                .any(|(name, path)| name == choice.via && path.is_some())
        });
        Some(match found {
            Some(choice) => LspInstall {
                available: true,
                ..choice
            },
            None => fallback,
        })
    }
}
