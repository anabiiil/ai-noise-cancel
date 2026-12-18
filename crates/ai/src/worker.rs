//! The model on its own thread, fed through lock-free SPSC rings.
//!
//! The audio callback holds a [`WorkerQueue`]: it pushes raw samples into
//! one ring and pops enhanced samples from another, and wakes the worker
//! (`Thread::unpark`, which neither blocks nor allocates) once a hop is
//! waiting. The worker processes whole hops in order, so the stream stays
//! 1:1. Parameters reach it through atomics. A new queue
//! ([`EnhancerSource::connect`], e.g. after the audio streams are rebuilt)
//! replaces the old one; the model and its state are kept.
//!
//! The worker raises its own priority (best effort): user-interactive QoS on
//! macOS, MMCSS "Pro Audio" (or time-critical priority) on Windows, so that
//! ordinary CPU load does not delay a hop past the queue margin.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

use anc_dsp::{Enhancer, EnhancerSource, EnhancerState};
use anyhow::{Context, Result};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::model::{Model, HOP, MODEL_LATENCY};

/// Capacity of each ring: 1 s at 48 kHz.
const RING: usize = 48_000;
/// The worker also wakes on its own this often (new queues, shutdown).
const IDLE_WAKE: Duration = Duration::from_millis(50);

const IDLE: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;

fn decode(v: u8) -> EnhancerState {
    match v {
        LOADING => EnhancerState::Loading,
        READY => EnhancerState::Ready,
        FAILED => EnhancerState::Failed,
        _ => EnhancerState::Idle,
    }
}

/// State shared by the worker, its queues and the owner.
struct Shared {
    state: AtomicU8,
    requested: AtomicBool,
    stop: AtomicBool,
    /// Attenuation limit, f32 bits.
    atten_db: AtomicU32,
    hops: AtomicU64,
    busy_ns: AtomicU64,
    max_ns: AtomicU64,
}

/// Processing time of the hops done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WorkerStats {
    pub hops: u64,
    pub avg_ms: f32,
    pub max_ms: f32,
}

/// Raw samples queued and processed on one queue.
#[derive(Default)]
struct Counters {
    pushed: AtomicU64,
    done: AtomicU64,
}

/// Worker side of a queue.
struct Link {
    raw: HeapCons<f32>,
    enh: HeapProd<f32>,
    counters: Arc<Counters>,
}

