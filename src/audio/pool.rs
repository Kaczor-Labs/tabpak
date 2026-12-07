//! A few threads that take jobs in batches, each keeping its own state on the thread that made it, as Vorbis
//! encoders need.

use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};
use std::thread;

const MAX_LANES: usize = 4;
const QUEUE_CAPACITY: usize = 1;

/// Why the work stopped: the first job that failed, a lane that broke, or a cancel.
pub(super) enum Halt<E> {
    Failed(E),
    Broken(String),
    Cancelled,
}

/// The work stopped; its `Stop` holds why.
#[derive(Debug)]
pub(super) struct Halted;

pub(super) struct Stop<E> {
    flag: AtomicBool,
    cause: Mutex<Option<Halt<E>>>,
}

impl<E> Default for Stop<E> {
    fn default() -> Self {
        Self {
            flag: AtomicBool::new(false),
            cause: Mutex::new(None),
        }
    }
}

impl<E> Stop<E> {
    pub fn stopped(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// Stop the work for `cause`, unless it has stopped already.
    pub fn fail(&self, cause: Halt<E>) -> Halted {
        let mut first = self.cause.lock().unwrap();
        if first.is_none() {
            *first = Some(cause);
            self.flag.store(true, Ordering::Release);
        }
        Halted
    }
}

pub(super) type Job<'a, S, R, E> = Box<dyn FnOnce(&mut S) -> Result<R, E> + Send + 'a>;
type Task<'a, S> = Box<dyn FnOnce(&mut S) -> bool + Send + 'a>;

pub(super) struct Pool<'a, S, E> {
    lanes: Vec<SyncSender<Task<'a, S>>>,
    stop: &'a Stop<E>,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a, S: 'a, E: Send> Pool<'a, S, E> {
    /// Run each job on its lane, counted around the lanes, and wait for them all: the answers in job order.
    pub fn batch<R: Send + 'a>(
        &self,
        jobs: impl IntoIterator<Item = (usize, Job<'a, S, R, E>)>,
    ) -> Result<Vec<R>, Halted> {
        let (answer, answers) = channel();
        let mut count = 0;
        for (lane, job) in jobs {
            if self.stop.stopped() {
                return Err(Halted);
            }
            let (answer, stop, index) = (answer.clone(), self.stop, count);
            let task: Task<'a, S> = Box::new(move |state| match job(state) {
                Ok(value) => answer.send((index, value)).is_ok(),
                Err(cause) => {
                    stop.fail(Halt::Failed(cause));
                    false
                }
            });
            self.lanes[lane % self.lanes.len()]
                .send(task)
                .map_err(|_| self.disconnected())?;
            count += 1;
        }
        drop(answer);
        let mut values: Vec<Option<R>> = (0..count).map(|_| None).collect();
        for _ in 0..count {
            self.check_cancelled()?;
            let (index, value) = answers.recv().map_err(|_| self.disconnected())?;
            if self.stop.stopped() {
                return Err(Halted);
            }
            values[index] = Some(value);
        }
        Ok(values.into_iter().flatten().collect())
    }

    pub fn check_cancelled(&self) -> Result<(), Halted> {
        if (self.cancelled)() {
            return Err(self.stop.fail(Halt::Cancelled));
        }
        Ok(())
    }

    fn disconnected(&self) -> Halted {
        self.stop
            .fail(Halt::Broken("a stem worker disconnected".into()))
    }
}

fn serve<S, E>(mut state: S, tasks: Receiver<Task<'_, S>>, stop: &Stop<E>) {
    while let Ok(task) = tasks.recv() {
        if stop.stopped() {
            break;
        }
        match catch_unwind(AssertUnwindSafe(|| task(&mut state))) {
            Ok(true) => {}
            Ok(false) => break,
            Err(_) => {
                stop.fail(Halt::Broken("a stem worker panicked".into()));
                break;
            }
        }
    }
}

/// Run `work` on up to four lanes, each starting from `state()`. The first failure or a cancel stops them all.
pub(super) fn run<'a, S: 'a, E: Send, T>(
    lanes: NonZeroUsize,
    stop: &'a Stop<E>,
    cancelled: &'a dyn Fn() -> bool,
    state: impl Fn() -> S + Sync,
    work: impl FnOnce(&Pool<'a, S, E>) -> Result<T, Halted>,
) -> Result<T, Halt<E>> {
    let result = thread::scope(|scope| {
        let mut pool = Pool {
            lanes: Vec::new(),
            stop,
            cancelled,
        };
        for _ in 0..lanes.get().min(MAX_LANES) {
            let (send, tasks) = sync_channel(QUEUE_CAPACITY);
            let state = &state;
            thread::Builder::new()
                .spawn_scoped(scope, move || serve(state(), tasks, stop))
                .map_err(|error| stop.fail(Halt::Broken(error.to_string())))?;
            pool.lanes.push(send);
        }
        let result = work(&pool);
        // The lanes end once their queues close, before the scope joins them.
        drop(pool);
        result
    });
    match stop.cause.lock().unwrap().take() {
        Some(cause) => Err(cause),
        None => Ok(result.expect("a halted pool records its cause")),
    }
}
