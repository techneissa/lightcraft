use super::super::*;

/// A pool worker survives a panicking background job (#227); its next job must not run as background work.
#[test]
fn a_panicking_background_job_leaves_the_thread_interactive() {
    let r = std::panic::catch_unwind(|| in_background(|| panic!("a background job failed")));
    assert!(r.is_err());
    assert!(!is_background());
}

#[test]
fn promoting_a_waiting_background_job_wakes_it_past_the_gate() {
    let gate = Arc::new(WorkGate::new(100));
    let held = gate.acquire(100);
    let urgent = Arc::new(AtomicBool::new(false));
    let waiting = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (got_tx, got_rx) = std::sync::mpsc::channel();
    let g = gate.clone();
    let u = urgent.clone();
    let w = waiting.clone();
    let s = stop.clone();
    let t = std::thread::spawn(move || {
        in_background_tracked(u, w, s, || {
            let _ = entered_tx.send(());
            let _p = g.acquire_for_current(100, is_stopped).expect("not stopped");
            let _ = got_tx.send(!is_background());
        });
    });
    entered_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !waiting.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(waiting.load(Ordering::Acquire), "tracked as waiting while parked on gate");
    urgent.store(true, Ordering::Release);
    gate.wake_all();
    assert!(got_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "promoted waiter bypasses gate");
    drop(held);
    t.join().unwrap();
    assert!(!waiting.load(Ordering::Acquire), "waiting flag cleared after acquiring permit");
}

#[test]
fn stopping_a_waiting_background_job_exits_the_gate() {
    for use_priority in [false, true] {
        let gate = Arc::new(WorkGate::new(100));
        let held = gate.acquire(100);
        let urgent = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let g = gate.clone();
        let u = urgent.clone();
        let w = waiting.clone();
        let s = stop.clone();
        let t = std::thread::spawn(move || {
            in_background_tracked(u, w, s, || {
                let permit = if use_priority { g.acquire_priority(100, is_stopped) } else { g.acquire_for_current(100, is_stopped) };
                let _ = done_tx.send(permit.is_none());
            });
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !waiting.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(waiting.load(Ordering::Acquire), "parked at gate (priority={use_priority})");
        stop.store(true, Ordering::Release);
        gate.wake_all();
        assert!(done_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "exited gate without permit (priority={use_priority})");
        drop(held);
        t.join().unwrap();
        assert!(!waiting.load(Ordering::Acquire), "waiting flag cleared");
    }
}

#[test]
fn acquire_priority_lets_interactive_waiter_go_before_background_waiter() {
    let gate = Arc::new(WorkGate::new(100));
    let held = gate.acquire(100);
    let order = Arc::new(Mutex::new(Vec::new()));
    let (bg_started_tx, bg_started_rx) = std::sync::mpsc::channel();
    let (fg_started_tx, fg_started_rx) = std::sync::mpsc::channel();
    let (fg_done_tx, fg_done_rx) = std::sync::mpsc::channel();

    let g1 = gate.clone();
    let o1 = order.clone();
    let bg = std::thread::spawn(move || {
        in_background(|| {
            let _ = bg_started_tx.send(());
            let _p = g1.acquire_priority(100, || false).expect("not stopped");
            o1.lock().unwrap().push("bg");
        });
    });
    bg_started_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();

    let g2 = gate.clone();
    let o2 = order.clone();
    let fg = std::thread::spawn(move || {
        let _ = fg_started_tx.send(());
        let _p = g2.acquire_priority(100, || false).expect("not stopped");
        o2.lock().unwrap().push("fg");
        let _ = fg_done_tx.send(());
    });
    fg_started_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    // Wait until the interactive thread is registered as an urgent waiter.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while gate.lock().urgent_waiters == 0 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(gate.lock().urgent_waiters, 1);

    drop(held);
    fg_done_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    fg.join().unwrap();
    bg.join().unwrap();
    assert_eq!(*order.lock().unwrap(), vec!["fg", "bg"]);
}
