//! Minimal throttled progress display.
//!
//! The producer thread calls `update`; a mutex keeps the counters coherent.
//! Rendering is throttled so progress text does not dominate CPU time.

use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::stats::{human_bytes, human_duration, human_rate};

struct State {
    done: u64,
    start: Instant,
    last_render: Instant,
    rendered: bool,
    finished: bool,
}

pub struct Progress {
    enabled: bool,
    total: Mutex<Option<u64>>,
    label: Mutex<String>,
    state: Mutex<State>,
}

impl Progress {
    pub fn new(enabled: bool, total: Option<u64>, label: impl Into<String>) -> Self {
        let now = Instant::now();
        Self {
            enabled,
            total: Mutex::new(total.filter(|t| *t > 0)),
            label: Mutex::new(label.into()),
            state: Mutex::new(State {
                done: 0,
                start: now,
                last_render: now,
                rendered: false,
                finished: false,
            }),
        }
    }

    pub fn set_total(&self, total: Option<u64>) {
        *self.total.lock().unwrap() = total.filter(|t| *t > 0);
    }

    pub fn set_label(&self, label: impl Into<String>) {
        *self.label.lock().unwrap() = label.into();
    }

    pub fn update(&self, n: u64) {
        if !self.enabled || n == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap();
        state.done += n;
        let now = Instant::now();
        if now.duration_since(state.last_render) >= Duration::from_millis(100) {
            state.last_render = now;
            self.render(&state, now, false);
            state.rendered = true;
        }
    }

    pub fn finish(&self) {
        if !self.enabled {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.finished {
            return;
        }
        state.finished = true;
        if state.rendered {
            self.render(&state, Instant::now(), true);
            eprintln!();
        }
    }

    fn render(&self, state: &State, now: Instant, final_frame: bool) {
        let elapsed = now.duration_since(state.start).as_secs_f64().max(1e-9);
        let rate = state.done as f64 / elapsed;
        let label = self.label.lock().unwrap().clone();

        let mut line = String::new();
        if !label.is_empty() {
            line.push_str(&label);
            line.push_str("  ");
        }

        if let Some(total) = *self.total.lock().unwrap() {
            let frac = (state.done as f64 / total as f64).min(1.0);
            let width = 24;
            let filled = (frac * width as f64) as usize;
            line.push('[');
            line.push_str(&"#".repeat(filled));
            line.push_str(&"-".repeat(width - filled));
            line.push(']');
            line.push_str(&format!(" {:.1}%", frac * 100.0));
            line.push_str(&format!(
                "  {} / {}",
                human_bytes(state.done),
                human_bytes(total)
            ));
            if !final_frame && rate > 0.0 {
                let remaining = total.saturating_sub(state.done) as f64;
                line.push_str(&format!("  eta {}", human_duration(remaining / rate)));
            }
        } else {
            line.push_str(&human_bytes(state.done));
        }

        if !final_frame {
            line.push_str(&format!("  {}", human_rate(rate)));
        }

        let mut stderr = std::io::stderr().lock();
        let _ = write!(stderr, "\r{:<100}", line);
        let _ = stderr.flush();
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        self.finish();
    }
}
