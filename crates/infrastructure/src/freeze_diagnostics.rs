//! Opt-in phase-only observer for synthetic desktop freeze tests.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

thread_local! {
    static ACTIVE: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

#[derive(Clone)]
pub struct Probe {
    started: Instant,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    active: Vec<(&'static str, Instant)>,
    completed: BTreeMap<&'static str, (u32, Duration, Duration)>,
}

impl Probe {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            state: Arc::default(),
        }
    }

    pub fn attach(&self) -> Attachment {
        let previous = ACTIVE.with(|active| active.replace(Some(self.clone())));
        Attachment(previous)
    }

    pub fn worker_started(&self) {
        if let Ok(mut state) = self.state.lock() {
            let elapsed = self.started.elapsed();
            state
                .completed
                .insert("worker_spawn", (1, elapsed, elapsed));
        }
    }

    /// No raw SQL, paths, IDs or contents. Never block the test deadline.
    pub fn snapshot(&self) -> String {
        let Ok(state) = self.state.try_lock() else {
            return "observer_busy".into();
        };
        let active: Vec<_> = state
            .active
            .iter()
            .map(|(phase, at)| (*phase, at.elapsed().as_millis()))
            .collect();
        let completed: Vec<_> = state
            .completed
            .iter()
            .map(|(phase, (count, total, max))| {
                (*phase, *count, total.as_millis(), max.as_millis())
            })
            .collect();
        drop(state);
        format!("active=(phase,ms){active:?} finished=(phase,count,total_ms,max_ms){completed:?}")
    }
}

impl Default for Probe {
    fn default() -> Self {
        Self::new()
    }
}

#[must_use]
pub struct Attachment(Option<Probe>);
impl Drop for Attachment {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.replace(self.0.take());
        });
    }
}

#[must_use]
pub struct Span(Option<(Probe, &'static str)>);

pub fn phase(label: &'static str) -> Span {
    Span(ACTIVE.with(|active| {
        let probe = active.borrow().clone()?;
        probe
            .state
            .lock()
            .ok()?
            .active
            .push((label, Instant::now()));
        Some((probe, label))
    }))
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some((probe, label)) = &self.0 else {
            return;
        };
        if let Ok(mut state) = probe.state.lock() {
            let Some((actual, at)) = state.active.pop() else {
                return;
            };
            debug_assert_eq!(*label, actual);
            let elapsed = at.elapsed();
            let entry = state.completed.entry(actual).or_default();
            entry.0 += 1;
            entry.1 += elapsed;
            entry.2 = entry.2.max(elapsed);
        }
    }
}
