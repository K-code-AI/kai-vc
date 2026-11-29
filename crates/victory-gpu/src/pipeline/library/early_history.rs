//! Persist first-use hints even when the driver library isn't available or its save is deferred.
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

static HISTORY: History = History::new();
static RUNNING: Mutex<bool> = Mutex::new(false);

struct History {
    dirty: AtomicBool,
    writer: Mutex<()>,
}

impl History {
    const fn new() -> Self {
        Self {
            dirty: AtomicBool::new(false),
            writer: Mutex::new(()),
        }
    }

    fn flush(&self, dir: &Path, snapshot: impl FnOnce() -> Vec<String>) -> io::Result<()> {
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        let result = (|| {
            fs::create_dir_all(dir)?;
            // Separate processes may share a cache. Keep one stable lock file (do not
            // unlink it) and merge with the latest snapshot before atomic publication.
            let _lease = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .share_mode(0)
                .open(dir.join("early-pipelines.lock"))?;
            let path = dir.join(super::EARLY_FILE);
            let old = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e),
            };
            let mut keys: BTreeSet<_> = old
                .lines()
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .collect();
            let previous = keys.len();
            for key in snapshot() {
                if keys.len() >= super::EARLY_MAX {
                    break;
                }
                keys.insert(key);
            }
            if keys.len() > previous {
                let text = keys.into_iter().collect::<Vec<_>>().join("\n");
                super::write_atomically(&path, text.as_bytes())?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.dirty.store(true, Ordering::Release);
        }
        result
    }
}

pub(super) fn checkpoint() {
    if let Some(dir) = super::DIR.get()
        && let Err(error) = HISTORY.flush(dir, || super::used().iter().flatten().cloned().collect())
    {
        tracing::debug!(%error, "early pipeline history not yet saved");
    }
}

pub(super) fn changed() {
    HISTORY.dirty.store(true, Ordering::Release);
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if *running || super::DIR.get().is_none() {
        return;
    }
    // Coalesce the opening's burst of draws without doing disk I/O on a recording
    // thread. No worker is started by read-only warm-up or when no new key appears.
    match std::thread::Builder::new()
        .name("victory-early-save".into())
        .spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                checkpoint();
                let mut active = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if !HISTORY.dirty.load(Ordering::Acquire) {
                    *active = false;
                    break;
                }
            }
        }) {
        Ok(_) => *running = true,
        Err(error) => tracing::warn!(%error, "early pipeline history worker not started"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checkpoint_retries_without_losing_old_or_concurrently_observed_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let file = dir.join(super::super::EARLY_FILE);
        fs::write(&file, "prior").unwrap();
        let history = History::new();
        history
            .flush(dir, || panic!("read-only warm must not publish"))
            .unwrap();
        let lease = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .share_mode(0)
            .open(dir.join("early-pipelines.lock"))
            .unwrap();
        history.dirty.store(true, Ordering::Release);
        assert!(history.flush(dir, || vec!["new".into()]).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "prior");
        drop(lease);
        history
            .flush(dir, || {
                // Observation racing a snapshot is picked up by the next checkpoint.
                history.dirty.store(true, Ordering::Release);
                vec!["new".into()]
            })
            .unwrap();
        history.flush(dir, || vec!["late".into()]).unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "late\nnew\nprior");
    }
}
