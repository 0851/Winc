//! 按完整文件名和扩展名查询的文件类型表。

use std::borrow::Cow;
use std::collections::BTreeMap;

/// 按文件名查询的表：完整文件名、含多段的扩展名和单段扩展名各记一组值。
///
/// 查询依次尝试完整文件名（区分大小写）、含多段的扩展名（最长的匹配优先）和单段扩展名。扩展名
/// 不区分大小写，文件名中扩展名之前的部分不能为空，因此 `.blade.php` 没有扩展名 `blade.php`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileNames<T> {
    extensions: BTreeMap<String, T>,
    /// 含多段的扩展名（如 `blade.php`），按长度从长到短排列。
    compound: Vec<(String, T)>,
    names: BTreeMap<String, T>,
}

impl<T> Default for FileNames<T> {
    fn default() -> Self {
        Self {
            extensions: BTreeMap::new(),
            compound: Vec::new(),
            names: BTreeMap::new(),
        }
    }
}

impl<T> FileNames<T> {
    /// 创建一个空的查询表（可用于 `static` 初始化）。
    pub const fn empty() -> Self {
        Self {
            extensions: BTreeMap::new(),
            compound: Vec::new(),
            names: BTreeMap::new(),
        }
    }

    /// 表中是否没有任何条目。
    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty() && self.compound.is_empty() && self.names.is_empty()
    }

    /// 登记一个扩展名（`exact` 为假，不带点号，可含多段）或完整文件名。已有条目时保留原值并
    /// 返回否。
    pub fn insert(&mut self, name: &str, exact: bool, value: T) -> bool {
        use std::collections::btree_map::Entry;

        if !exact && name.contains('.') {
            let name = name.to_ascii_lowercase();
            if self.compound.iter().any(|(ext, _)| *ext == name) {
                return false;
            }
            let at = self
                .compound
                .partition_point(|(ext, _)| ext.len() >= name.len());
            self.compound.insert(at, (name, value));
            return true;
        }
        let (table, name) = if exact {
            (&mut self.names, name.to_owned())
        } else {
            (&mut self.extensions, name.to_ascii_lowercase())
        };
        if let Entry::Vacant(entry) = table.entry(name) {
            entry.insert(value);
            true
        } else {
            false
        }
    }

    /// 返回文件名 `file_name` 对应的值。扩展名不含大写字母时不分配内存。
    pub fn get(&self, file_name: &str) -> Option<&T> {
        if self.is_empty() {
            return None;
        }
        self.names
            .get(file_name)
            .or_else(|| self.compound_value(file_name))
            .or_else(|| {
                let (stem, ext) = file_name.rsplit_once('.')?;
                if stem.is_empty() || ext.is_empty() {
                    return None;
                }
                let ext: Cow<'_, str> = if ext.bytes().any(|b| b.is_ascii_uppercase()) {
                    Cow::Owned(ext.to_ascii_lowercase())
                } else {
                    Cow::Borrowed(ext)
                };
                self.extensions.get(ext.as_ref())
            })
    }

    /// 文件名以含多段的扩展名结尾，且之前的部分不为空时，返回对应的值。
    fn compound_value(&self, file_name: &str) -> Option<&T> {
        self.compound
            .iter()
            .find(|(ext, _)| super::matches_compound(file_name, ext))
            .map(|(_, value)| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_prefer_exact_name_then_longest_compound_then_extension() {
        let mut names = FileNames::empty();
        assert!(names.is_empty());
        assert!(names.insert("Makefile", true, "make"));
        assert!(names.insert("blade.php", false, "blade"));
        assert!(names.insert("php.blade.php", false, "long"));
        assert!(names.insert("php", false, "php"));
        assert!(names.insert("md", false, "md"));
        assert!(!names.insert("php", false, "dup"));
        assert!(!names.insert("Makefile", true, "dup"));

        assert_eq!(names.get("Makefile"), Some(&"make"));
        assert_eq!(names.get("makefile"), None);
        assert_eq!(names.get("a.php"), Some(&"php"));
        assert_eq!(names.get("a.PHP"), Some(&"php"));
        assert_eq!(names.get("a.blade.php"), Some(&"blade"));
        assert_eq!(names.get("a.php.blade.php"), Some(&"long"));
        assert_eq!(names.get("a.PHP.BLADE.PHP"), Some(&"long"));
        assert_eq!(names.get(".php"), None);
        assert_eq!(names.get("a."), None);
        assert_eq!(names.get("Makefile.bak"), None);
        assert_eq!(names.get("readme"), None);
    }

    #[test]
    fn a_compound_extension_does_not_match_a_bare_name() {
        let mut names = FileNames::empty();
        assert!(names.insert("tar.gz", false, "archive"));
        assert!(names.insert("gz", false, "gz"));
        assert_eq!(names.get("a.tar.gz"), Some(&"archive"));
        assert_eq!(names.get("tar.gz"), Some(&"gz"));
        assert_eq!(names.get("a.gz"), Some(&"gz"));
    }
}
