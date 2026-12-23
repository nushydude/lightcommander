//! Runs path lookups that may hang on an offline drive or server away from the UI thread.
//!
//! A hung lookup cannot be stopped, so it keeps its thread until Windows gives up. Lookups are
//! therefore limited per drive or server: the ones behind an offline server wait for each other,
//! while a reachable path still gets a thread at once.

use crate::crash;
use crate::model::location::WidePath;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

const MAX_THREADS: usize = 16;
const MAX_THREADS_PER_ROOT: usize = 3;

/// Who asked. A new request replaces the previous one with the same key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProbeKey {
    Tab(u64),
    Properties,
    QuickLook,
    Clipboard,
}

type Work = Box<dyn FnOnce(&AtomicBool) -> Option<ProbeStep> + Send>;

/// One lookup. It gets the cancel flag of its request, and may return a further lookup in another
/// place, such as the target of a link.
pub struct ProbeStep {
    root: String,
    work: Work,
}

impl ProbeStep {
    pub fn new(
        path: &WidePath,
        work: impl FnOnce(&AtomicBool) -> Option<ProbeStep> + Send + 'static,
    ) -> Self {
        Self {
            root: root_of(path),
            work: Box::new(work),
        }
    }

    /// For following the link at `path`, which can lead to any drive or server.
    pub fn through_link(
        path: &WidePath,
        work: impl FnOnce(&AtomicBool) -> Option<ProbeStep> + Send + 'static,
    ) -> Self {
        Self {
            root: path.to_string_lossy().to_lowercase(),
            work: Box::new(work),
        }
    }
}

struct Queued {
    key: ProbeKey,
    cancel: Arc<AtomicBool>,
    step: ProbeStep,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Queued>,
    cancels: HashMap<ProbeKey, Arc<AtomicBool>>,
    /// Running lookups per root. Every thread runs exactly one.
    running: HashMap<String, usize>,
    threads: usize,
    stopped: bool,
}

impl State {
    fn cancel(&mut self, key: ProbeKey) {
        if let Some(flag) = self.cancels.remove(&key) {
            flag.store(true, Ordering::Release);
        }
        self.queue.retain(|q| q.key != key);
    }

    fn take_runnable(&mut self) -> Option<Queued> {
        let running = &self.running;
        let idx = self
            .queue
            .iter()
            .position(|q| running.get(&q.step.root).copied().unwrap_or(0) < MAX_THREADS_PER_ROOT)?;
        let next = self.queue.remove(idx)?;
        *self.running.entry(next.step.root.clone()).or_default() += 1;
        Some(next)
    }

    fn finished(&mut self, root: &str) {
        if let Some(count) = self.running.get_mut(root) {
            *count -= 1;
            if *count == 0 {
                self.running.remove(root);
            }
        }
    }
}

#[derive(Default)]
pub struct PathProbes {
    state: Mutex<State>,
}

impl PathProbes {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn request(self: &Arc<Self>, key: ProbeKey, step: ProbeStep) {
        let mut state = self.lock();
        if state.stopped {
            return;
        }
        state.cancel(key);
        let cancel = Arc::new(AtomicBool::new(false));
        state.cancels.insert(key, Arc::clone(&cancel));
        state.queue.push_back(Queued { key, cancel, step });
        if state.threads >= MAX_THREADS {
            return;
        }
        let Some(first) = state.take_runnable() else {
            return;
        };
        state.threads += 1;
        drop(state);

        let root = first.step.root.clone();
        let me = Arc::clone(self);
        // Not counted as a worker that closing the app waits for: it may be hung.
        let spawned = thread::Builder::new()
            .name("lc-path-probe".into())
            .spawn(move || me.run(first));
        if spawned.is_err() {
            let mut state = self.lock();
            state.threads -= 1;
            state.finished(&root);
        }
    }

    fn run(&self, first: Queued) {
        let mut current = first;
        loop {
            let Queued { key, cancel, step } = current;
            let ProbeStep { root, work } = step;
            let further = if cancel.load(Ordering::Acquire) {
                None
            } else {
                crash::catch(|| work(&cancel)).flatten()
            };

            let mut state = self.lock();
            state.finished(&root);
            // Checked under the lock, so a request that was replaced meanwhile cannot come back.
            if let Some(step) = further
                && !cancel.load(Ordering::Acquire)
            {
                state.queue.push_front(Queued { key, cancel, step });
            }
            match state.take_runnable() {
                Some(next) => current = next,
                None => {
                    state.threads -= 1;
                    return;
                }
            }
        }
    }

    pub fn cancel(&self, key: ProbeKey) {
        self.lock().cancel(key);
    }

