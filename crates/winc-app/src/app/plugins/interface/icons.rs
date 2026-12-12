//! 读取插件图标，在后台将其栅格化为不透明度蒙版。

use cpui_render::Color;
use winc_config::plugin::ButtonIcon;
use winc_preview::{image::Pixels, svg::Drawing};

use super::*;

const ICON_LIMIT: u32 = 16 * 1024;
pub(crate) const ICON_EDGE: f32 = 16.0;

#[derive(Debug)]
struct Svg {
    text: String,
    hash: u64,
    drawing: Drawing,
    masks: Mutex<BTreeMap<u32, Arc<Pixels>>>,
    colours: Mutex<Vec<(u32, Color, Arc<Pixels>)>>,
}

/// 可按尺寸和颜色复用的插件图标。
#[derive(Debug, Clone)]
pub(crate) struct Icon(Arc<Svg>);

impl Eq for Icon {}

impl std::hash::Hash for Icon {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.0.hash);
    }
}

impl PartialEq for Icon {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.text == other.0.text
    }
}

impl Icon {
    /// 图标源文件占用的字节数。
    pub(in crate::app::plugins) fn bytes(&self) -> usize {
        self.0.text.len()
    }

    /// 在插件目录中解析图标。
    pub(in crate::app::plugins) fn of(folder: &Path, icon: &ButtonIcon) -> Option<Self> {
        match icon {
            ButtonIcon::File(path) => Self::load(folder, path),
            ButtonIcon::Builtin(name) => {
                let mut text = String::new();
                super::builtin_icon(name)?.write_svg(&mut text).ok()?;
                Self::parse(text)
            }
        }
    }

    fn load(folder: &Path, path: &Path) -> Option<Self> {
        let dest = folder.join(path);
        let mut file = folder.to_path_buf();
        for part in path.components() {
            file.push(part);
            let metadata = fs::symlink_metadata(&file).ok()?;
            if if file == dest {
                !metadata.is_file()
            } else {
                !metadata.is_dir()
            } {
                return None;
            }
        }
        let (bytes, _) = fs::read_range(&file, 0, ICON_LIMIT + 1).ok()?;
        if bytes.len() > ICON_LIMIT as usize {
            return None;
        }
        Self::parse(String::from_utf8(bytes).ok()?)
    }

    /// 返回 [`Icon::load`] 无法读取图标文件 `path` 的原因。
    fn unusable(folder: &Path, path: &Path) -> String {
        match fs::symlink_metadata(folder.join(path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                t!("settings-plugin-icon-missing").to_owned()
            }
            Ok(metadata) if metadata.is_file() && metadata.len > u64::from(ICON_LIMIT) => {
                t!("settings-plugin-icon-too-large", limit = ICON_LIMIT / 1024)
            }
            Ok(metadata) if metadata.is_file() => t!("settings-plugin-icon-invalid").to_owned(),
            _ => t!("settings-plugin-icon-not-file").to_owned(),
        }
    }

    fn parse(text: String) -> Option<Self> {
        let drawing = Drawing::parse_icon(&text).ok()?;
        if !drawing.width.is_finite() || !drawing.height.is_finite() {
            return None;
        }
        use std::hash::{Hash, Hasher};
        let mut hash = std::hash::DefaultHasher::new();
        text.hash(&mut hash);
        Some(Self(Arc::new(Svg {
            hash: hash.finish(),
            text,
            drawing,
            masks: Mutex::default(),
            colours: Mutex::default(),
        })))
    }

    /// 保留最近使用的四种尺寸与颜色组合。
    pub(crate) fn coloured(&self, edge: u32, colour: Color) -> Arc<Pixels> {
        let mut cache = self
            .0
            .colours
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, _, pixels)) = cache
            .iter()
            .find(|(size, c, _)| *size == edge && *c == colour)
        {
            return pixels.clone();
        }
        if cache.len() == 4 {
            cache.remove(0);
        }
        let pixels = Arc::new(tinted(&self.mask(edge), colour));
        cache.push((edge, colour, pixels.clone()));
        pixels
    }

    pub(in crate::app::plugins) fn mask(&self, edge: u32) -> Arc<Pixels> {
        let mut masks = self
            .0
            .masks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if masks.len() >= 4 && !masks.contains_key(&edge) {
            masks.pop_first();
        }
        Arc::clone(masks.entry(edge).or_insert_with(|| {
            let svg = &self.0.drawing;
            let scale = edge as f32 / svg.width.max(svg.height);
            let width = (svg.width * scale).round().max(1.0) as u32;
            let height = (svg.height * scale).round().max(1.0) as u32;
            Arc::new(svg.render(width, height))
        }))
    }
}

