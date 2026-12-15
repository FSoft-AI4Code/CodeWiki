//! `codewiki/cli/utils/progress.py`: stage lines and the module progress bar.
use crate::deps::click::{self, Color, Style};
use crate::py::datetime::time;

/// `ProgressTracker`: the stage lines of a generation.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressTracker {
    pub total_stages: usize,
    pub current_stage: usize,
    pub stage_progress: f64,
    pub start_time: f64,
    pub verbose: bool,
    pub current_stage_start: f64,
}

impl ProgressTracker {
    /// The part of the whole time each stage takes.
    pub const STAGE_WEIGHTS: [(usize, f64); 5] =
        [(1, 0.40), (2, 0.20), (3, 0.30), (4, 0.05), (5, 0.05)];
    pub const STAGE_NAMES: [(usize, &'static str); 5] = [
        (1, "Dependency Analysis"),
        (2, "Module Clustering"),
        (3, "Documentation Generation"),
        (4, "HTML Generation"),
        (5, "Finalization"),
    ];

    /// `ProgressTracker(total_stages, verbose)`.
    pub fn new(total_stages: usize, verbose: bool) -> ProgressTracker {
        let start_time = time();
        ProgressTracker {
            total_stages,
            current_stage: 0,
            stage_progress: 0.0,
            start_time,
            verbose,
            current_stage_start: start_time,
        }
    }

    /// `STAGE_WEIGHTS.get(stage, 0)`
    fn weight(stage: usize) -> f64 {
        Self::STAGE_WEIGHTS
            .iter()
            .find(|(s, _)| *s == stage)
            .map_or(0.0, |(_, w)| *w)
    }

    /// `STAGE_NAMES.get(stage, f"Stage {stage}")`
    fn stage_name(stage: usize) -> String {
        Self::STAGE_NAMES
            .iter()
            .find(|(s, _)| *s == stage)
            .map_or_else(|| format!("Stage {stage}"), |(_, n)| (*n).to_string())
    }

    /// `start_stage(stage, description)`: sets the stage and prints its line.
    pub fn start_stage(&mut self, stage: usize, description: Option<&str>) {
        self.current_stage = stage;
        self.stage_progress = 0.0;
        self.current_stage_start = time();

        let stage_name = match description.filter(|d| !d.is_empty()) {
            Some(d) => d.to_string(),
            None => Self::stage_name(stage),
        };

        let style = Style::fg(Color::Blue).bold();
        if self.verbose {
            let elapsed = self.format_elapsed();
            click::secho(
                &format!(
                    "\n[{elapsed}] Phase {stage}/{}: {stage_name}",
                    self.total_stages
                ),
                style,
            );
        } else {
            click::secho(
                &format!("[{stage}/{}] {stage_name}", self.total_stages),
                style,
            );
        }
    }

    /// `update_stage(progress, message)`
    pub fn update_stage(&mut self, progress: f64, message: Option<&str>) {
        self.stage_progress = progress.max(0.0).min(1.0);

        if let (true, Some(message)) = (self.verbose, message.filter(|m| !m.is_empty())) {
            let elapsed = self.format_elapsed();
            click::echo(&format!("[{elapsed}]   {message}"));
        }
    }

    /// `complete_stage(message)`
    pub fn complete_stage(&mut self, message: Option<&str>) {
        self.stage_progress = 1.0;

        if self.verbose {
            let elapsed = self.format_elapsed();
            let stage_time = time() - self.current_stage_start;
            let stage_name = Self::stage_name(self.current_stage);
            click::secho(
                &format!("[{elapsed}]   {stage_name} complete ({stage_time:.1}s)"),
                Style::fg(Color::Green),
            );
            if let Some(message) = message.filter(|m| !m.is_empty()) {
                click::echo(&format!("[{elapsed}]   {message}"));
            }
        }
    }

    /// The weights of the stages before the current one, plus the current one's share.
    pub fn get_overall_progress(&self) -> f64 {
        let completed_weight = py_sum((1..self.current_stage).map(Self::weight));
        let current_weight = Self::weight(self.current_stage) * self.stage_progress;
        completed_weight + current_weight
    }

    /// `_format_elapsed()`
    fn format_elapsed(&self) -> String {
        let elapsed = time() - self.start_time;
        let minutes = (elapsed / 60.0).floor() as i64;
        let seconds = elapsed.rem_euclid(60.0) as i64;
        if minutes > 0 {
            format!("{minutes:02}:{seconds:02}")
        } else {
            format!("00:{seconds:02}")
        }
    }

    /// The time left by the rule of three; None while nothing is done.
    pub fn get_eta(&self) -> Option<String> {
        let elapsed = time() - self.start_time;
        let progress = self.get_overall_progress();

        if progress <= 0.0 {
            return None;
        }

        let total_estimated = elapsed / progress;
        let remaining = total_estimated - elapsed;

        if remaining < 0.0 {
            return Some("< 1 min".to_string());
        }

        let mut minutes = (remaining / 60.0).floor() as i64;
        let seconds = remaining.rem_euclid(60.0) as i64;

        Some(if minutes > 60 {
            let hours = minutes / 60;
            minutes %= 60;
            format!("{hours}h {minutes}m")
        } else if minutes > 0 {
            format!("{minutes}m {seconds}s")
        } else {
            format!("{seconds}s")
        })
    }
}

/// Python 3.12's `sum()` of floats: Neumaier's compensated sum, the compensation added at the end
/// (so 0.4 + 0.2 + 0.3 + 0.05 + 0.05 is 1.0, not 1.0000000000000002).
fn py_sum(items: impl Iterator<Item = f64>) -> f64 {
    let mut total = 0.0_f64;
    let mut c = 0.0_f64;
    for x in items {
        let t = total + x;
        if total.abs() >= x.abs() {
            c += (total - t) + x;
        } else {
            c += (x - t) + total;
        }
        total = t;
    }
    if c != 0.0 && c.is_finite() {
        total += c;
    }
    total
}

/// `ModuleProgressBar`: one step per module.
pub struct ModuleProgressBar {
    pub total_modules: usize,
    pub current_module: usize,
    pub verbose: bool,
    /// The click bar `Generating modules`; None when verbose and after `finish`.
    pub bar: Option<click::ProgressBar>,
}

impl ModuleProgressBar {
    /// `ModuleProgressBar(total_modules, verbose)`: when not verbose, makes the bar and enters it.
    pub fn new(total_modules: usize, verbose: bool) -> ModuleProgressBar {
        let bar = if verbose {
            None
        } else {
            let mut bar = click::ProgressBar::new(total_modules, "Generating modules");
            bar.enter();
            Some(bar)
        };
        ModuleProgressBar {
            total_modules,
            current_module: 0,
            verbose,
            bar,
        }
    }

