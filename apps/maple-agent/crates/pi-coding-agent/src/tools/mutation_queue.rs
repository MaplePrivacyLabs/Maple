//! One change at a time per file: `edit` and `write` calls on the same file run in the
//! order they arrived, while calls on different files run in parallel.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use tokio::sync::watch;

use super::path_utils::path_comparison_key;

struct QueueNode {
    rx: watch::Receiver<bool>,
    /// Predecessors that must finish before any successor of this node may run. Cleared
    /// once this node has awaited them so chains do not accumulate in memory; kept if
    /// this node is dropped early so successors still wait for earlier active mutations.
    predecessors: Mutex<Vec<Arc<QueueNode>>>,
}

impl QueueNode {
    fn wait_chain(node: Arc<QueueNode>) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let mut rx = node.rx.clone();
            let _ = rx.wait_for(|done| *done).await;
            let remaining = node
                .predecessors
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            for pred in remaining {
                Self::wait_chain(pred).await;
            }
        })
    }
}

struct ReleaseGuard {
    tx: watch::Sender<bool>,
    _node: Arc<QueueNode>,
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        self.tx.send_replace(true);
    }
}

type Queues = Mutex<HashMap<String, Weak<QueueNode>>>;

fn queues() -> &'static Queues {
    static QUEUES: OnceLock<Queues> = OnceLock::new();
    QUEUES.get_or_init(Default::default)
}

/// Canonical path when it resolves, otherwise lexical, case-folded on Windows so two
/// spellings of the same file share one queue.
fn queue_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path_comparison_key(&resolved)
}

/// Run `change` once every earlier change to the same file has finished.
pub async fn with_file_mutation_queue<T>(path: &Path, change: impl Future<Output = T>) -> T {
    with_file_mutation_queues(std::slice::from_ref(&path.to_path_buf()), change).await
}

/// Run `change` once every earlier change to any of `paths` has finished, in request
/// order. Operations whose candidate paths share no queue keys still run in parallel.
pub async fn with_file_mutation_queues<T>(paths: &[PathBuf], change: impl Future<Output = T>) -> T {
    if paths.is_empty() {
        return change.await;
    }
    let mut seen_keys = HashSet::new();
    let mut keys = Vec::with_capacity(paths.len());
    for path in paths {
        let key = queue_key(path);
        if seen_keys.insert(key.clone()) {
            keys.push(key);
        }
    }
    let (predecessors, node, guard) = {
        let mut queues = queues().lock().unwrap_or_else(|error| error.into_inner());
        queues.retain(|_, entry| entry.strong_count() > 0);

        let mut predecessors: Vec<Arc<QueueNode>> = Vec::new();
        for key in &keys {
            if let Some(prev) = queues.get(key).and_then(Weak::upgrade)
                && !predecessors
                    .iter()
                    .any(|existing| Arc::ptr_eq(existing, &prev))
            {
                predecessors.push(prev);
            }
        }

        let (tx, rx) = watch::channel(false);
        let node = Arc::new(QueueNode {
            rx,
            predecessors: Mutex::new(predecessors.clone()),
        });
        for key in keys {
            queues.insert(key, Arc::downgrade(&node));
        }
        let guard = ReleaseGuard {
            tx,
            _node: node.clone(),
        };
        (predecessors, node, guard)
    };
    // Rebind after `guard` so dropping this future while suspended in `change.await`
    // always drops `change` before `guard` releases successors.
    let change = change;

    for pred in predecessors {
        QueueNode::wait_chain(pred).await;
    }
    node.predecessors
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();

    let result = change.await;
    drop(guard);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn changes_to_one_file_run_one_at_a_time_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for index in 0..5 {
            let (path, log) = (path.clone(), log.clone());
            tasks.push(tokio::spawn(async move {
                with_file_mutation_queue(&path, async {
                    log.lock().unwrap().push(format!("start {index}"));
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    log.lock().unwrap().push(format!("end {index}"));
                })
                .await
            }));
            // Let each task reach the queue before the next starts.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        for task in tasks {
            task.await.unwrap();
        }
        let log = log.lock().unwrap();
        for pair in log.chunks(2) {
            let started = pair[0].strip_prefix("start ").unwrap();
            assert_eq!(pair[1], format!("end {started}"));
        }
    }

    #[tokio::test]
    async fn different_files_do_not_wait_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.txt");
        let second = dir.path().join("b.txt");
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let held = tokio::spawn({
            let first = first.clone();
            async move { with_file_mutation_queue(&first, async { wait.await.ok() }).await }
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        tokio::time::timeout(
            Duration::from_secs(1),
            with_file_mutation_queue(&second, async {}),
        )
        .await
        .expect("another file's change does not wait");
        release.send(()).unwrap();
        held.await.unwrap();
    }

    #[tokio::test]
    async fn multi_key_queues_serialize_overlapping_spellings_in_request_order() {
        let dir = tempfile::tempdir().unwrap();
        let written = dir.path().join("Screenshot 10.00.00 AM.png");
        let actual = dir.path().join("Screenshot 10.00.00\u{202F}AM.png");
        std::fs::write(&actual, b"x").unwrap();

        let log = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        let first = tokio::spawn({
            let candidates = vec![written.clone(), actual.clone()];
            let log = log.clone();
            async move {
                with_file_mutation_queues(&candidates, async move {
                    log.lock().unwrap().push("edit-start");
                    let _ = started_tx.send(());
                    let _ = release_rx.await;
                    log.lock().unwrap().push("edit-end");
                })
                .await
            }
        });

        started_rx.await.unwrap();

        let second = tokio::spawn({
            let actual = actual.clone();
            let log = log.clone();
            async move {
                with_file_mutation_queue(&actual, async move {
                    log.lock().unwrap().push("write-start");
                    log.lock().unwrap().push("write-end");
                })
                .await
            }
        });

        tokio::time::sleep(Duration::from_millis(15)).await;
        assert_eq!(*log.lock().unwrap(), ["edit-start"]);

        let _ = release_tx.send(());
        first.await.unwrap();
        second.await.unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["edit-start", "edit-end", "write-start", "write-end"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_bad_fallback_candidate_does_not_fail_queue_registration() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.txt");
        let loop_a = dir.path().join("loop_a");
        let loop_b = dir.path().join("loop_b");
        std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
        std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();

        let ran = with_file_mutation_queues(&[good, loop_a], async { true }).await;
        assert!(ran);
    }
}