pub(in crate::app::plugins) fn load_icons(folder: &Path, plugin: &mut Plugin) -> Vec<Option<Icon>> {
    let mut by_path = BTreeMap::new();
    plugin
        .buttons
        .iter()
        .map(|button| {
            let source = button.icon.as_ref()?;
            by_path
                .entry(source)
                .or_insert_with(|| {
                    let icon = Icon::of(folder, source);
                    if icon.is_none()
                        && let ButtonIcon::File(path) = source
                    {
                        plugin.problems.push(t!(
                            "settings-plugin-button-icon",
                            path = path.to_string_lossy(),
                            reason = Icon::unusable(folder, path)
                        ));
                    }
                    icon
                })
                .clone()
        })
        .collect()
}

/// 读取各页面的 SVG 图标，顺序同清单中的页面。没有 SVG 图标的页面为 `None`，无法读取的图标
/// 记为插件的问题。
pub(in crate::app::plugins) fn load_page_icons(
    folder: &Path,
    plugin: &mut Plugin,
) -> Vec<Option<Icon>> {
    let mut problems = Vec::new();
    let icons = (plugin.pages.iter())
        .map(|page| {
            let Some(ButtonIcon::File(path)) = &page.icon else {
                return None;
            };
            let icon = Icon::load(folder, path);
            if icon.is_none() {
                problems.push(t!(
                    "settings-plugin-button-icon",
                    path = path.to_string_lossy(),
                    reason = Icon::unusable(folder, path)
                ));
            }
            icon
        })
        .collect();
    plugin.problems.extend(problems);
    icons
}

/// 一批已经栅格化的插件图标。
#[derive(Debug)]
pub struct IconResult {
    pub(super) requested: Instant,
    pub(super) masks: [Vec<Option<Arc<Pixels>>>; ButtonLocation::COUNT],
}

pub(in crate::app::plugins) fn tinted(mask: &Pixels, color: Color) -> Pixels {
    let rgb = [color.r, color.g, color.b].map(|part| (part * 255.0).round() as u8);
    let rgba = mask
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| {
            [
                rgb[0],
                rgb[1],
                rgb[2],
                (pixel[3] as f32 * color.a).round() as u8,
            ]
        })
        .collect();
    Pixels {
        width: mask.width,
        height: mask.height,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_icons_limit_size_reject_symlinks_and_reuse_raster() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
            <path fill="red" d="M0 0H20V10H0Z"/>
        </svg>"#;
        let name = Path::new("valid.svg");
        fs::write(root.join(name), svg.as_bytes()).unwrap();
        let icon = Icon::load(root, name).unwrap();
        let mask = icon.mask(16);
        assert_eq!((mask.width, mask.height), (16, 8));
        assert!(Arc::ptr_eq(&mask, &icon.mask(16)));
        let color = tinted(&mask, Color::hex(0x1188ee));
        assert_eq!(color.rgba[0..4], [0x11, 0x88, 0xee, 255]);
        let exact = format!("{svg:width$}", width = ICON_LIMIT as usize);
        fs::write(root.join(name), exact.as_bytes()).unwrap();
        assert!(Icon::load(root, name).is_some());
        let oversized = exact + " ";
        fs::write(root.join(name), oversized.as_bytes()).unwrap();
        assert!(Icon::load(root, name).is_none());
        fs::write(root.join(name), b"<svg").unwrap();
        assert!(Icon::load(root, name).is_none());
        assert!(Icon::load(root, Path::new("missing.svg")).is_none());

        #[cfg(unix)]
        {
            fs::write(root.join(name), svg.as_bytes()).unwrap();
            std::os::unix::fs::symlink(root.join(name), root.join("link.svg")).unwrap();
            assert!(Icon::load(root, Path::new("link.svg")).is_none());
            let sub = root.join("sub");
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join(name), svg.as_bytes()).unwrap();
            std::os::unix::fs::symlink(sub, root.join("link")).unwrap();
            assert!(Icon::load(root, Path::new("link/valid.svg")).is_none());
        }
    }
}
