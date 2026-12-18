//! 日志筛选的多选草稿。搜索与勾选只修改草稿，确认后一次更新查询。

use super::*;
use crate::app::input::palette::{needle, rate};

pub(crate) struct LogChoices {
    pub(crate) pill: LogPill,
    pub(crate) items: Vec<String>,
    pub(crate) selected: Vec<String>,
    pub(crate) loading: bool,
    doc: DocumentId,
    root: PathBuf,
    cancel: Cancel,
}

impl Drop for LogChoices {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl App {
    pub(in crate::app) fn open_log_choices(&mut self, pill: LogPill) {
        let Some(doc) = self.log_doc() else { return };
        let Some(view) = doc.log.as_deref() else {
            return;
        };
        let Some(root) = view.root.clone() else {
            return;
        };
        let selected = match pill {
            LogPill::Branch => &view.query.branches,
            LogPill::Author => &view.query.authors,
            LogPill::Path => &view.query.paths,
            _ => return,
        };
        let cancel = Cancel::default();
        let list = LogChoices {
            pill,
            doc: doc.id,
            root: root.clone(),
            cancel: cancel.clone(),
            items: selected.clone(),
            selected: selected.clone(),
            loading: true,
        };
        self.open_git_picker(crate::app::GitAnchor::Log, Some(list));
        if pill == LogPill::Branch {
            let mut refs = vec!["HEAD".to_owned()];
            refs.extend(self.git.branches.iter().map(|b| b.name.clone()));
            refs.extend(self.git.tags.iter().cloned());
            self.log_choices_arrived(Ok(refs));
            return;
        }
        let sender = self.git.log.results.0.clone();
        self.spawn_git(UserEvent::GitLog, move |tool| {
            let result = tool.map_err(|e| unusable(&e)).and_then(|git| match pill {
                LogPill::Author => git.log_authors(&root, &cancel),
                _ => git.log_paths(&root, &cancel),
            });
            let _ = sender.send(Loaded::Choices { cancel, result });
        });
    }

    pub(super) fn log_choices_arrived(&mut self, result: Result<Vec<String>, String>) {
        let Some(list) = &mut self.overlays.picker.log_choices else {
            return;
        };
        list.loading = false;
        match result {
            Ok(items) => {
                list.items.extend(items);
                let mut seen = HashSet::new();
                list.items.retain(|s| seen.insert(s.clone()));
            }
            Err(error) => self.flash(error),
        }
        self.picker_refresh();
        self.relayout();
        self.request_redraw();
    }

    pub(in crate::app) fn refresh_log_choices(&mut self) {
        let picker = &mut self.overlays.picker;
        let Some(list) = &picker.log_choices else {
            return;
        };
        let search = needle(picker.input.text());
        if search.is_empty() {
            picker.hits = (0..list.items.len()).collect();
        } else {
            let mut matches: Vec<_> = list
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| Some((rate(&search, item)?, i)))
                .collect();
            matches.sort_unstable();
            picker.hits = matches.into_iter().map(|(_, i)| i).collect();
        }
    }

    pub(in crate::app) fn toggle_log_choice(&mut self) {
        let picker = &mut self.overlays.picker;
        let Some(list) = &mut picker.log_choices else {
            return;
        };
        let Some(&i) = picker.hits.get(picker.selected) else {
            return;
        };
        let item = &list.items[i];
        if let Some(at) = list.selected.iter().position(|s| s == item) {
            list.selected.remove(at);
        } else {
            list.selected.push(item.clone());
        }
        self.request_redraw();
    }

    pub(in crate::app) fn apply_log_choices(&mut self) {
        let Some(mut list) = self.overlays.picker.log_choices.take() else {
            return;
        };
        self.close_picker();
        if self.log_doc().map(|d| d.id) != Some(list.doc)
            || self.active_log_root() != Some(&list.root)
        {
            return;
        }
        let selected = std::mem::take(&mut list.selected);
        self.change_log_query(|q| match list.pill {
            LogPill::Branch => {
                q.branch_scope = BranchScope::All;
                q.branches = selected;
            }
            LogPill::Author => q.authors = selected,
            LogPill::Path => q.paths = selected,
            _ => {}
        });
    }
}