    /// `update(module_name, cached)`: one module more.
    pub fn update(&mut self, module_name: &str, cached: bool) {
        self.current_module += 1;

        if self.verbose {
            let status = if cached {
                "✓ (cached)"
            } else {
                "⟳ (generating)"
            };
            click::echo(&format!(
                "  [{}/{}] {module_name}... {status}",
                self.current_module, self.total_modules
            ));
        } else if let Some(bar) = self.bar.as_mut() {
            bar.update(1);
        }
    }

    /// Ends the bar (once).
    pub fn finish(&mut self) {
        if let Some(mut bar) = self.bar.take() {
            bar.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracker(stage: usize, progress: f64, started_ago: f64) -> ProgressTracker {
        let mut t = ProgressTracker::new(5, false);
        t.current_stage = stage;
        t.stage_progress = progress;
        t.start_time = time() - started_ago;
        t
    }

    #[test]
    fn test_overall_progress_adds_the_stage_weights() {
        assert_eq!(
            tracker(3, 0.5, 0.0).get_overall_progress(),
            0.7500000000000001
        );
        assert_eq!(tracker(6, 1.0, 0.0).get_overall_progress(), 1.0);
        assert_eq!(tracker(0, 0.0, 0.0).get_overall_progress(), 0.0);
        // Python 3.12's sum(): 0.4 + 0.2 + 0.3 is 0.9
        assert_eq!(tracker(4, 0.0, 0.0).get_overall_progress(), 0.9);
        let mut t = tracker(1, 0.0, 0.0);
        t.stage_progress = f64::NAN.max(0.0).min(1.0);
        assert_eq!(t.stage_progress, 0.0);
    }

    #[test]
    fn test_format_elapsed_and_eta() {
        assert_eq!(tracker(0, 0.0, 125.4).format_elapsed(), "02:05");
        assert_eq!(tracker(0, 0.0, 5.4).format_elapsed(), "00:05");
        assert_eq!(tracker(0, 0.0, 5.4).get_eta(), None);
        // 100 s ago (a little more, so the float clock cannot land on 6m 39s)
        assert_eq!(tracker(1, 0.5, 100.2).get_eta().as_deref(), Some("6m 40s"));
        assert_eq!(tracker(1, 0.01, 100.2).get_eta().as_deref(), Some("6h 55m"));
        assert_eq!(ProgressTracker::stage_name(9), "Stage 9");
    }
}
