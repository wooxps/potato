use crate::job::Job;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Trace {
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

impl Trace {
    pub fn poll(&mut self, job: &Job, ms: u64) {
        if ms < self.next {
            return;
        }
        self.interval = self.interval.max(25);
        if self.points.len() >= 96 {
            self.points = self.points.drain(..).step_by(2).collect();
            self.interval *= 2;
        }
        self.next = ms + self.interval;
        let Some((point, list)) = job.snapshot(ms) else {
            return;
        };
        self.points.push(point);
        for p in list {
            if let Some(prev) = self
                .processes
                .iter_mut()
                .find(|old| old.pid == p.pid && old.name == p.name)
            {
                prev.bytes = prev.bytes.max(p.bytes);
                prev.cpu_us = prev.cpu_us.max(p.cpu_us);
            } else if self.processes.len() < 96 {
                self.processes.push(p);
            }
        }
    }
}
