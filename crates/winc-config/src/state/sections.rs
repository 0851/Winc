//! 现场中插件收缩栏的展开状态和高度。

use crate::Json;

/// 文件树下方的一个插件收缩栏。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionSection {
    /// 插件标识。
    pub plugin: String,
    /// 插件内的页面标识。
    pub page: String,
    /// 是否展开。
    pub open: bool,
    /// 展开时页面的高度（逻辑像素），0 表示默认值。
    pub height: f32,
}

/// 返回各收缩栏 `sections` 的 JSON。
pub(super) fn sections_json(sections: &[SessionSection]) -> Json {
    let item = |section: &SessionSection| {
        Json::object([
            ("plugin", Json::String(section.plugin.clone())),
            ("page", Json::String(section.page.clone())),
            ("open", Json::Bool(section.open)),
            ("height", Json::Number(f64::from(section.height))),
        ])
    };
    Json::Array(sections.iter().map(item).collect())
}

/// 读取 [`sections_json`] 写入的各收缩栏，缺少插件或页面标识的略去。
pub(super) fn read_sections(value: Option<&Json>) -> Vec<SessionSection> {
    let items = value.and_then(Json::as_array).unwrap_or_default();
    (items.iter())
        .filter_map(|item| {
            Some(SessionSection {
                plugin: item.get("plugin")?.as_str()?.to_owned(),
                page: item.get("page")?.as_str()?.to_owned(),
                open: item.get("open").and_then(Json::as_bool) == Some(true),
                height: (item.get("height").and_then(Json::as_number))
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .map_or(0.0, |n| n as f32),
            })
        })
        .collect()
}
