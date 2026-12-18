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
    generation: u64,
    pub(crate) roots: Vec<PathBuf>,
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
        let roots = self.git.repositories.clone();
        let repo_items: Vec<_> = roots
            .iter()
            .enumerate()
            .map(|(i, root)| {
                let name = self.git_repository_name(i);
                if roots
                    .iter()
                    .enumerate()
                    .any(|(j, _)| i != j && self.git_repository_name(j) == name)
                {
                    root.display().to_string()
                } else {
                    name
                }
            })
            .collect();
        let selected_repos: Vec<_> = roots
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                if view.repositories.is_empty() {
                    view.root.as_ref() == Some(*r)
                } else {
                    view.repositories.contains(r)
                }
            })
            .map(|(i, _)| repo_items[i].clone())
            .collect();
        let repositories = if view.repositories.is_empty() {
            vec![root.clone()]
        } else {
            view.repositories.clone()
        };
        let selected = match pill {
            LogPill::Repo => &selected_repos,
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
            generation: view.generation(),
            roots,
            cancel: cancel.clone(),
            items: if pill == LogPill::Repo {
                repo_items
            } else {
                selected.clone()
            },
            selected: selected.clone(),
            loading: pill != LogPill::Repo,
        };
        self.open_git_picker(crate::app::GitAnchor::Log, Some(list));
        if pill == LogPill::Repo {
            return;
        }
        let sender = self.git.log.results.0.clone();
        self.spawn_git(UserEvent::GitLog, move |tool| {
            let result = tool.map_err(|e| unusable(&e)).and_then(|git| {
                let mut items = Vec::new();
                if pill == LogPill::Branch {
                    items.push("HEAD".to_owned());
                }
                for root in &repositories {
                    match pill {
                        LogPill::Branch => {
                            items.extend(git.branches(root, &cancel)?.into_iter().map(|b| {
                                format!(
                                    "refs/{}/{}",
                                    if b.remote { "remotes" } else { "heads" },
                                    b.name
                                )
                            }));
                            items.extend(
                                git.tags(root, &cancel)?
                                    .into_iter()
                                    .map(|tag| format!("refs/tags/{tag}")),
                            );
                        }
                        LogPill::Author => items.extend(git.log_authors(root, &cancel)?),
                        _ => items.extend(git.log_paths(root, &cancel)?),
                    }
                }
                Ok(items)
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
                if list.pill == LogPill::Branch {
                    for chosen in &mut list.selected {
                        let candidates: Vec<_> = items
                            .iter()
                            .filter(|item| {
                                ["refs/heads/", "refs/remotes/", "refs/tags/"].iter().any(
                                    |prefix| item.strip_prefix(prefix) == Some(chosen.as_str()),
                                )
                            })
                            .collect();
                        if let [one] = candidates.as_slice() {
                            *chosen = (*one).clone();
                        }
                    }
                    list.items = list.selected.clone();
                }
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
            || self.log_view().is_none_or(|v| {
                v.root.as_ref() != Some(&list.root) || v.generation() != list.generation
            })
        {
            return;
        }
        if list.pill == LogPill::Repo {
            let roots = list
                .items
                .iter()
                .zip(&list.roots)
                .filter(|(item, _)| list.selected.contains(item))
                .map(|(_, root)| root.clone())
                .collect();
            self.set_log_repositories(roots);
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
