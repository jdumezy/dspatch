use anyhow::{Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Machine {
    pub cpu: u32,
    pub memory: u32, // GiB of unified memory
}

impl Machine {
    pub fn detect() -> Self {
        let cpu = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let mut bytes = 0u64;
        let mut size = size_of_val(&bytes);
        unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&mut bytes as *mut u64).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
        }
        Self {
            cpu,
            memory: ((bytes >> 30) as u32).max(1),
        }
    }
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Quiet,
    Balanced,
    Performance,
    Max,
    Custom,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Policy {
    pub profile: Profile,
    pub cpu: u32,
    pub memory: u32,
    pub gpu: u32,
    pub jobs: u32,
    pub boost: bool,
    pub paused: bool,
    pub settle: u32,
    pub timeout: u64,
    pub pressure_guard: bool,
}

impl Policy {
    pub fn new(machine: Machine) -> Self {
        let mut p = Self {
            profile: Profile::Balanced,
            cpu: 1,
            memory: 1,
            gpu: 1,
            jobs: 1,
            boost: true,
            paused: false,
            settle: 3,
            timeout: 1800,
            pressure_guard: true,
        };
        p.preset(Profile::Balanced, machine);
        p
    }

    fn preset(&mut self, profile: Profile, m: Machine) {
        let (cpu, memory, jobs, gpu) = match profile {
            Profile::Quiet => (m.cpu / 4, m.memory / 4, 1, 0),
            Profile::Balanced => (m.cpu / 2, m.memory / 2, 3, 1),
            Profile::Performance => (m.cpu.saturating_sub(2), m.memory * 3 / 4, 6, 1),
            Profile::Max => (m.cpu, m.memory.saturating_sub(2), m.cpu, 2),
            Profile::Custom => return,
        };
        self.profile = profile;
        self.cpu = cpu.max(1);
        self.memory = memory.max(1);
        self.jobs = jobs.min(m.cpu);
        self.gpu = gpu;
    }

    pub fn update(&self, patch: Patch, m: Machine) -> Result<Self> {
        let mut p = self.clone();
        if let Some(profile) = patch.profile {
            p.preset(profile, m);
        }
        if patch.cpu.is_some()
            || patch.memory.is_some()
            || patch.jobs.is_some()
            || patch.gpu.is_some()
        {
            p.profile = Profile::Custom;
        }
        macro_rules! assign {
            ($($name:ident),*) => { $(if let Some(v) = patch.$name { p.$name = v; })* };
        }
        assign!(
            cpu,
            memory,
            jobs,
            gpu,
            boost,
            settle,
            timeout,
            pressure_guard,
            paused
        );
        ensure!(
            (1..=m.cpu).contains(&p.cpu),
            "CPU workers must be between 1 and {}",
            m.cpu
        );
        ensure!(
            (1..=m.memory).contains(&p.memory),
            "Memory must be between 1 and {} GiB",
            m.memory
        );
        ensure!(
            (1..=m.cpu).contains(&p.jobs),
            "Parallel jobs must be between 1 and {}",
            m.cpu
        );
        ensure!(p.gpu <= 8, "GPU jobs must be between 0 and 8");
        ensure!(p.settle <= 300, "Settle time must be 0 to 300 seconds");
        ensure!(
            (1..=604800).contains(&p.timeout),
            "Timeout must be between 1s and 7d"
        );
        Ok(p)
    }
}

