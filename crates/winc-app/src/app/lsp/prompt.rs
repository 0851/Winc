//! 启用提示与启用记录。
//!
//! 语言服务器可能运行项目中的代码（构建脚本、插件）：用户为该项目启用过同一服务器，或打开
//! 「启动所有项目的语言服务器」时直接启动，否则先给出启用提示并写明这一点。启用记录持久保存，
//! 暂不启用只在本次运行中有效。

use crate::app::{NoticeAction, NoticeKind};

use super::*;

impl ServerKey {
    /// 将根目录、可执行文件和参数编码为可持久化的标识。
    fn record(&self) -> String {
        use winc_config::Json;
        let path = |path: &std::path::Path| {
            Json::String(
                winc_lsp::file_uri(path).unwrap_or_else(|| path.to_string_lossy().into_owned()),
            )
        };
        let mut identity = vec![path(&self.root), path(&self.program)];
        identity.extend(
            self.args
                .iter()
                .map(|arg| Json::String(arg.to_string_lossy().into_owned())),
        );
        Json::Array(identity).compact()
    }
}

impl App {
    /// 分发后台查找的结果。
    pub(in crate::app) fn lsp_task(&mut self, task: Background) {
        match task {
            Background::Probe(probe) => self.lsp_probed(probe),
            Background::Semantic(result) => self.accept_lsp_semantic(result),
            Background::Manifest(result) => self.manifest_checked(result),
            Background::Workspace(result) => self.finish_lsp_workspace(result),
            Background::Checked(checked) => self.lsp_checked(checked),
        }
    }

    /// 在本次运行中为每个项目的每个服务器给出一次启用提示。
    pub(super) fn offer_lsp(&mut self, key: ServerKey) {
        let record = key.record();
        if self.link.shared.lsp.borrow().known(&key)
            || self.state.lsp_ignored.contains(&key.root)
            || !self
                .link
                .shared
                .lsp_asked
                .borrow_mut()
                .insert(record.clone())
        {
            return;
        }
        self.post_lsp_offer(key);
    }

    /// 是否不经询问直接启动 `key`：模块开启，项目未设为不再询问，且用户为该项目启用过同一服务器
    /// 或设置为启动所有项目的语言服务器。
    ///
    /// 在插件指定的存放程序的目录中找到的程序来自项目，只在用户为该项目启用过时自动启动。上次
    /// 启动失败或异常退出的服务器不再自动启动，避免每打开一个文件就重试一次。由用户启动或重新
    /// 启动时再次尝试。
    pub(super) fn auto_starts_lsp(&self, key: &ServerKey) -> bool {
        self.lsp_enabled()
            && !self.state.lsp_ignored.contains(&key.root)
            && (self.config.lsp_auto_start == Some(true) && !self.project_lsp_program(key)
                || self.state.lsp_approved.contains(&key.record()))
            && !(self.link.shared.lsp.borrow().get(key))
                .is_some_and(|server| server.client.is_none() && server.error.is_some())
    }

    /// `key` 的程序是否是查找时在插件指定的存放程序的目录里找到的。
    fn project_lsp_program(&self, key: &ServerKey) -> bool {
        self.lsp
            .probes
            .values()
            .any(|probe| probe.found_in_project(key))
    }

    /// 记下用户为该项目启用了 `key`，之后需要时直接启动。
    pub(super) fn approve_lsp(&mut self, key: &ServerKey) {
        let record = key.record();
        if !self.state.lsp_approved.contains(&record) {
            self.update_state(move |state| {
                if !state.lsp_approved.contains(&record) {
                    state.lsp_approved.push(record);
                }
            });
        }
    }

