//! 同一进程的语言服务器许可，以及状态文件回执的顺序。

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use winc_config::{Json, LspState};

use crate::app::App;

use super::prompt::{path_identity, record_in_projects};

#[derive(Debug, Default)]
pub(crate) struct Policy {
    value: OnceCell<RefCell<LspState>>,
    next: Cell<u64>,
    applied: Cell<u64>,
    /// 未落盘的项目；写入线程须在回执送达前登记失败。
    pub(crate) failed_writes: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl Policy {
    pub(crate) fn state(&self, initial: &LspState) -> &RefCell<LspState> {
        self.value.get_or_init(|| RefCell::new(initial.clone()))
    }

    pub(crate) fn recover_into(&self, state: &mut LspState) {
        if let Some(value) = self.value.get() {
            state.clone_from(&value.borrow());
        }
    }

    /// 各窗口的本地选择和状态文件任务使用同一顺序。
    pub(crate) fn ticket(&self) -> u64 {
        let next = self.next.get() + 1;
        self.next.set(next);
        next
    }

    pub(crate) fn change(
        &self,
        initial: &LspState,
        edit: impl FnOnce(&mut LspState) -> bool,
    ) -> bool {
        let changed = edit(&mut self.state(initial).borrow_mut());
        if changed {
            self.applied.set(self.ticket());
        }
        changed
    }

    /// 只接收排在已生效许可之后的成功回执，返回新加入的项目级例外。
    fn observe(&self, ticket: u64, initial: &LspState, stored: &LspState) -> Vec<PathBuf> {
        if ticket <= self.applied.get() {
            return Vec::new();
        }
        let mut current = self.state(initial).borrow_mut();
        let mut stored = stored.clone();
        self.preserve_failed_projects(&current, &mut stored);
        self.applied.set(ticket);
        // 项目此前已免提示也可能刚被停用；两种决定不能按同一例外去重。
        let excluded = stored
            .disabled
            .iter()
            .filter(|root| !current.is_disabled(root))
            .chain(
                stored
                    .ignored
                    .iter()
                    .filter(|root| !current.excludes(root) && !stored.is_disabled(root)),
            )
            .cloned()
            .collect();
        *current = stored;
        excluded
    }

    /// 只保留未落盘项目的本地决定；别的项目继续采用文件中的状态。
    fn preserve_failed_projects(&self, current: &LspState, stored: &mut LspState) {
        let mut failed = self
            .failed_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        failed.retain(|root| {
            let project = [path_identity(root)];
            let local = project_approvals(current, &project);
            if local == project_approvals(stored, &project)
                && current.ignored.contains(root) == stored.ignored.contains(root)
                && current.disabled.contains(root) == stored.disabled.contains(root)
            {
                return false;
            }
            stored
                .approved
                .retain(|record| !record_in_projects(record, &project));
            stored.approved.extend(local.into_iter().cloned());
            for (local, disk) in [
                (&current.ignored, &mut stored.ignored),
                (&current.disabled, &mut stored.disabled),
            ] {
                disk.retain(|path| path != root);
                if local.contains(root) {
                    disk.push(root.clone());
                }
            }
            true
        });
    }
}

fn project_approvals<'a>(state: &'a LspState, project: &[Json]) -> BTreeSet<&'a String> {
    state
        .approved
        .iter()
        .filter(|record| record_in_projects(record, project))
        .collect()
}

impl App {
    /// 更新由其他实例写入的许可，并让早于该停用决定的启动请求失效。
    pub(in crate::app) fn observe_lsp_state(&mut self, ticket: u64, stored: &LspState) {
        let excluded = self
            .link
            .shared
            .lsp_policy
            .observe(ticket, &self.state.lsp, stored);
        if !excluded.is_empty() {
            self.apply_lsp_project_exclusions(excluded);
        }
    }
}
