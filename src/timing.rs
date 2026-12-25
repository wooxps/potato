use crate::{
    runner::Sample,
    suite::{Case, Trial},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Faster,
    Slower,
    Inconclusive,
    #[default]
    Unavailable,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Faster => "Faster",
            Self::Slower => "Slower",
            Self::Inconclusive => "Inconclusive",
            Self::Unavailable => "No comparison",
        }
    }
}

fn range(c: &Case, metric: fn(&Sample) -> u64) -> (u64, u64) {
    let mut values: Vec<_> = c.runs.iter().map(metric).collect();
    values.sort_unstable();
    if values.is_empty() {
        return (0, 0);
    }
    // Drop one outlier on each side only after five measurements.
    let trim = usize::from(values.len() >= 5);
    (values[trim], values[values.len() - 1 - trim])
}

pub fn noisy(c: &Case) -> bool {
    let (lo, hi) = range(c, |s| s.elapsed_ms);
    hi - lo > 2.max(c.median(|s| s.elapsed_ms) / 5)
}

pub fn verdict(a: &Trial, b: &Trial, cpu: bool) -> Verdict {
    if !a.ok() || !b.ok() || a.budget != b.budget {
        return Verdict::Unavailable;
    }
    compare(&a.cases, &b.cases, cpu)
}

pub fn case(a: &Case, b: &Case, cpu: bool) -> Verdict {
    if !a.ok() || !b.ok() {
        return Verdict::Unavailable;
    }
    compare(std::slice::from_ref(a), std::slice::from_ref(b), cpu)
}

fn compare(a: &[Case], b: &[Case], cpu: bool) -> Verdict {
    let metric: fn(&Sample) -> u64 = if cpu { |s| s.cpu_us } else { |s| s.elapsed_ms };
    let bounds = |t: &[Case]| -> Option<(u64, u64)> {
        let mut low = 0u64;
        let mut high = 0u64;
        for c in t {
            let (lo, hi) = range(c, metric);
            let tolerance = if cpu { 2000 } else { 2 };
            if c.runs.len() < 3 || hi - lo > tolerance.max(c.median(metric) / 5) {
                return None;
            }
            low = low.saturating_add(lo);
            high = high.saturating_add(hi);
        }
        Some((low, high))
    };
    let (Some((al, ah)), Some((bl, bh))) = (bounds(a), bounds(b)) else {
        return Verdict::Inconclusive;
    };
    let floor = if cpu { 1000 } else { 1 };
    if bh.saturating_add(floor) < al {
        Verdict::Faster
    } else if ah.saturating_add(floor) < bl {
        Verdict::Slower
    } else {
        Verdict::Inconclusive
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Budget;
    fn trial(times: &[u64]) -> Trial {
        Trial {
            budget: Budget {
                memory_mib: 128,
                cpu_percent: 50,
            },
            cases: vec![Case {
                runs: times
                    .iter()
                    .map(|&elapsed_ms| Sample {
                        elapsed_ms,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
        }
    }
    #[test]
    fn separates_consistent_improvements_from_noise() {
        let base = trial(&[100, 101, 99]);
        let fast = trial(&[40, 42, 41]);
        assert_eq!(verdict(&base, &fast, false), Verdict::Faster);
        assert_eq!(verdict(&fast, &base, false), Verdict::Slower);
        assert_eq!(
            verdict(&base, &trial(&[95, 98, 102]), false),
            Verdict::Inconclusive
        );
        assert_eq!(
            verdict(&trial(&[275, 1063]), &trial(&[642, 210]), false),
            Verdict::Inconclusive
        );
        let scattered = trial(&[40, 41, 65, 90, 100, 120, 130]);
        assert!(noisy(&scattered.cases[0]));
        assert_eq!(verdict(&base, &scattered, false), Verdict::Inconclusive);
    }
}
