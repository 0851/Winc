//! 同一进程的语言服务器许可，以及状态文件回执的顺序。

use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use winc_config::LspState;

use crate::app::App;

#[derive(Debug, Default)]
pub(crate) struct Policy {
    value: OnceCell<RefCell<LspState>>,
    next: Cell<u64>,
    applied: Cell<u64>,
    /// 未落盘的许可变更仍在本进程有效，磁盘中的旧值不能将其撤销。
    pub(crate) write_failed: Arc<AtomicBool>,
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
        if *current == *stored {
            // 其他写入已使磁盘与内存一致，可重新接收后续变更。
            self.applied.set(ticket);
            self.write_failed.store(false, Ordering::Release);
            return Vec::new();
        }
        if self.write_failed.load(Ordering::Acquire) {
            return Vec::new();
        }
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
        current.clone_from(stored);
        excluded
    }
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
