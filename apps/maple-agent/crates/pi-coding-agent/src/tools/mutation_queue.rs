//! One change at a time per file: `edit` and `write` calls on the same file run in the
//! order they arrived, while calls on different files run in parallel.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::watch;

use super::path_utils::path_comparison_key;

struct QueueNode {
    rx: watch::Receiver<bool>,
    /// Predecessors that must finish before any successor of this node may run. Cleared
    /// once this node has awaited them so chains do not accumulate in memory; kept if
    /// this node is dropped early so successors still wait for earlier active mutations.
    predecessors: Mutex<Vec<Arc<QueueNode>>>,
}

async fn wait_for_predecessors(mut pending: Vec<Arc<QueueNode>>) {
    let mut visited = HashSet::new();
    while let Some(node) = pending.pop() {
        if !visited.insert(Arc::as_ptr(&node) as usize) {
            continue;
        }
        let mut rx = node.rx.clone();
        let _ = rx.wait_for(|done| *done).await;
        let remaining = node
            .predecessors
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        pending.extend(remaining);
    }
}

struct ReleaseGuard {
    tx: watch::Sender<bool>,
    node: Arc<QueueNode>,
    keys: Vec<String>,
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        {
            let mut queues = queues().lock().unwrap_or_else(|error| error.into_inner());
            for key in &self.keys {
                let remove_key = if let Some(entries) = queues.get_mut(key) {
                    entries.retain(|entry| !Arc::ptr_eq(entry, &self.node));
                    entries.is_empty()
                } else {
                    false
                };
                if remove_key {
                    queues.remove(key);
                }
            }
        }
        self.tx.send_replace(true);
    }
}

type Queues = Mutex<HashMap<String, Vec<Arc<QueueNode>>>>;

fn queues() -> &'static Queues {
    static QUEUES: OnceLock<Queues> = OnceLock::new();
    QUEUES.get_or_init(Default::default)
}

/// A path that does not exist yet (`ENOENT`) or sits under a regular file (`ENOTDIR`)
/// has no canonical path; other canonicalization failures on the primary path propagate.
fn is_missing_path_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Canonical path when it resolves; lexical fallback only for missing paths (`ENOENT` /
/// `ENOTDIR`), matching Pi's `getMutationQueueKey`.
fn primary_queue_key(path: &Path) -> io::Result<String> {
    match std::fs::canonicalize(path) {
        Ok(resolved) => Ok(path_comparison_key(&resolved)),
        Err(error) if is_missing_path_error(&error) => Ok(path_comparison_key(path)),
        Err(error) => Err(error),
    }
}

/// Optional fallback candidate key: any canonicalization error falls back to the lexical
/// path so an unusable alternate spelling never fails registration.
fn fallback_queue_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path_comparison_key(&resolved)
}

/// Run `change` once every earlier change to the same file has finished.
pub async fn with_file_mutation_queue<T>(
    path: &Path,
    change: impl Future<Output = T>,
) -> io::Result<T> {
    with_file_mutation_queues(std::slice::from_ref(&path.to_path_buf()), change).await
}

