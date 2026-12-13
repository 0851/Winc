//! 通用页的「设置文件」一组：导出配置文件，以及导入导出的文件替换当前的设置。

use super::*;
use crate::app::workspace::files::Pick;
use crate::keymap::Action;

/// 返回用 `dir` 下的 `config.json` 作为配置文件的窗口。
fn app_with_config(dir: &Path) -> App {
    let mut app = app_with(dir, false);
    app.store.config_path = Some(dir.join("config.json"));
    app
}

/// 导入后立即改用文件中的设置和快捷键，原配置另存为备份；之后在设置页中的修改写在导入的配置上。
#[test]
fn imported_settings_replace_the_current_ones() {
    let dir = search_folder("settings-transfer-import");
    let mut app = app_with_config(&dir);
    app.settings_toggle(Setting::WordWrap);
    let old = std::fs::read_to_string(dir.join("config.json")).unwrap();
    let paste = crate::keymap::shortcut(Action::Paste);
    let from = dir.join("settings.json");
    let text = r#"{
  // 换一台设备上的设置
  "editor": { "size": 18 },
  "keyboard": { "shortcuts": { "paste": ["ctrl+alt+v"] } }
}
"#;
    std::fs::write(&from, text).unwrap();

    app.on_picked(Pick::ImportSettings, Some(from));
    assert_eq!(app.config.editor_size, Some(18.0));
    assert_eq!(app.config.word_wrap, None);
    assert_eq!(app.fonts.code, 18.0);
    assert_ne!(crate::keymap::shortcut(Action::Paste), paste);
    assert_eq!(
        std::fs::read_to_string(dir.join("config.json")).unwrap(),
        text
    );
    let backup = dir.join("config.json.bak");
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), old);
    assert_eq!(app.notices.kind(), Some(NoticeKind::Info));
    let notice = app.notices.text().map(str::to_owned).unwrap();
    assert!(notice.contains(&backup.display().to_string()), "{notice}");

    app.settings_toggle(Setting::WordWrap);
    let (config, _) = Config::load_from(&dir.join("config.json"));
    assert_eq!(
        (config.editor_size, config.word_wrap),
        (Some(18.0), Some(true))
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