    /// 开关语言服务器模块后更新本窗口。
    ///
    /// 关闭时停止全部服务器，收起启用提示，并清除查找结果和本窗口服务器的已询问记录。开启时重新
    /// 查找已打开的文档，无需重新打开文件即可给出启用提示或自动启动。
    pub(in crate::app) fn lsp_module_changed(&mut self) {
        if self.lsp_enabled() {
            self.link.shared.lsp.borrow_mut().forget_exited();
            let ids: Vec<_> = self.editor.documents.iter().map(|doc| doc.id).collect();
            for id in ids {
                self.probe_lsp(id, false);
            }
            self.request_redraw();
            return;
        }
        self.stop_all_lsp();
        self.close_lsp_offers(|_| true);
        let mut asked = self.link.shared.lsp_asked.borrow_mut();
        for found in self.lsp.probes.values().flat_map(|probe| &probe.servers) {
            if let Some(key) = found.selected() {
                asked.remove(&key.record());
            }
            if found.guarded()
                && let Ok(own) = &found.server
            {
                asked.remove(&own.record());
            }
        }
        drop(asked);
        self.lsp.probes.clear();
        self.lsp.pending.clear();
        self.lsp.project_starts.clear();
        self.lsp.requested = None;
        self.link.shared.lsp.borrow_mut().forget_exited();
        self.request_redraw();
    }

    pub(in crate::app) fn plugin_lsp_changed(&mut self, languages: &[&str]) {
        if !self.lsp_enabled() {
            return;
        }
        let ids: Vec<_> = self
            .editor
            .documents
            .iter()
            .filter_map(|doc| {
                let language = doc.highlighter.language().id;
                let stale = self.lsp.probes.get(&doc.id).is_some_and(|probe| {
                    probe.language != language || languages.contains(&probe.language)
                });
                (stale || languages.contains(&language)).then_some(doc.id)
            })
            .collect();
        let mut unused = std::collections::HashSet::new();
        for &id in &ids {
            if let Some(probe) = self.lsp.probes.remove(&id) {
                unused.extend(probe.keys().cloned());
            }
            self.lsp.pending.remove(&id);
        }
        for key in self.lsp.probes.values().flat_map(Probe::keys) {
            unused.remove(key);
        }
        self.close_lsp_offers(|key| unused.contains(key));
        if self
            .lsp
            .requested
            .as_ref()
            .is_some_and(|key| unused.contains(key))
        {
            self.lsp.requested = None;
        }
        self.sync_lsp_documents();
        let owner = self.lsp_owner();
        let hub = self.lsp_hub();
        for key in &unused {
            hub.borrow_mut().leave_server(key, owner);
        }
        for id in ids {
            self.probe_lsp(id, false);
        }
    }

    /// 收起服务器满足 `offered` 的启用提示。
    fn close_lsp_offers(&mut self, offered: impl Fn(&ServerKey) -> bool) {
        let ids: Vec<_> = self
            .notices
            .cards()
            .iter()
            .filter_map(|notice| match &notice.action {
                Some(NoticeAction::EnableLsp(key)) if offered(key) => Some(notice.id),
                _ => None,
            })
            .collect();
        for id in ids {
            self.close_notice(id);
        }
    }

    /// 打开「启动所有项目的语言服务器」时，为窗口中已找到服务器的文档启动服务器，并收起这些
    /// 服务器的启用提示。
    pub(in crate::app) fn auto_start_lsp(&mut self) {
        let mut keys: Vec<ServerKey> = Vec::new();
        for doc in self
            .editor
            .documents
            .iter()
            .filter(|doc| doc.supports_lsp())
        {
            for key in self.lsp.automatic_servers(doc.id) {
                if self.auto_starts_lsp(key) && !keys.contains(key) {
                    keys.push(key.clone());
                }
            }
        }
        self.close_lsp_offers(|offered| keys.contains(offered));
        for key in keys {
            self.start_lsp(key);
        }
    }

    /// 点击状态栏时，为文档尚未启动的服务器重新给出启用提示。
    ///
    /// 不受本次会话已询问和本项目不再询问的限制。提示已在显示时不重复添加。没有可启动的服务器时
    /// 返回 `false`，由调用方改为弹出状态菜单。
    pub(in crate::app) fn reoffer_lsp(&mut self, id: DocumentId) -> bool {
        let hub = self.lsp_hub();
        let keys: Vec<ServerKey> = (self.lsp.automatic_servers(id))
            .filter(|key| !hub.borrow().known(key))
            .cloned()
            .collect();
        if keys.is_empty() {
            return false;
        }
        for key in keys {
            let showing = self.notices.cards().iter().any(|notice| {
                matches!(&notice.action, Some(NoticeAction::EnableLsp(offered)) if *offered == key)
            });
            if !showing {
                self.lsp.requested = Some(key.clone());
                self.post_lsp_offer(key);
            }
        }
        true
    }

