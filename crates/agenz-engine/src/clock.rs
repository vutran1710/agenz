//! Clocks that stop while people are asked: a step's timeout and the run's working time
//! exclude time spent waiting for an answer (`07-execution.md`, "One step" and "Asks").

use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

#[derive(Clone, Copy, Debug)]
struct Watch {
    /// Time counted before `since`.
    base: Duration,
    /// Running since, or stopped.
    since: Option<Instant>,
}

impl Watch {
    fn elapsed(&self) -> Duration {
        self.base + self.since.map(|s| s.elapsed()).unwrap_or_default()
    }
}

/// A stopwatch that can be stopped and restarted, and awaited until it reaches a limit.
pub(crate) struct Stopwatch {
    tx: watch::Sender<Watch>,
}

impl Stopwatch {
    pub fn new(base: Duration, running: bool) -> Self {
        let (tx, _) = watch::channel(Watch { base, since: running.then(Instant::now) });
        Stopwatch { tx }
    }

    pub fn elapsed(&self) -> Duration {
        self.tx.borrow().elapsed()
    }

    fn set_running(&self, on: bool) {
        self.tx.send_if_modified(|w| match (on, w.since) {
            (true, None) => {
                w.since = Some(Instant::now());
                true
            }
            (false, Some(s)) => {
                w.base += s.elapsed();
                w.since = None;
                true
            }
            _ => false,
        });
    }

    /// Resolves once the stopwatch shows at least `limit`.
    pub async fn reached(&self, limit: Duration) {
        let mut rx = self.tx.subscribe();
        loop {
            let w = *rx.borrow_and_update();
            let el = w.elapsed();
            if el >= limit {
                return;
            }
            if w.since.is_some() {
                tokio::select! {
                    _ = tokio::time::sleep(limit - el) => {}
                    r = rx.changed() => if r.is_err() { std::future::pending::<()>().await },
                }
            } else if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// A step's clock: stopped while any of its asks waits for a person.
pub(crate) struct StepTimer {
    watch: Stopwatch,
    holds: Mutex<u32>,
}

impl StepTimer {
    pub fn new() -> Self {
        StepTimer { watch: Stopwatch::new(Duration::ZERO, true), holds: Mutex::new(0) }
    }
    pub fn elapsed(&self) -> Duration {
        self.watch.elapsed()
    }
    pub async fn reached(&self, limit: Duration) {
        self.watch.reached(limit).await
    }
    fn hold(&self) {
        let mut h = self.holds.lock().expect("holds");
        *h += 1;
        self.watch.set_running(false);
    }
    fn release(&self) {
        let mut h = self.holds.lock().expect("holds");
        *h = h.saturating_sub(1);
        if *h == 0 {
            self.watch.set_running(true);
        }
    }
}

/// The run's working time: it runs unless every step in flight is waiting for a
/// person.
pub(crate) struct RunClock {
    watch: Stopwatch,
    /// (steps executing, steps asking).
    counts: Mutex<(u32, u32)>,
}

impl RunClock {
    pub fn new(base: Duration) -> Self {
        RunClock { watch: Stopwatch::new(base, true), counts: Mutex::new((0, 0)) }
    }
    pub fn elapsed(&self) -> Duration {
        self.watch.elapsed()
    }
    pub async fn reached(&self, limit: Duration) {
        self.watch.reached(limit).await
    }
    fn update(&self, f: impl FnOnce(&mut (u32, u32))) {
        let mut c = self.counts.lock().expect("counts");
        f(&mut c);
        let (executing, asking) = *c;
        self.watch.set_running(!(executing > 0 && asking >= executing));
    }
    pub fn exec_begin(&self) {
        self.update(|c| c.0 += 1);
    }
    pub fn exec_end(&self) {
        self.update(|c| c.0 = c.0.saturating_sub(1));
    }
    fn ask_begin(&self) {
        self.update(|c| c.1 += 1);
    }
    fn ask_end(&self) {
        self.update(|c| c.1 = c.1.saturating_sub(1));
    }
}

/// Held while a person is asked: stops the step's clock and, when every step in
/// flight is asking, the run's working time.
pub(crate) struct AskGuard<'a> {
    timer: &'a StepTimer,
    clock: &'a RunClock,
}

impl<'a> AskGuard<'a> {
    pub fn new(timer: &'a StepTimer, clock: &'a RunClock) -> Self {
        timer.hold();
        clock.ask_begin();
        AskGuard { timer, clock }
    }
}

impl Drop for AskGuard<'_> {
    fn drop(&mut self) {
        self.timer.release();
        self.clock.ask_end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn asking_stops_the_step_clock() {
        let timer = StepTimer::new();
        let clock = RunClock::new(Duration::ZERO);
        clock.exec_begin();
        tokio::time::sleep(Duration::from_secs(1)).await;
        {
            let _g = AskGuard::new(&timer, &clock);
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(timer.elapsed().as_secs(), 2);
        assert_eq!(clock.elapsed().as_secs(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn reached_waits_for_running_time_only() {
        let timer = StepTimer::new();
        let clock = RunClock::new(Duration::ZERO);
        let start = Instant::now();
        let g = AskGuard::new(&timer, &clock);
        let held = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(g);
        };
        tokio::join!(held, timer.reached(Duration::from_secs(3)));
        assert_eq!(start.elapsed().as_secs(), 8);
    }
}
