//! Synthetic test-only dataset operation telemetry. Never captures paths,
//! SQL text, request values, returned content or underlying error messages.
use std::{
    cell::Cell,
    fmt,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(crate) struct Trace {
    phase: &'static str,
    sqlite: Option<(rusqlite::ErrorCode, i32)>,
}

thread_local! {
    static ACTIVE: Cell<Option<Trace>> = const { Cell::new(None) };
}

pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, Duration, Trace) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.with(|slot| slot.set(None));
        }
    }
    ACTIVE.with(|slot| {
        assert!(slot
            .replace(Some(Trace {
                phase: "dispatch",
                sqlite: None
            }))
            .is_none());
    });
    let _reset = Reset;
    let start = Instant::now();
    let result = run();
    let elapsed = start.elapsed();
    let trace = ACTIVE.with(|slot| slot.get().unwrap());
    (result, elapsed, trace)
}

pub(crate) fn phase(label: &'static str) {
    ACTIVE.with(|slot| {
        if slot.get().is_some() {
            slot.set(Some(Trace {
                phase: label,
                sqlite: None,
            }));
        }
    });
}

pub(crate) fn sqlite(error: &rusqlite::Error) {
    if let rusqlite::Error::SqliteFailure(code, _) = error {
        ACTIVE.with(|slot| {
            if let Some(mut state) = slot.get() {
                state.sqlite = Some((code.code, code.extended_code));
                slot.set(Some(state));
            }
        });
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "phase={} ", self.phase)?;
        match self.sqlite {
            Some((kind, extended)) => write!(f, "sqlite_kind={kind:?} sqlite_extended={extended}"),
            None => write!(f, "sqlite_kind=none sqlite_extended=none"),
        }
    }
}
