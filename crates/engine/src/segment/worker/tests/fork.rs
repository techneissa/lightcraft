//! The fork's tests of `worker.rs`.

use super::*;

/// Wait (with a generous guard against a hang only) until `done`.
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(600), "{what} never happened");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Core ML's warm-up after a load shows in the top bar's ring (a row marked background, as the app starts it)
/// until it ends, and plans every part (issue #268). Needs SAM 3 and its compiled Core ML copy in the shared
/// models folder (the app makes it at its first load, so nothing is compiled or written here); skipped without.
#[test]
fn core_mls_warm_up_shows_in_the_ring_until_it_ends() {
    use lightcraft_segment::coreml;
    let dir = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/ArtCraft/models/sam3"));
    let compiled = |d: &PathBuf| coreml::folder(d).is_some_and(|f| coreml::used_parts(d).iter().all(|p| coreml::paths(&f, *p).1.is_dir()));
    let Some(dir) = dir.filter(|d| lightcraft_coreml::available() && lightcraft_segment::is_model_dir(d) && compiled(d)) else {
        lightcraft_testkit::skip!(Model, "SAM 3 and its compiled Core ML copy are not in the shared models folder");
        return;
    };
    let m = Sam3::load_with(&dir, lightcraft_segment::Device::Cpu, lightcraft_coreml::Runtime::CoreMl).unwrap();
    let steps: Arc<dyn warm::Steps> = Arc::new(m.warm_up().expect("Core ML warms up"));
    let (flags, activity) = (warm::Flags::default(), crate::activity::Activity::default());
    assert!(flags.resume(&steps, Some(&activity), || false));
    let rows = activity.list();
    let row = rows.iter().find(|t| t.kind == "sam3-warm-up").expect("the warm-up has a row");
    assert!(row.background, "the app started it: the ring, not a stack row");
    assert!(!flags.resume(&steps, Some(&activity), || false), "one warm-up at a time");
    wait_until("the end of the warm-up", || !flags.running());
    assert!(steps.done(), "every part planned");
    assert!(activity.list().iter().all(|t| t.kind != "sam3-warm-up"));
}

/// Parts that each take as long as the test says.
struct Gated {
    entered: mpsc::Sender<usize>,
    release: std::sync::Mutex<mpsc::Receiver<()>>,
    ran: AtomicUsize,
}

impl warm::Steps for Gated {
    fn step(&self) -> Result<bool, String> {
        let n = self.ran.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.entered.send(n);
        // (a part after the first returns at once: the test has hung up)
        let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(600));
        Ok(n < 5)
    }

    fn done(&self) -> bool {
        self.ran.load(Ordering::SeqCst) >= 5
    }
}

/// A request submitted while the warm-up plans a part is answered without waiting for it, and the warm-up stops
/// after that part instead of going on with the four left (issue #268); it won't start while a request waits.
#[test]
fn a_request_during_the_warm_up_is_not_held_behind_its_parts() {
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let gated = Arc::new(Gated { entered: entered_tx, release: std::sync::Mutex::new(release_rx), ran: AtomicUsize::new(0) });
    let steps: Arc<dyn warm::Steps> = gated.clone();
    let mut worker = Worker::default();
    let activity = crate::activity::Activity::default();
    assert!(!worker.shared.warm.resume(&steps, Some(&activity), || true), "a request waits: no warm-up");
    assert!(worker.shared.warm.resume(&steps, Some(&activity), || false));
    assert_eq!(entered.recv_timeout(Duration::from_secs(600)).unwrap(), 1, "the first part is being planned");
    // a request comes (it fails at once: no model files) and is answered while that part still runs
    let (tx, rx) = mpsc::channel();
    worker.submit(job(Tag::Wait, &tx)).unwrap();
    let outcome = rx.recv_timeout(Duration::from_secs(600)).unwrap();
    assert!(outcome.result.is_err());
    assert!(worker.shared.warm.running(), "the part was still being planned");
    release.send(()).unwrap();
    drop(release);
    wait_until("the warm-up stopping", || !worker.shared.warm.running());
    assert_eq!(gated.ran.load(Ordering::SeqCst), 1, "no part after the request");
    assert!(activity.list().iter().all(|t| t.kind != "sam3-warm-up"), "its row went");
}
