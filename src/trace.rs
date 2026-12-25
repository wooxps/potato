use crate::job::Job;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Trace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spike: Option<Spike>,
    #[serde(skip)]
    previous: Vec<Process>,
    pub points: Vec<Point>,
    pub processes: Vec<Process>,
    #[serde(skip)]
    next: u64,
    #[serde(skip)]
    interval: u64,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Point {
    pub ms: u64,
    pub bytes: u64,
    pub cpu_us: u64,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub bytes: u64,
    pub cpu_us: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Spike {
    pub from_ms: u64,
    pub to_ms: u64,
    pub growth_bytes: u64,
    pub process: Option<Process>,
}

impl Trace {
    pub fn poll(&mut self, job: &Job, ms: u64) {
        if ms < self.next {
            return;
        }
        self.interval = self.interval.max(25);
        if self.points.len() >= 96 {
            let last = self.points.pop().unwrap();
            self.points = self.points.drain(..).step_by(2).collect();
            self.points.push(last);
            self.interval *= 2;
        }
        self.next = ms + self.interval;
        let Some((point, list)) = job.snapshot(ms) else {
            return;
        };
        self.observe(point, list);
    }

    fn observe(&mut self, point: Point, list: Vec<Process>) {
        if let Some(last) = self.points.last() {
            let growth = point.bytes.saturating_sub(last.bytes);
            if growth > 0 && self.spike.as_ref().is_none_or(|s| growth > s.growth_bytes) {
                let process = list
                    .iter()
                    .filter_map(|p| {
                        let old = self
                            .previous
                            .iter()
                            .find(|v| v.pid == p.pid && v.name == p.name);
                        let bytes = p.bytes.saturating_sub(old.map_or(0, |v| v.bytes));
                        (bytes > 0).then(|| Process {
                            bytes,
                            cpu_us: p.cpu_us.saturating_sub(old.map_or(0, |v| v.cpu_us)),
                            ..p.clone()
                        })
                    })
                    .max_by_key(|p| p.bytes);
                self.spike = Some(Spike {
                    from_ms: last.ms,
                    to_ms: point.ms,
                    growth_bytes: growth,
                    process,
                });
            }
        }
        self.points.push(point);
        for p in &list {
            if let Some(prev) = self
                .processes
                .iter_mut()
                .find(|old| old.pid == p.pid && old.name == p.name)
            {
                prev.bytes = prev.bytes.max(p.bytes);
                prev.cpu_us = prev.cpu_us.max(p.cpu_us);
            } else if self.processes.len() < 96 {
                self.processes.push(p.clone());
            }
        }
        self.previous = list;
    }
}
