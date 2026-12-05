//! Opt-in measurements for the NFR check (T17), off unless their env var is set:
//! `RD_TRACE_STARTUP` logs the wall clock when the first frame is built (compare with the launch time),
//! `RD_TRACE_SCROLL` scrolls the page under the window centre for 5 s and logs the frame times.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Event, Modifiers, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase, vec2,
};

/// Lets the lists load and the window settle before scrolling starts.
const SCROLL_AFTER: Duration = Duration::from_secs(2);
const SCROLL_FOR: Duration = Duration::from_secs(5);
const SCROLL_STEP: f32 = 40.0;

pub struct Trace {
    startup: bool,
    scroll: Option<Scroll>,
}

struct Scroll {
    started: Instant,
    last: Option<Instant>,
    /// Wall time between frames, ms.
    intervals: Vec<f32>,
    /// CPU time eframe spent on a frame (UI pass and tessellation), ms.
    cpu: Vec<f32>,
}

impl Trace {
    pub fn from_env() -> Self {
        let scroll = std::env::var_os("RD_TRACE_SCROLL").map(|_| Scroll {
            started: Instant::now(),
            last: None,
            intervals: Vec::new(),
            cpu: Vec::new(),
        });
        Self {
            startup: std::env::var_os("RD_TRACE_STARTUP").is_some(),
            scroll,
        }
    }

    /// Once per frame; `cpu_usage` is eframe's figure for the previous frame, in seconds.
    pub fn frame(&mut self, ctx: &egui::Context, cpu_usage: Option<f32>) {
        if std::mem::take(&mut self.startup) {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            eprintln!(
                "rd-trace first-frame unix_ms={}",
                now.unwrap_or_default().as_millis()
            );
        }
        let Some(scroll) = &mut self.scroll else {
            return;
        };
        let elapsed = scroll.started.elapsed();
        if elapsed < SCROLL_AFTER {
            ctx.request_repaint_after(SCROLL_AFTER - elapsed);
            return;
        }
        let now = Instant::now();
        if let Some(last) = scroll.last.replace(now) {
            scroll.intervals.push((now - last).as_secs_f32() * 1000.0);
            scroll.cpu.extend(cpu_usage.map(|seconds| seconds * 1000.0));
        }
        if elapsed < SCROLL_AFTER + SCROLL_FOR {
            ctx.request_repaint();
            return;
        }
        eprintln!(
            "rd-trace scroll frames={} interval_ms p50={:.1} p95={:.1} max={:.1} cpu_ms p50={:.1} p95={:.1} max={:.1}",
            scroll.intervals.len(),
            percentile(&mut scroll.intervals, 50),
            percentile(&mut scroll.intervals, 95),
            percentile(&mut scroll.intervals, 100),
            percentile(&mut scroll.cpu, 50),
            percentile(&mut scroll.cpu, 95),
            percentile(&mut scroll.cpu, 100),
        );
        self.scroll = None;
    }

    /// Adds a wheel step over the window centre while scrolling.
    pub fn input(&self, ctx: &egui::Context, raw: &mut RawInput) {
        let scrolling = self.scroll.as_ref().is_some_and(|scroll| {
            (SCROLL_AFTER..SCROLL_AFTER + SCROLL_FOR).contains(&scroll.started.elapsed())
        });
        if !scrolling {
            return;
        }
        raw.events
            .push(Event::PointerMoved(ctx.content_rect().center()));
        raw.events.push(Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0.0, -SCROLL_STEP),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        });
    }
}

/// Nearest-rank percentile; 0 for no values.
fn percentile(values: &mut [f32], percent: usize) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f32::total_cmp);
    values[(values.len() - 1) * percent / 100]
}

#[cfg(test)]
mod tests {
    use super::percentile;

    #[test]
    fn percentile_picks_the_nearest_rank() {
        let mut values: Vec<f32> = (1..=20).rev().map(|v| v as f32).collect();
        assert_eq!(percentile(&mut values, 50), 10.0);
        assert_eq!(percentile(&mut values, 95), 19.0);
        assert_eq!(percentile(&mut values, 100), 20.0);
        assert_eq!(percentile(&mut [], 95), 0.0);
    }
}