/// How long dropping the worker waits for its thread before detaching it
/// (a hop or a load that hangs must not block a device change or quitting).
const JOIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Owns the worker thread; dropping it stops the thread and joins it (or
/// detaches it after [`JOIN_TIMEOUT`]).
pub struct AiWorker {
    shared: Arc<Shared>,
    links: Mutex<Sender<Link>>,
    /// Counters of the newest queue, for [`wait_idle`](Self::wait_idle).
    current: Mutex<Option<Arc<Counters>>>,
    thread: Thread,
    handle: Option<JoinHandle<()>>,
    /// Disconnects when the thread exits.
    exited: Mutex<Receiver<()>>,
}

impl AiWorker {
    /// Starts the thread. The model is loaded once a queue asks for it.
    pub fn spawn() -> Result<Self> {
        let shared = Arc::new(Shared {
            state: AtomicU8::new(IDLE),
            requested: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            atten_db: AtomicU32::new(100f32.to_bits()),
            hops: AtomicU64::new(0),
            busy_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::channel();
        let (exit_tx, exited) = mpsc::channel::<()>();
        let handle = std::thread::Builder::new()
            .name("anc-ai".into())
            .spawn({
                let shared = shared.clone();
                move || {
                    let _exit = exit_tx;
                    if let Err(e) = raise_priority() {
                        eprintln!("AI worker runs at normal priority: {e}");
                    }
                    run(&shared, &rx)
                }
            })
            .context("cannot start the AI worker thread")?;
        Ok(Self {
            shared,
            links: Mutex::new(tx),
            current: Mutex::new(None),
            thread: handle.thread().clone(),
            handle: Some(handle),
            exited: Mutex::new(exited),
        })
    }

    /// Waits until the worker has processed every complete hop pushed to
    /// the newest queue (or the model is not running). For tests and
    /// offline use; false on timeout.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let t0 = Instant::now();
        let counters = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(c) = counters else {
            return true;
        };
        loop {
            let due = c.pushed.load(Ordering::Acquire) / HOP as u64 * HOP as u64;
            if c.done.load(Ordering::Acquire) >= due || self.state() != EnhancerState::Ready {
                return true;
            }
            if t0.elapsed() >= timeout {
                return false;
            }
            self.thread.unpark();
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    pub fn stats(&self) -> WorkerStats {
        let s = &self.shared;
        let hops = s.hops.load(Ordering::Relaxed);
        let busy = s.busy_ns.load(Ordering::Relaxed);
        WorkerStats {
            hops,
            avg_ms: if hops == 0 {
                0.0
            } else {
                busy as f32 / hops as f32 / 1e6
            },
            max_ms: s.max_ns.load(Ordering::Relaxed) as f32 / 1e6,
        }
    }
}

impl EnhancerSource for AiWorker {
    fn connect(&self) -> Box<dyn Enhancer> {
        let (raw_prod, raw_cons) = HeapRb::<f32>::new(RING).split();
        let (enh_prod, enh_cons) = HeapRb::<f32>::new(RING).split();
        let counters = Arc::new(Counters::default());
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(counters.clone());
        let link = Link {
            raw: raw_cons,
            enh: enh_prod,
            counters: counters.clone(),
        };
        // The thread outlives every sender use; a send error means it has
        // exited, and the queue then simply never fills.
        let _ = self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(link);
        self.thread.unpark();
        Box::new(WorkerQueue {
            raw: raw_prod,
            enh: enh_cons,
            shared: self.shared.clone(),
            thread: self.thread.clone(),
            counters,
        })
    }

    fn state(&self) -> EnhancerState {
        decode(self.shared.state.load(Ordering::Acquire))
    }
}

impl Drop for AiWorker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.thread.unpark();
        if let Some(h) = self.handle.take() {
            let exited = self.exited.lock().unwrap_or_else(|e| e.into_inner());
            match exited.recv_timeout(JOIN_TIMEOUT) {
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    eprintln!("AI worker did not stop in time; left to finish on its own");
                }
                _ => {
                    let _ = h.join();
                }
            }
        }
    }
}

/// The worker thread's body.
fn run(shared: &Shared, links: &Receiver<Link>) {
    let mut model: Option<Model> = None;
    let mut link: Option<Link> = None;
    let mut hop_in = vec![0.0f32; HOP];
    let mut hop_out = vec![0.0f32; HOP];
    while !shared.stop.load(Ordering::Acquire) {
        // The newest queue wins.
        while let Ok(l) = links.try_recv() {
            link = Some(l);
        }
        let state = shared.state.load(Ordering::Acquire);
        if model.is_none() && state == IDLE && shared.requested.load(Ordering::Acquire) {
            shared.state.store(LOADING, Ordering::Release);
            let atten = f32::from_bits(shared.atten_db.load(Ordering::Relaxed));
            match catch_unwind(|| Model::load(atten)) {
                Ok(Ok(m)) => {
                    model = Some(m);
                    shared.state.store(READY, Ordering::Release);
                }
                Ok(Err(e)) => {
                    eprintln!("AI cleanup unavailable: {e:#}");
                    shared.state.store(FAILED, Ordering::Release);
                }
                Err(_) => {
                    eprintln!("AI cleanup unavailable: the model panicked while loading");
                    shared.state.store(FAILED, Ordering::Release);
                }
            }
        }
        if let (Some(m), Some(l)) = (model.as_mut(), link.as_mut()) {
            m.set_atten_lim_db(f32::from_bits(shared.atten_db.load(Ordering::Relaxed)));
            while l.raw.occupied_len() >= HOP && l.enh.vacant_len() >= HOP {
                l.raw.pop_slice(&mut hop_in);
                let t0 = Instant::now();
                let ok = catch_unwind(AssertUnwindSafe(|| m.process_hop(&hop_in, &mut hop_out)));
                let ns = t0.elapsed().as_nanos() as u64;
                if !matches!(ok, Ok(Ok(()))) {
                    eprintln!("AI cleanup stopped: the model failed on a hop");
                    shared.state.store(FAILED, Ordering::Release);
                    break;
                }
                // A non-finite output means the model state is poisoned: the
                // hop is dropped (the callback falls back for it) and the
                // model is retired.
                if !hop_out.iter().all(|x| x.is_finite()) {
                    eprintln!("AI cleanup stopped: the model produced a non-finite sample");
                    shared.state.store(FAILED, Ordering::Release);
                    break;
                }
                for x in &mut hop_out {
                    if x.abs() < 1e-30 {
                        *x = 0.0;
                    }
                }
                l.enh.push_slice(&hop_out);
                l.counters.done.fetch_add(HOP as u64, Ordering::Release);
                shared.hops.fetch_add(1, Ordering::Relaxed);
                shared.busy_ns.fetch_add(ns, Ordering::Relaxed);
                shared.max_ns.fetch_max(ns, Ordering::Relaxed);
            }
            if shared.state.load(Ordering::Acquire) == FAILED {
                model = None;
            }
        }
        std::thread::park_timeout(IDLE_WAKE);
    }
}

/// Real-time side: lock-free and allocation-free.
struct WorkerQueue {
    raw: HeapProd<f32>,
    enh: HeapCons<f32>,
    shared: Arc<Shared>,
    thread: Thread,
    counters: Arc<Counters>,
}

impl Enhancer for WorkerQueue {
    fn hop(&self) -> usize {
        HOP
    }

    fn latency_samples(&self) -> usize {
        MODEL_LATENCY
    }

    fn request(&mut self) {
        if !self.shared.requested.swap(true, Ordering::AcqRel) {
            self.thread.unpark();
        }
    }

    fn state(&self) -> EnhancerState {
        decode(self.shared.state.load(Ordering::Acquire))
    }

    fn set_atten_lim_db(&mut self, db: f32) {
        self.shared.atten_db.store(db.to_bits(), Ordering::Relaxed);
    }

    fn push(&mut self, raw: &[f32]) -> usize {
        let before = self.raw.occupied_len() / HOP;
        let n = self.raw.push_slice(raw);
        self.counters.pushed.fetch_add(n as u64, Ordering::Release);
        // Wake the worker only when a hop has just completed.
        if self.raw.occupied_len() / HOP > before {
            self.thread.unpark();
        }
        n
    }

    fn available(&self) -> usize {
        self.enh.occupied_len()
    }

    fn pop(&mut self, out: &mut [f32]) -> usize {
        self.enh.pop_slice(out)
    }

    fn skip(&mut self, n: usize) -> usize {
        self.enh.skip(n)
    }
}

/// An [`Enhancer`] whose output is ready as soon as a hop is complete:
/// `push` waits for the worker. For offline processing and deterministic
/// tests; never use it in an audio callback. (The model itself is not
/// `Send`, so it still lives on a worker thread.)
pub struct InlineEnhancer {
    worker: AiWorker,
    queue: Box<dyn Enhancer>,
    pushed: u64,
    taken: u64,
}

impl InlineEnhancer {
    /// Loads the model; blocks until it is ready.
    pub fn new(atten_db: f32) -> Result<Self> {
        let worker = AiWorker::spawn()?;
        let mut queue = worker.connect();
        queue.set_atten_lim_db(atten_db);
        queue.request();
        loop {
            match queue.state() {
                EnhancerState::Ready => break,
                EnhancerState::Failed => anyhow::bail!("the DeepFilterNet model did not load"),
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        Ok(Self {
            worker,
            queue,
            pushed: 0,
            taken: 0,
        })
    }

    pub fn stats(&self) -> WorkerStats {
        self.worker.stats()
    }
}

impl Enhancer for InlineEnhancer {
    fn hop(&self) -> usize {
        HOP
    }

    fn latency_samples(&self) -> usize {
        MODEL_LATENCY
    }

    fn request(&mut self) {}

    fn state(&self) -> EnhancerState {
        self.queue.state()
    }

    fn set_atten_lim_db(&mut self, db: f32) {
        self.queue.set_atten_lim_db(db);
    }

    fn push(&mut self, raw: &[f32]) -> usize {
        let n = self.queue.push(raw);
        self.pushed += n as u64;
        let due = self.pushed / HOP as u64 * HOP as u64;
        while self.taken + (self.queue.available() as u64) < due {
            if self.queue.state() == EnhancerState::Failed {
                break;
            }
            std::thread::yield_now();
        }
        n
    }

    fn available(&self) -> usize {
        self.queue.available()
    }

    fn pop(&mut self, out: &mut [f32]) -> usize {
        let n = self.queue.pop(out);
        self.taken += n as u64;
        n
    }

    fn skip(&mut self, n: usize) -> usize {
        let n = self.queue.skip(n);
        self.taken += n as u64;
        n
    }
}

/// Raises the calling thread's scheduling priority for real-time work.
#[cfg(target_os = "macos")]
fn raise_priority() -> std::result::Result<(), String> {
    extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    // SAFETY: plain FFI call on the current thread with valid arguments.
    let r = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("pthread_set_qos_class_self_np returned {r}"))
    }
}

/// Raises the calling thread's scheduling priority for real-time work.
#[cfg(windows)]
fn raise_priority() -> std::result::Result<(), String> {
    use std::ffi::c_void;
    #[link(name = "avrt")]
    extern "system" {
        fn AvSetMmThreadCharacteristicsW(
            task_name: *const u16,
            task_index: *mut u32,
        ) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }
    const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
    let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
    let mut index = 0u32;
    // SAFETY: `task` is a NUL-terminated UTF-16 string that outlives the
    // call; `index` is a valid out pointer.
    let mmcss = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
    if !mmcss.is_null() {
        return Ok(());
    }
    // SAFETY: the pseudo-handle of the current thread is always valid.
    if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) } != 0 {
        Ok(())
    } else {
        Err("neither MMCSS nor SetThreadPriority was accepted".into())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn raise_priority() -> std::result::Result<(), String> {
    Ok(())
}