#[derive(Default, Debug, Serialize, Deserialize, clap::Args)]
pub struct Patch {
    #[arg(long, value_enum)]
    pub profile: Option<Profile>,
    #[arg(long)]
    pub cpu: Option<u32>,
    #[arg(long, alias="mem", value_parser=crate::memory, value_name="GiB")]
    pub memory: Option<u32>,
    #[arg(long)]
    pub gpu: Option<u32>,
    #[arg(long)]
    pub jobs: Option<u32>,
    #[arg(long)]
    pub boost: Option<bool>,
    #[arg(long, help = "Idle seconds before an exclusive benchmark")]
    pub settle: Option<u32>,
    #[arg(long, value_parser=crate::duration)]
    pub timeout: Option<u64>,
    #[arg(long)]
    pub pressure_guard: Option<bool>,
    #[arg(skip)]
    pub paused: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Background,
    #[default]
    Normal,
    High,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Spec {
    pub name: String,
    pub project: String,
    pub agent: Option<String>,
    pub cpu: Option<u32>,
    pub memory: Option<u32>,
    pub gpu: bool,
    pub priority: Priority,
    pub bench: bool,
    pub timeout: Option<u64>,
    pub wait: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Grant {
    pub cpu: u32,
    pub memory: u32,
    pub gpu: bool,
    pub boost: bool,
    pub quiet: bool,
    pub timeout: u64,
}

#[derive(Debug)]
pub struct Job {
    pub id: u64,
    pub spec: Spec,
    pub queued: Instant,
    pub started: Option<Instant>,
    pub grant: Grant,
    pub stop: Option<i32>,
    pub group: Option<i32>,
    pub signalled: Option<Instant>,
    pub reason: &'static str,
}

pub struct Scheduler {
    pub machine: Machine,
    pub policy: Policy,
    pub jobs: Vec<Job>,
    pub pressure: &'static str,
    idle_since: Instant,
    pub next: u64,
}

impl Scheduler {
    pub fn new(machine: Machine, policy: Policy) -> Self {
        Self {
            machine,
            policy,
            jobs: vec![],
            pressure: "normal",
            idle_since: Instant::now(),
            next: 1,
        }
    }

    pub fn add(&mut self, spec: Spec, now: Instant) -> Result<u64> {
        ensure!(
            spec.agent
                .as_deref()
                .is_none_or(|a| !a.is_empty() && a.len() <= 48 && !a.contains(char::is_control)),
            "Invalid agent label"
        );
        ensure!(self.jobs.len() < 256, "Queue full");
        ensure!(
            !spec.name.is_empty() && spec.name.len() <= 512,
            "Invalid job name"
        );
        ensure!(
            spec.cpu.is_none_or(|v| v > 0 && v <= self.machine.cpu),
            "Invalid CPU request"
        );
        ensure!(
            spec.memory
                .is_none_or(|v| v > 0 && v <= self.machine.memory),
            "Invalid memory request"
        );
        for t in [spec.timeout, spec.wait].into_iter().flatten() {
            ensure!(
                (1..=604800).contains(&t),
                "Deadline must be between 1s and 7d"
            );
        }
        let id = self.next;
        self.next += 1;
        self.jobs.push(Job {
            id,
            spec,
            queued: now,
            started: None,
            grant: Grant::default(),
            stop: None,
            group: None,
            signalled: None,
            reason: "Queued",
        });
        Ok(id)
    }

    pub fn remove(&mut self, id: u64, now: Instant) {
        let was_running = self.jobs.iter().any(|j| j.id == id && j.started.is_some());
        self.jobs.retain(|j| j.id != id);
        if was_running && self.jobs.iter().all(|j| j.started.is_none()) {
            self.idle_since = now;
        }
    }

    // Eligible benchmarks drain shared work before admission.
    pub fn schedule(&mut self, now: Instant) {
        let p = &self.policy;
        let mut cpu = p.cpu;
        let mut memory = p.memory;
        let mut gpu = p.gpu;
        let mut running = 0;
        let mut exclusive = false;
        let mut queue = Vec::new();
        for (i, j) in self.jobs.iter_mut().enumerate() {
            if let Some(start) = j.started {
                if now.duration_since(start).as_secs() >= j.grant.timeout {
                    j.stop.get_or_insert(124);
                }
                running += 1;
                exclusive |= j.spec.bench;
                cpu = cpu.saturating_sub(j.grant.cpu);
                memory = memory.saturating_sub(j.grant.memory);
                gpu = gpu.saturating_sub(u32::from(j.grant.gpu));
            } else {
                let age = now.duration_since(j.queued).as_secs();
                if age >= j.spec.wait.unwrap_or(3600) {
                    j.stop.get_or_insert(75);
                }
                if j.stop.is_some() {
                    continue;
                }
                let rank = match j.spec.priority {
                    Priority::High => 2,
                    Priority::Normal => 1,
                    Priority::Background => 0,
                };
                queue.push((std::cmp::Reverse(rank + age / 60), i));
                j.reason = "Waiting for capacity";
                let boost = j.spec.bench && p.boost;
                let limit = if boost { self.machine.cpu } else { p.cpu };
                j.grant = Grant {
                    cpu: j
                        .spec
                        .cpu
                        .unwrap_or(if j.spec.bench { limit } else { limit.min(4) }),
                    memory: j.spec.memory.unwrap_or(p.memory.min(2)),
                    gpu: j.spec.gpu,
                    boost,
                    quiet: !j.spec.bench
                        && (p.profile == Profile::Quiet || j.spec.priority == Priority::Background),
                    timeout: j.spec.timeout.unwrap_or(p.timeout),
                };
            }
        }
        queue.sort_unstable();
        let mut drain = false;
        for (_, i) in &queue {
            let j = &mut self.jobs[*i];
            let g = j.grant;
            j.reason = if p.paused {
                "Queue paused"
            } else if p.pressure_guard && matches!(self.pressure, "warning" | "critical") {
                "Memory pressure"
            } else if exclusive {
                "Benchmark running"
            } else if g.memory > p.memory {
                "Above memory budget"
            } else if !g.boost && g.cpu > p.cpu {
                "Above CPU budget"
            } else if !g.boost && g.gpu && p.gpu == 0 {
                "GPU disabled"
            } else {
                ""
            };
            if j.reason.is_empty() && j.spec.bench {
                if drain {
                    j.reason = "Earlier benchmark";
                    continue;
                }
                drain = true;
                if running > 0 {
                    j.reason = "Draining active jobs";
                } else if now.duration_since(self.idle_since) < Duration::from_secs(p.settle.into())
                {
                    j.reason = "Settling before benchmark";
                } else {
                    j.started = Some(now);
                    exclusive = true;
                }
            }
        }
        let mut reserve = false;
        for (_, i) in queue {
            let j = &mut self.jobs[i];
            if j.spec.bench || !j.reason.is_empty() {
                continue;
            }
            let g = j.grant;
            j.reason = if drain {
                "Benchmark pending"
            } else if reserve {
                "Earlier reservation"
            } else if running >= p.jobs {
                "Parallel job limit"
            } else if g.cpu > cpu {
                "Waiting for CPU"
            } else if g.memory > memory {
                "Waiting for memory"
            } else if g.gpu && gpu == 0 {
                "GPU busy"
            } else {
                j.started = Some(now);
                running += 1;
                cpu -= g.cpu;
                memory -= g.memory;
                gpu -= u32::from(g.gpu);
                ""
            };
            // Backfill for up to one minute.
            if j.started.is_none() && now.duration_since(j.queued).as_secs() >= 60 {
                reserve = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn queue() -> Scheduler {
        let m = Machine {
            cpu: 16,
            memory: 32,
        };
        Scheduler::new(m, Policy::new(m))
    }
    fn job() -> Spec {
        Spec {
            name: "build".into(),
            ..Default::default()
        }
    }
    #[test]
    fn exclusive_drains_and_waits_for_cooldown() {
        let mut q = queue();
        let now = Instant::now();
        q.add(job(), now).unwrap();
        q.schedule(now);
        q.add(
            Spec {
                bench: true,
                ..job()
            },
            now,
        )
        .unwrap();
        q.add(job(), now).unwrap();
        q.schedule(now);
        assert!(q.jobs[1..].iter().all(|j| j.started.is_none()));
        q.remove(1, now);
        q.schedule(now + Duration::from_secs(2));
        assert!(q.jobs[0].started.is_none());
        q.schedule(now + Duration::from_secs(3));
        assert_eq!(q.jobs[0].grant.cpu, 16);
        assert!(q.jobs[0].started.is_some());
        assert!(q.jobs[1].started.is_none());
    }
    #[test]
    fn boost_never_skips_memory_or_pause() {
        let mut q = queue();
        let now = Instant::now();
        q.policy.gpu = 0;
        q.policy.settle = 0;
        q.add(
            Spec {
                bench: true,
                gpu: true,
                memory: Some(18),
                ..job()
            },
            now,
        )
        .unwrap();
        q.schedule(now);
        assert_eq!(q.jobs[0].reason, "Above memory budget");
        q.policy.memory = 18;
        q.policy.paused = true;
        q.schedule(now);
        assert!(q.jobs[0].started.is_none());
        q.policy.paused = false;
        q.pressure = "warning";
        q.schedule(now);
        assert!(q.jobs[0].started.is_none());
        q.pressure = "normal";
        q.policy.boost = false;
        q.schedule(now);
        assert_eq!(q.jobs[0].reason, "GPU disabled");
        q.policy.boost = true;
        q.schedule(now);
        assert!(q.jobs[0].started.is_some());
    }
    #[test]
    fn atomic_capacity_and_age() {
        let mut q = queue();
        let now = Instant::now();
        q.add(
            Spec {
                gpu: true,
                priority: Priority::Background,
                ..job()
            },
            now,
        )
        .unwrap();
        q.add(
            Spec {
                gpu: true,
                priority: Priority::High,
                ..job()
            },
            now,
        )
        .unwrap();
        q.add(
            Spec {
                memory: Some(15),
                ..job()
            },
            now,
        )
        .unwrap();
        q.add(job(), now).unwrap();
        q.schedule(now);
        assert!(q.jobs[1].started.is_some() && q.jobs[3].started.is_some());
        assert!(q.jobs[0].started.is_none() && q.jobs[2].started.is_none());
        let later = now + Duration::from_secs(180);
        q.remove(2, later);
        q.add(
            Spec {
                gpu: true,
                priority: Priority::High,
                ..job()
            },
            later,
        )
        .unwrap();
        q.remove(4, later);
        q.remove(3, later);
        q.schedule(later);
        assert!(q.jobs[0].started.is_some());
        assert!(q.jobs[1].started.is_none());
    }
    #[test]
    fn cutoff_does_not_release_before_reap() {
        let mut q = queue();
        q.policy.jobs = 1;
        let now = Instant::now();
        q.add(
            Spec {
                timeout: Some(2),
                ..job()
            },
            now,
        )
        .unwrap();
        q.add(job(), now).unwrap();
        q.add(
            Spec {
                wait: Some(1),
                ..job()
            },
            now,
        )
        .unwrap();
        q.schedule(now);
        q.schedule(now + Duration::from_secs(3));
        assert_eq!(q.jobs[0].stop, Some(124));
        assert_eq!(q.jobs[2].stop, Some(75));
        assert!(q.jobs[1].started.is_none());
    }
}
