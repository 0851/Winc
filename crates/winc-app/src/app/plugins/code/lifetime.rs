//! 运行记录、文档订阅和后台任务随进程一起释放。

use super::*;
use crate::app::plugins::logs::stamped;
use crate::app::plugins::pages::Editing;

pub(super) const MAX_CRASHES: usize = 256;

impl Process {
    /// 同步撤销授权并发出终止信号，容器交给后台回收。
    fn stop(&mut self) {
        self.phase = Phase::Failed;
        if let Some(peer) = &self.peer {
            peer.terminate();
        }
        self.launch.take();
        self.revoke();
    }
}

impl App {
    /// 退出前需要统一停止的插件，包括仍在查找程序的启动任务。
    pub(in crate::app) fn has_code_processes(&self) -> bool {
        self.plugins
            .as_ref()
            .is_some_and(|p| !p.code.running.is_empty())
    }

    /// 只允许当前运行的进程分派消息。
    pub(super) fn code_dispatching(&self, plugin: &str, generation: u64) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|p| p.running() && p.generation == generation)
    }

    /// 列出本窗口中尚未保存、正在组字或仍有在途保存请求的文件页面所属插件。
    pub(crate) fn dirty_plugin_pages(&self) -> impl Iterator<Item = &str> {
        let composing = self.composing_page();
        self.plugins
            .iter()
            .flat_map(|plugins| plugins.pages.iter())
            .filter(|page| page.file.is_some() && !page.detached())
            .filter(move |page| {
                self.editor
                    .page_index(page.doc)
                    .is_some_and(|i| self.editor.documents[i].is_dirty())
                    || composing == Some(page.doc)
                    || self.page_request_pending(page.doc)
            })
            .map(|page| page.plugin.as_str())
    }

    /// 有未保存的文件页面（含其他窗口）时暂停主动停止操作。
    pub(in crate::app) fn keep_editing_pages(&mut self, plugin: Option<&str>) -> bool {
        let other = self
            .link
            .shared
            .has_other_dirty_plugin_page(self.link.key, plugin);
        let affected = |page: &super::super::pages::PluginPage| {
            page.file.is_some() && !page.detached() && plugin.is_none_or(|id| id == page.plugin)
        };
        let local = if self
            .plugins
            .as_ref()
            .is_some_and(|plugins| plugins.pages.iter().any(affected))
        {
            self.flush_page_inputs();
            let composing = self.composing_page();
            self.plugins.as_ref().is_some_and(|plugins| {
                plugins
                    .pages
                    .iter()
                    .filter(|page| affected(page))
                    .any(|page| {
                        self.editor
                            .page_index(page.doc)
                            .is_some_and(|i| self.editor.documents[i].is_dirty())
                            || composing == Some(page.doc)
                            || self.page_request_pending(page.doc)
                    })
            })
        } else {
            false
        };
        let keep = other || local;
        if keep {
            self.notify(NoticeKind::Error, t!("plugin-page-finish-editing"));
        }
        keep
    }

    /// 权限或进程失效后保留未保存的内容，后续进程不能接管这些标签。
    pub(in crate::app::plugins) fn detach_pages(&mut self, plugin: Option<&str>) {
        self.flush_page_inputs();
        let composing = self.composing_page();
        if let Some((doc, _, _)) = self.plugins.as_ref().and_then(|p| p.pages.interaction)
            && self
                .plugin_page(doc)
                .is_some_and(|p| plugin.is_none_or(|name| p.plugin == name))
        {
            self.clear_page_target(doc);
        }
        if let Some(id) = self.plugins.as_ref().and_then(|p| p.pages.typing)
            && self
                .plugin_page(id)
                .is_some_and(|p| plugin.is_none_or(|name| p.plugin == name))
        {
            if self.focus == Focus::PageField {
                self.leave_page_field(id);
            } else if let Some(plugins) = &mut self.plugins {
                plugins.pages.typing = None;
            }
        }
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        plugins.timers.retire_animations(&plugins.pages, plugin);
        let mut retained = Vec::new();
        let mut released = Vec::new();
        let (mut chars, mut bytes) = (0, 0);
        for page in plugins
            .pages
            .iter_mut()
            .filter(|page| !page.detached() && plugin.is_none_or(|id| id == page.plugin))
        {
            page.focus = None;
            plugins.timers.take_players(page.doc);
            let index = page
                .file
                .as_ref()
                .and_then(|_| self.editor.page_index(page.doc));
            if let Some(index) = index.filter(|&i| {
                self.editor.documents[i].is_dirty()
                    || composing == Some(page.doc)
                    || plugins.code.saving.iter().any(|p| p.tab == page.doc)
            }) {
                self.editor.documents[index].history.mark_unsaved();
                page.editing = Editing::Detached(
                    plugins
                        .code
                        .views
                        .as_ref()
                        .and_then(|v| v.recovery(page.doc)),
                );
                for input in page.active_inputs() {
                    input.field.cancel_deferred_edits();
                }
                for state in page.view.anims.values_mut() {
                    state.playing = false;
                    state.next = None;
                }
                retained.push((page.doc, page.plugin.clone()));
            } else {
                if let Some(index) = index {
                    self.editor.documents[index].revision = 0;
                }
                chars += std::mem::take(&mut page.live);
                bytes += std::mem::take(&mut page.field_bytes);
                released.push((
                    std::mem::take(&mut page.inputs),
                    std::mem::take(&mut page.controls),
                ));
                page.checkpoint = None;
                page.editing = Editing::Inactive;
                page.disk = page.file.as_ref().map(|_| Default::default());
            }
        }
        if !released.is_empty() {
            plugins.pages.field_chars -= chars;
            plugins.pages.storage.bytes -= bytes;
            winc_editor::background::spawn(move || drop(released));
        }
        if !retained.is_empty() {
            for (_, name) in retained {
                if let Some(process) = plugins.code.running.get_mut(&name)
                    && process.assets.bytes() != 0
                {
                    let task = assets::Freezing::start(
                        std::mem::take(&mut process.assets),
                        &plugins.pages,
                        &name,
                        self.link.proxy.clone(),
                    );
                    plugins.pages.freezing.push(task);
                }
            }
            self.notify(NoticeKind::Error, t!("plugin-page-detached"));
        }
    }

    /// 在更新或移除插件目录前停止进程，并返回等待其回收完成的句柄。
    pub(crate) fn stop_code_plugin_for_fs(&mut self, plugin: &str) -> Option<winc_lsp::ExitHandle> {
        let handle = self
            .plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin))
            .and_then(|p| p.peer.as_ref())
            .map(winc_lsp::Peer::exit_handle);
        self.code_remove(plugin, false);
        handle
    }

    /// 移除一次运行的全部状态，意外退出时记录插件标识与时刻。
    pub(super) fn code_remove(&mut self, plugin: &str, crashed: bool) {
        self.code_language_stop(Some(plugin));
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let code = &mut plugins.code;
        let Some(process) = code.running.get_mut(plugin) else {
            return;
        };
        for pending in code.saving.iter_mut().filter(|p| p.plugin == plugin) {
            pending.cancel(Instant::now());
        }
        code.staged.retain(|_, s| s.plugin != plugin);
        process.stop();
        let generation = process.generation;
        let followed = std::mem::take(&mut process.followed);
        self.detach_pages(Some(plugin));
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let code = &mut plugins.code;
        let removed = code.running.remove(plugin);
        let marks = code.file_marks.remove(plugin);
        let repaint = marks.is_some();
        let usage = plugins.pages.release_assets(plugin);
        winc_editor::background::spawn(move || drop((removed, usage, marks)));
        if crashed {
            if code.crashes.len() == MAX_CRASHES {
                code.crashes.pop_front();
            }
            let now = Instant::now();
            code.crashes.push_back((plugin.to_owned(), now));
            code.documents.reconsider(now);
        }
        if !followed.is_empty() {
            code.mark_epoch = code.mark_epoch.wrapping_add(1);
            code.documents.retire(plugin, generation, followed);
            self.request_redraw();
        } else if repaint {
            self.request_redraw();
        }
        self.code_asks_tick();
    }

    /// 关闭窗口或停用模块时撤销所有启动、任务及文档订阅。
    pub(crate) fn stop_code_plugins(&mut self) {
        self.code_language_stop(None);
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let mut usage = Vec::new();
        for (id, process) in &mut plugins.code.running {
            process.stop();
            usage.extend(plugins.pages.release_assets(id));
        }
        let mut code = std::mem::take(&mut plugins.code);
        code.saving.clear();
        if !code.running.is_empty()
            || !code.colors.is_empty()
            || !code.line_marks.is_empty()
            || !code.documents.retired.is_empty()
        {
            winc_editor::background::spawn(move || drop((code, usage)));
        }
        plugins.images = Default::default();
        plugins.timers = Default::default();
        self.preview.pages = Default::default();
        self.editor.watch_plugin_documents(false);
        self.code_asks_tick();
    }

    /// 无法按序交付时记录原因并终止运行。
    pub(super) fn code_transport_failed(&mut self, plugin: &str) {
        let message = t!(
            "plugin-log-code-transport",
            name = self.plugin_display_name(plugin)
        );
        self.code_log(plugin, &stamped(&message));
        self.code_remove(plugin, true);
        self.code_failed(plugin, &message);
    }

    /// 重新核对运行条件。等待项目设置时保留页面，暂停进程。
    pub(in crate::app) fn code_contributions_changed(&mut self, old: &Contributions) {
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        plugins.code.missing_programs.retain(|id| {
            old.code
                .get(id)
                .zip(plugins.active.code.get(id))
                .is_some_and(|(a, b)| a.launch == b.launch)
        });
        let loading = plugins.project.as_ref().is_some_and(|p| !p.loaded);
        let mut removed = Vec::new();
        let now = Instant::now();
        for (id, process) in &mut plugins.code.running {
            let new = plugins.active.code.get(id);
            if new.is_none()
                || old
                    .code
                    .get(id)
                    .zip(new)
                    .is_some_and(|(a, b)| a.launch != b.launch || a.grants != b.grants)
            {
                removed.push(id.clone());
                if plugins.pages.any_of(id) {
                    plugins.code.suspended.push(id.clone());
                }
            } else if let Some(new) = new
                && process.phase == Phase::Running
                && process.settings != new.settings
            {
                process.settings = new.settings.clone();
                let settings = Json::object([("settings", new.settings.clone())]);
                process.send(
                    messages::notification("winc/settingsChanged", settings),
                    now,
                );
            }
        }
        for id in removed {
            self.code_remove(&id, false);
            if loading && let Some(plugins) = self.plugins.as_mut() {
                let mut old = Vec::new();
                let mut docs = Vec::new();
                for page in plugins.pages.of_plugin_mut(&id).filter(|p| !p.detached()) {
                    docs.push(page.doc);
                    old.push(std::mem::replace(&mut page.state, PageState::Starting));
                }
                for doc in docs {
                    self.preview.pages.retire(doc, |bytes, layout| {
                        plugins.pages.storage.release(bytes, layout);
                    });
                }
                plugins.pages.release_states(&id, old);
            }
        }
        self.code_subscriptions();
    }

    /// 即使设置生效后没有可用插件，也要结束页面的等待状态。
    pub(in crate::app) fn code_settled(&mut self) {
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        if !plugins.settled() {
            return;
        }
        plugins
            .code
            .crashes
            .retain(|(id, _)| plugins.active.code.contains_key(id));
        let suspended = std::mem::take(&mut plugins.code.suspended);
        if !suspended.is_empty() {
            self.sidebar_pages_changed();
        }
        for id in suspended {
            if self.plugins.as_ref().is_some_and(|p| p.pages.any_of(&id))
                && let Err(reason) = self.code_activate(&id, false)
            {
                self.code_fail_pages(&id, &reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_program_is_not_retried_until_launch_changes() {
        let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
        app.plugins = Some(Box::default());
        let old = Contributions::default();
        app.plugins
            .as_mut()
            .unwrap()
            .code
            .missing_programs
            .insert("acme.missing".into());
        app.code_remove("acme.missing", false);
        assert!(
            !app.plugins
                .as_ref()
                .unwrap()
                .code
                .documents
                .activation_scheduled()
        );
        assert!(
            app.plugins
                .as_ref()
                .unwrap()
                .code
                .missing_programs
                .contains("acme.missing")
        );
        app.code_contributions_changed(&old);
        assert!(
            !app.plugins
                .as_ref()
                .unwrap()
                .code
                .missing_programs
                .contains("acme.missing")
        );
    }
}