/// Run `change` once every earlier change to any of `paths` has finished, in request
/// order. Operations whose candidate paths share no queue keys still run in parallel.
///
/// The first path is the written primary path: non-missing canonicalization errors fail
/// registration. Remaining paths are optional lookup candidates whose canonicalization
/// errors fall back to their lexical comparison keys.
pub async fn with_file_mutation_queues<T>(
    paths: &[PathBuf],
    change: impl Future<Output = T>,
) -> io::Result<T> {
    let Some((primary, fallbacks)) = paths.split_first() else {
        return Ok(change.await);
    };
    let mut seen_keys = HashSet::new();
    let mut keys = Vec::with_capacity(paths.len());
    let primary_key = primary_queue_key(primary)?;
    seen_keys.insert(primary_key.clone());
    keys.push(primary_key);
    for path in fallbacks {
        let key = fallback_queue_key(path);
        if seen_keys.insert(key.clone()) {
            keys.push(key);
        }
    }
    let (predecessors, node, guard) = {
        let mut queues = queues().lock().unwrap_or_else(|error| error.into_inner());

        let mut predecessors: Vec<Arc<QueueNode>> = Vec::new();
        for key in &keys {
            if let Some(prev) = queues.get(key).and_then(|entries| entries.last()).cloned()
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
        for key in &keys {
            queues.entry(key.clone()).or_default().push(node.clone());
        }
        let guard = ReleaseGuard {
            tx,
            node: node.clone(),
            keys,
        };
        (predecessors, node, guard)
    };
    // Rebind after `guard` so dropping this future while suspended in `change.await`
    // always drops `change` before `guard` releases successors.
    let change = change;

    wait_for_predecessors(predecessors).await;
    node.predecessors
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();

    let result = change.await;
    drop(guard);
    Ok(result)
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
                .unwrap()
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
            async move {
                with_file_mutation_queue(&first, async { wait.await.ok() })
                    .await
                    .unwrap()
            }
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        tokio::time::timeout(
            Duration::from_secs(1),
            with_file_mutation_queue(&second, async {}),
        )
        .await
        .expect("another file's change does not wait")
        .unwrap();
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
                .unwrap()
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
                .unwrap()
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

    #[tokio::test]
    async fn dropping_queued_mutations_preserves_serialization_for_later_callers() {
        let dir = tempfile::tempdir().unwrap();
        let x = dir.path().join("x.txt");
        let y = dir.path().join("y.txt");
        let z = dir.path().join("z.txt");

        let log = Arc::new(Mutex::new(Vec::new()));
        let (a_started_tx, a_started_rx) = tokio::sync::oneshot::channel::<()>();
        let (a_release_tx, a_release_rx) = tokio::sync::oneshot::channel::<()>();

        // 1. A starts holding X.
        let task_a = tokio::spawn({
            let (x, log) = (x.clone(), log.clone());
            async move {
                with_file_mutation_queue(&x, async move {
                    log.lock().unwrap().push("a-start");
                    let _ = a_started_tx.send(());
                    let _ = a_release_rx.await;
                    log.lock().unwrap().push("a-end");
                })
                .await
                .unwrap();
            }
        });
        a_started_rx.await.unwrap();

        // 2. B queues on overlapping [X, Y], then B2 queues on X; drop both before C arrives.
        let xy = [x.clone(), y.clone()];
        let mut fut_b = Box::pin(with_file_mutation_queues(&xy, async {
            log.lock().unwrap().push("b-ran");
        }));
        let mut fut_b2 = Box::pin(with_file_mutation_queue(&x, async {
            log.lock().unwrap().push("b2-ran");
        }));
        // Poll once each so they register in the queue and suspend on A.
        assert!(futures_util::poll!(&mut fut_b).is_pending());
        assert!(futures_util::poll!(&mut fut_b2).is_pending());
        drop(fut_b);
        drop(fut_b2);

        // 3. Disjoint Z still runs immediately while A holds X.
        tokio::time::timeout(
            Duration::from_secs(1),
            with_file_mutation_queue(&z, async {
                log.lock().unwrap().push("z-ran");
            }),
        )
        .await
        .expect("disjoint file runs immediately")
        .unwrap();

        // 4. C registers on X while A is still running; C must wait for A.
        let task_c = tokio::spawn({
            let (x, log) = (x.clone(), log.clone());
            async move {
                with_file_mutation_queue(&x, async move {
                    log.lock().unwrap().push("c-start");
                    log.lock().unwrap().push("c-end");
                })
                .await
                .unwrap();
            }
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*log.lock().unwrap(), ["a-start", "z-ran"]);

        let _ = a_release_tx.send(());
        task_a.await.unwrap();
        task_c.await.unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["a-start", "z-ran", "a-end", "c-start", "c-end"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn primary_path_errors_fail_while_missing_enotdir_and_bad_fallbacks_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.txt");
        let regular_file = dir.path().join("regular");
        std::fs::write(&regular_file, b"content").unwrap();
        let under_file = regular_file.join("child.txt");

        let loop_a = dir.path().join("loop_a");
        let loop_b = dir.path().join("loop_b");
        std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
        std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();

        // Bad optional fallback candidate does not fail registration.
        let ran = with_file_mutation_queues(&[good, loop_a.clone()], async { true })
            .await
            .unwrap();
        assert!(ran);

        // ENOTDIR on primary path falls back to lexical key and runs.
        let ran_enotdir = with_file_mutation_queue(&under_file, async { true })
            .await
            .unwrap();
        assert!(ran_enotdir);

        // Symlink loop on primary path fails registration without running the mutation.
        let ran_loop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_loop_flag = ran_loop.clone();
        let err = with_file_mutation_queue(&loop_a, async move {
            ran_loop_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        })
        .await
        .expect_err("symlink loop on primary path must fail registration");
        assert!(!is_missing_path_error(&err), "unexpected error kind: {err}");
        assert!(!ran_loop.load(std::sync::atomic::Ordering::SeqCst));
    }
}