    pub fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        state.queue.clear();
        for (_, flag) in state.cancels.drain() {
            flag.store(true, Ordering::Release);
        }
    }
}

/// Keeps every lookup on the drive or server of `path` waiting until the result is dropped.
#[cfg(test)]
pub fn hold_lookups(probes: &Arc<PathProbes>, path: &WidePath) -> Vec<std::sync::mpsc::Sender<()>> {
    (0..MAX_THREADS_PER_ROOT as u64)
        .map(|i| {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let (started, running) = std::sync::mpsc::channel();
            let step = ProbeStep::new(path, move |_| {
                let _ = started.send(());
                let _ = held.recv();
                None
            });
            probes.request(ProbeKey::Tab(u64::MAX - i), step);
            running.recv().unwrap();
            release
        })
        .collect()
}

/// The drive or server that decides whether `path` can be reached.
fn root_of(path: &WidePath) -> String {
    let text = path.to_string_lossy().to_lowercase();
    let plain = match text.strip_prefix(r"\\?\unc\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    };
    match plain.strip_prefix(r"\\") {
        Some(rest) => format!(r"\\{}", rest.split('\\').next().unwrap_or_default()),
        None => plain.split('\\').next().unwrap_or_default().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    fn path(s: &str) -> WidePath {
        WidePath::from_str_lossless(s)
    }

    fn reports(p: &str, tag: u64, tx: &Sender<u64>) -> ProbeStep {
        let tx = tx.clone();
        ProbeStep::new(&path(p), move |cancel| {
            if !cancel.load(Ordering::Acquire) {
                let _ = tx.send(tag);
            }
            None
        })
    }

    /// Never answers until the returned sender is dropped.
    fn hangs(p: &str) -> (Sender<()>, ProbeStep) {
        let (release, held): (Sender<()>, Receiver<()>) = channel();
        let step = ProbeStep::new(&path(p), move |_| {
            let _ = held.recv();
            None
        });
        (release, step)
    }

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn hung_lookups_stay_bounded_and_do_not_hold_up_a_reachable_path() {
        let probes = Arc::new(PathProbes::default());
        let mut held = Vec::new();
        for tab in 0..200 {
            let (release, step) = hangs(r"\\localhost\lc-none\x");
            held.push(release);
            // Some users retry in one tab, others in many.
            probes.request(ProbeKey::Tab(tab % 50), step);
        }
        assert_eq!(probes.lock().threads, MAX_THREADS_PER_ROOT);
        assert!(probes.lock().queue.len() <= 50);

        let (tx, rx) = channel();
        probes.request(ProbeKey::Tab(1), reports(r"C:\reachable", 7, &tx));
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(7));

        // Whatever waited behind the hung ones still gets its turn.
        probes.request(ProbeKey::Tab(2), reports(r"\\LOCALHOST\other\y", 8, &tx));
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(held);
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(8));
        wait_for("the threads to end", || probes.lock().threads == 0);
        assert!(probes.lock().running.is_empty());
    }

    #[test]
    fn a_replaced_lookup_does_not_continue_at_the_target() {
        let probes = Arc::new(PathProbes::default());
        let (tx, rx) = channel();
        let (release, held) = channel::<()>();
        let (started_tx, started) = channel();
        let target = reports(r"\\localhost\lc-none", 1, &tx);
        probes.request(
            ProbeKey::Tab(1),
            ProbeStep::new(&path(r"C:\a.lnk"), move |_| {
                let _ = started_tx.send(());
                let _ = held.recv();
                Some(target)
            }),
        );
        started.recv_timeout(Duration::from_secs(20)).unwrap();
        probes.request(ProbeKey::Tab(1), reports(r"D:\b", 2, &tx));
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(2));
        drop(release);
        wait_for("the threads to end", || probes.lock().threads == 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_panic_does_not_use_up_a_thread() {
        let probes = Arc::new(PathProbes::default());
        for _ in 0..2 * MAX_THREADS_PER_ROOT {
            probes.request(
                ProbeKey::Properties,
                ProbeStep::new(&path(r"C:\a"), |_| panic!("test panic in a path lookup")),
            );
            wait_for("the thread to end", || probes.lock().threads == 0);
        }
        assert!(probes.lock().running.is_empty());
    }

    #[test]
    fn paths_on_one_server_or_drive_share_a_root() {
        assert_eq!(root_of(&path(r"\\Server\a\b")), r"\\server");
        assert_eq!(root_of(&path(r"\\?\UNC\server\c")), r"\\server");
        assert_eq!(root_of(&path(r"Z:\a")), "z:");
        assert_eq!(root_of(&path(r"\\?\z:\")), "z:");
    }
}
