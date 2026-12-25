//! One opening or closing at a time, which says what it is doing and can be stopped.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
pub struct Job { step: Mutex<String>, cancelled: AtomicBool, told: Option<Box<dyn Fn(&str) + Send + Sync>> }

impl Job {
    /// `told` hears every step, and an empty one when the job is over.
    pub fn new(told: impl Fn(&str) + Send + Sync + 'static) -> Job { Job { told: Some(Box::new(told)), ..Job::default() } }

    pub fn say(&self, step: &str) {
        if self.cancelled() && !step.is_empty() { return; } // "Stopping…" stays
        *self.step.lock().unwrap() = step.into();
        if let Some(told) = &self.told { told(step); }
    }

    pub fn cancelled(&self) -> bool { self.cancelled.load(Ordering::Relaxed) }

    fn cancel(&self) {
        self.say("Stopping…");
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn pause(&self, time: Duration) { if !self.cancelled() { std::thread::sleep(time); } }
}

#[derive(Default)]
pub struct Turn { now: Mutex<Option<Arc<Job>>>, count: AtomicU64 }

/// Ends the job when dropped.
pub struct Running<'a> { turn: &'a Turn, pub job: Arc<Job> }

impl Turn {
    /// Refused while another job runs: waiting in line would look like Anchor is stuck.
    pub fn begin(&self, job: Job) -> Result<Running<'_>, String> {
        let mut now = self.now.lock().unwrap();
        if now.is_some() { return Err("Anchor is still opening or closing windows. Wait for it to finish, or choose Cancel.".into()); }
        self.count.fetch_add(1, Ordering::Relaxed);
        let job = Arc::new(job);
        *now = Some(job.clone());
        Ok(Running { turn: self, job })
    }

    pub fn cancel(&self) {
        let job = self.now.lock().unwrap().clone();
        if let Some(job) = job { job.cancel(); }
    }

    /// The step of the running job. None if there is no job.
    pub fn step(&self) -> Option<String> { self.now.lock().unwrap().as_ref().map(|job| job.step.lock().unwrap().clone()) }

    /// What `view` makes of the `core` and a fresh `read` of the screen. The step of the running job instead,
    /// if there is one: this never waits for a job, which holds the core for as long as it runs.
    pub fn look<C, S, V>(&self, core: &Mutex<C>, read: impl Fn() -> S, view: impl Fn(&mut C, &S) -> V) -> Result<V, String> {
        loop {
            let count = self.count.load(Ordering::Relaxed);
            if let Some(step) = self.step() { return Err(step); }
            let screen = read();
            let mut core = loop {
                if let Some(step) = self.step() { return Err(step); }
                if let Ok(core) = core.try_lock() { break core; }
                std::thread::sleep(Duration::from_millis(5)); // another look, done in a moment
            };
            // If a job came and went meanwhile, this is not how the screen looks now.
            if self.count.load(Ordering::Relaxed) == count { return Ok(view(&mut core, &screen)); }
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        *self.turn.now.lock().unwrap() = None;
        self.job.say("");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_job_is_refused_until_the_first_ends() {
        let turn = Turn::default();
        let first = turn.begin(Job::default()).ok().unwrap();
        first.job.say("Opening Notes…");
        assert_eq!(turn.step().as_deref(), Some("Opening Notes…"));
        assert!(turn.begin(Job::default()).is_err());
        drop(first);
        assert_eq!(turn.step(), None);
        assert!(turn.begin(Job::default()).is_ok());
    }

    #[test]
    fn cancelling_reaches_the_job_and_stays_on_screen() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let (turn, log) = (Turn::default(), heard.clone());
        turn.cancel(); // nothing to stop
        let running = turn.begin(Job::new(move |step| log.lock().unwrap().push(step.to_string()))).ok().unwrap();
        turn.cancel();
        running.job.say("Opening Notes…");
        assert!(running.job.cancelled());
        drop(running);
        assert_eq!(*heard.lock().unwrap(), ["Stopping…", ""]);
    }

    #[test]
    fn a_look_never_waits_for_a_job_and_never_shows_a_screen_from_before_one() {
        // The core and the "screen" hold the same number whenever no job runs.
        let (turn, core, screen) = (Turn::default(), Mutex::new(0u64), AtomicU64::new(0));
        let stop = AtomicBool::new(false);
        std::thread::scope(|all| {
            for _ in 0..4 {
                all.spawn(|| while !stop.load(Ordering::Relaxed) {
                    let start = std::time::Instant::now();
                    let seen = turn.look(&core, || {
                        let seen = screen.load(Ordering::SeqCst);
                        std::thread::sleep(Duration::from_micros(200)); // a slow browser
                        seen
                    }, |core, screen| (*core, *screen));
                    if let Ok((core, screen)) = seen { assert_eq!(core, screen); }
                    assert!(start.elapsed() < Duration::from_secs(5));
                });
            }
            // Four people press buttons at once.
            let mashers: Vec<_> = (0..4).map(|_| all.spawn(|| {
                let mut done = 0;
                for _ in 0..200 {
                    if let Ok(_running) = turn.begin(Job::default()) {
                        let mut core = core.lock().unwrap();
                        *core += 1;
                        std::thread::sleep(Duration::from_micros(300));
                        screen.fetch_add(1, Ordering::SeqCst);
                        done += 1;
                    }
                    turn.cancel();
                    std::thread::sleep(Duration::from_micros(700));
                }
                done
            })).collect();
            let done: u64 = mashers.into_iter().map(|m| m.join().unwrap()).sum();
            stop.store(true, Ordering::Relaxed);
            assert!(done > 0);
        });
        assert_eq!(*core.lock().unwrap(), screen.load(Ordering::SeqCst));
        assert_eq!(turn.step(), None);
    }
}