    /// 在提示栈中给出启用服务器的选择，说明一行写明服务器可能运行项目中的代码。
    ///
    /// 关闭提示或提示到期即为暂不启用。
    pub(super) fn post_lsp_offer(&mut self, key: ServerKey) {
        let requested = self.lsp.requested.as_ref() == Some(&key);
        if requested {
            self.lsp.requested = None;
        }
        if !self.lsp_enabled()
            || self.link.shared.lsp.borrow().known(&key)
            || (!requested && self.state.lsp_ignored.contains(&key.root))
            || !self
                .editor
                .documents
                .iter()
                .any(|doc| self.lsp.uses(doc.id, &key))
        {
            return;
        }
        let project = winc_editor::file_name(&key.root)
            .unwrap_or_else(|| winc_editor::display_path(&key.root, None).into());
        let text = t!("lsp-offer", server = key.name(), project = project.as_ref());
        let trust = t!("lsp-offer-trust");
        self.notify_detailed(NoticeKind::Info, text, trust, NoticeAction::EnableLsp(key));
    }

    /// 借用导航来源时只返回本项目的服务器，否则同时返回当前服务器和本项目的服务器。
    fn lsp_keys(&self, id: DocumentId) -> Vec<&ServerKey> {
        let mut keys: Vec<_> = self.lsp.project_servers(id).collect();
        for own in self.lsp.own_keys(id) {
            if !keys.contains(&own) {
                keys.push(own);
            }
        }
        keys
    }

    /// 是否用户为文档 `id` 的项目启用过它使用的服务器或项目自身的服务器。
    pub(super) fn lsp_approved(&self, id: DocumentId) -> bool {
        (self.lsp_keys(id).iter()).any(|key| self.state.lsp_approved.contains(&key.record()))
    }

    /// 停用文档 `id` 的服务器：停止服务器并移除其记录，清除启用记录和本次运行的已询问记录。
    ///
    /// 服务器由各窗口共用，其他窗口同样停止使用。之后查找到该服务器时重新给出启用提示。
    pub(super) fn revoke_lsp(&mut self, id: DocumentId) {
        let keys = self.lsp_keys(id);
        let roots: std::collections::HashSet<_> = keys.iter().map(|key| key.root.clone()).collect();
        let records: Vec<String> = keys.into_iter().map(ServerKey::record).collect();
        let mut asked = self.link.shared.lsp_asked.borrow_mut();
        for record in &records {
            asked.remove(record);
        }
        drop(asked);
        if (self.state.lsp_approved.iter()).any(|record| records.contains(record)) {
            self.update_state(move |state| {
                state
                    .lsp_approved
                    .retain(|record| !records.contains(record));
            });
        }
        let used: Vec<ServerKey> = self.lsp.project_servers(id).cloned().collect();
        for key in &used {
            self.lsp_hub().borrow_mut().revoke(key, self.lsp_owner());
        }
        let mut detached = false;
        for root in roots {
            detached |= self.disable_lsp_project(&root);
        }
        if detached && !self.lsp_hub().borrow().has_mail(self.lsp_owner()) {
            self.sync_lsp_documents();
        } else if !used.is_empty() {
            self.receive_lsp();
        }
        self.request_redraw();
    }

    /// 写入本项目不再询问的选择。
    pub(super) fn silence_lsp(&mut self, key: ServerKey) {
        let root = key.root;
        self.disable_lsp_project(&root);
        self.close_lsp_offers(|offered| offered.root == root);
        self.update_state(move |state| {
            if !state.lsp_ignored.contains(&root) {
                state.lsp_ignored.push(root);
            }
        });
    }
}
