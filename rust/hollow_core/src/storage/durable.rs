//! What makes a file that takes another's name survive a power cut: its bytes on disk
//! before the rename, the rename itself after it.

use std::path::Path;

/// The bytes written to `path` so far are on disk when this returns.
pub(crate) fn sync_file(path: &Path) -> std::io::Result<()> {
    // Windows flushes only through a handle that may write.
    std::fs::OpenOptions::new().write(true).open(path)?.sync_all()?;
    #[cfg(test)]
    steps::note(steps::Step::Bytes, path);
    Ok(())
}

/// The name `path` just took is on disk. Best effort: a lost name is a missing file, or the
/// older copy it replaced. `replaced` = there was one, whose key goes next: Windows
/// journals names in order but late, and a sync of the file brings its journal along.
pub(crate) fn sync_name(path: &Path, replaced: bool) {
    #[cfg(test)]
    steps::note(steps::Step::Name, path);
    write_name(path, replaced);
}

/// [`sync_name`] on a thread of its own, which nobody waits for, then `after`. In place
/// when the system gives no thread.
pub(crate) fn sync_name_soon(path: &Path, replaced: bool, after: impl Fn() + Clone + Send + 'static) {
    #[cfg(test)]
    steps::note(steps::Step::Soon, path);
    let (named, then) = (path.to_path_buf(), after.clone());
    let spawned = std::thread::Builder::new().spawn(move || {
        write_name(&named, replaced);
        then();
    });
    if spawned.is_err() {
        write_name(path, replaced);
        after();
    }
}

fn write_name(path: &Path, replaced: bool) {
    #[cfg(unix)]
    {
        let _ = replaced;
        if let Some(dir) = path.parent()
            && let Ok(dir) = std::fs::File::open(dir)
        {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    if replaced && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.sync_all();
    }
}

/// TEST-ONLY: what this thread synced, in order, by file name.
#[cfg(test)]
pub(crate) mod steps {
    use std::cell::RefCell;
    use std::path::Path;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Step {
        Bytes,
        Name,
        Soon,
    }

    thread_local! {
        static STEPS: RefCell<Vec<(Step, String)>> = const { RefCell::new(Vec::new()) };
    }

    thread_local! {
        static AT_NAME: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    /// Runs `f` just before the next names are synced: where a cut would still lose them.
    pub(crate) fn before_names(f: Option<Box<dyn Fn()>>) {
        AT_NAME.with(|a| *a.borrow_mut() = f);
    }

    pub(super) fn note(step: Step, path: &Path) {
        if step != Step::Bytes {
            AT_NAME.with(|a| if let Some(f) = a.borrow().as_ref() { f() });
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        STEPS.with(|s| s.borrow_mut().push((step, name)));
    }

    /// The steps since the last call.
    pub(crate) fn take() -> Vec<(Step, String)> {
        STEPS.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }
}
