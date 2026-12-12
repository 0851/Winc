//! 文件页面显式请求的本地输入快照，只允许读取标签原有的文件。

use super::*;
use views::wire::{Input, Lease};

#[derive(Debug)]
pub(in crate::app::plugins::code) struct Content {
    pub(in crate::app::plugins::code) bound: Receipt,
    pub(in crate::app::plugins::code) plugin: String,
    ready: Arc<AtomicBool>,
    file: Arc<Mutex<Option<Lease>>>,
    alive: Arc<()>,
}

impl Content {
    pub(in crate::app::plugins::code) fn ready(&self) -> bool {
        self.bound.valid() && self.ready.load(Ordering::Acquire)
    }
    pub(in crate::app::plugins::code) fn release(&self) {
        if let Ok(mut f) = self.file.try_lock()
            && let Some(lease) = f.take()
        {
            winc_editor::background::spawn(move || drop(lease));
        }
    }
}
impl Drop for Content {
    fn drop(&mut self) {
        self.release()
    }
}

impl App {
    pub(super) fn stage_content(
        &mut self,
        plugin: &str,
        id: Json,
        tab: DocumentId,
        path: PathBuf,
        disk: DiskVersion,
        bound: Receipt,
    ) {
        let method = "winc/readFile";
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let code = &mut plugins.code;
        if code
            .staged
            .get(&tab)
            .is_some_and(|c| Arc::strong_count(&c.file) > 1)
            || code.saving.iter().any(|p| p.tab == tab)
            || self.editor.document(tab).is_none_or(|d| d.is_dirty())
        {
            return self.code_answer(plugin, id, method, Err(write_conflict()));
        }
        let Some(room) = code.reserve_stage(views::FILE) else {
            return self.code_answer(
                plugin,
                id,
                method,
                Err((BUSY, t!("plugin-log-code-busy", count = MAX_JOBS))),
            );
        };
        let state = Content {
            bound: bound.clone(),
            plugin: plugin.into(),
            ready: Default::default(),
            file: Default::default(),
            alive: Arc::new(()),
        };
        let holder = state.file.clone();
        let ready = state.ready.clone();
        let input = Input {
            path,
            root: None,
            deadline: Instant::now() + FILE_TIMEOUT,
            bound: bound.clone(),
            alive: Arc::downgrade(&state.alive),
        };
        code.staged.insert(tab, state);
        let token = views::serial();
        self.code_spawn(
            plugin,
            (id, method),
            None,
            false,
            bound,
            move |cancel, bound| {
                let alive = input.alive.clone();
                let lease = Lease::reserved(Some(input), room)
                    .ok_or_else(|| (FAILED, t!("plugin-view-failed").to_owned()))?;
                if cancel.is_cancelled() || !bound.valid() || alive.strong_count() == 0 {
                    return Err(lost());
                }
                let handle = lease.json(token, true).ok_or_else(denied)?;
                let mut version = disk.try_lock().map_err(|_| write_conflict())?;
                if version.is_some() && *version != lease.version {
                    return Err(write_conflict());
                }
                *version = lease.version;
                *holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(lease);
                ready.store(true, Ordering::Release);
                Ok(Payload::File(Json::object([("content", handle)])))
            },
        );
    }
}
