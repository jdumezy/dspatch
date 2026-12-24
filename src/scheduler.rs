use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Machine {
    pub cpu: u32,
    pub memory: u32, // GiB of unified memory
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

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    pub cpu: u32,
    pub memory: u32,
    pub gpu: bool,
    pub boost: bool,
    pub quiet: bool,
    pub timeout: u64,
}

pub const REGISTRATION: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Waiting,
    Reserved(Instant),
    Running(Instant),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub id: u64,
    pub spec: Spec,
    pub queued: Instant,
    pub phase: Phase,
    pub grant: Grant,
    pub stop: Option<i32>,
    nested: Option<Grant>,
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
    pub fn new(machine: Machine, policy: Policy, now: Instant) -> Self {
        Self {
            machine,
            policy,
            jobs: vec![],
            pressure: "normal",
            idle_since: now,
            next: 1,
        }
    }

    pub fn job(&mut self, id: u64) -> Result<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| j.id == id)
            .context("No such job")
    }

    pub fn cancel(&mut self, id: u64) -> Result<()> {
        self.job(id)?.stop.get_or_insert(125);
        Ok(())
    }

    pub fn inherit(&mut self, id: u64, spec: &Spec) -> Result<(Grant, bool, bool)> {
        let j = self.job(id)?;
        ensure!(
            matches!(j.phase, Phase::Running(_)) && j.stop.is_none(),
            "Parent lease is inactive"
        );
        ensure!(
            !spec.bench || j.spec.bench,
            "Use bench on the outer command"
        );
        ensure!(
            spec.timeout.is_none() && spec.wait.is_none(),
            "Set deadlines on the outer command"
        );
        let g = j.nested.get_or_insert(j.grant);
        let cpu = spec.cpu.unwrap_or(g.cpu);
        let memory = spec.memory.unwrap_or(g.memory);
        ensure!(
            (1..=g.cpu).contains(&cpu) && (1..=g.memory).contains(&memory) && (!spec.gpu || g.gpu),
            "Nested job exceeds its parent reservation"
        );
        g.cpu = cpu;
        g.memory = memory;
        j.spec.cpu = spec.cpu.or(j.spec.cpu);
        Ok((*g, j.spec.bench, j.spec.cpu.is_some()))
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
        self.next = id.checked_add(1).context("Job ID exhausted")?;
        self.jobs.push(Job {
            id,
            spec,
            queued: now,
            phase: Phase::Waiting,
            grant: Grant::default(),
            stop: None,
            nested: None,
            reason: "Queued",
        });
        Ok(id)
    }

    pub fn start(&mut self, id: u64, now: Instant) -> Result<()> {
        let job = self.job(id)?;
        ensure!(
            matches!(job.phase, Phase::Reserved(at) if now.duration_since(at)<REGISTRATION)
                && job.stop.is_none(),
            "Reservation expired or cancelled"
        );
        job.phase = Phase::Running(now);
        job.reason = "";
        Ok(())
    }

    pub fn remove(&mut self, id: u64, now: Instant) {
        let was_running = self
            .jobs
            .iter()
            .any(|j| j.id == id && j.phase != Phase::Waiting);
        self.jobs.retain(|j| j.id != id);
        if was_running && self.jobs.iter().all(|j| j.phase == Phase::Waiting) {
            self.idle_since = now;
        }
    }

    pub fn schedule(&mut self, now: Instant) {
        use std::cmp::Reverse;
        let mut available = self.policy.clone();
        let mut exclusive = false;
        let mut queue = Vec::new();
        for (i, j) in self.jobs.iter_mut().enumerate() {
            j.expire(now);
            if j.phase != Phase::Waiting {
                available.charge(j.grant);
                exclusive |= j.spec.bench;
            } else if j.stop.is_none() {
                let rank = match j.spec.priority {
                    Priority::High => 2,
                    Priority::Normal => 1,
                    Priority::Background => 0,
                };
                let age = now.duration_since(j.queued).as_secs() / 60;
                j.grant = self.policy.offer(&j.spec, self.machine);
                queue.push((!j.spec.bench, Reverse(rank + age), i));
            }
        }
        queue.sort_unstable();
        let p = &self.policy;
        let mut drain = false;
        let mut reserve = false;
        for &(_, _, i) in &queue {
            let j = &mut self.jobs[i];
            let g = j.grant;
            j.reason = if p.paused {
                "Queue paused"
            } else if p.pressure_guard && matches!(self.pressure, "warning" | "critical") {
                "Memory pressure"
            } else if g.memory > p.memory {
                "Above memory budget"
            } else if !g.boost && g.cpu > p.cpu {
                "Above CPU budget"
            } else if !g.boost && g.gpu && p.gpu == 0 {
                "GPU disabled"
            } else if exclusive {
                "Benchmark running"
            } else if drain && j.spec.bench {
                "Earlier benchmark"
            } else if drain {
                "Benchmark pending"
            } else if j.spec.bench {
                drain = true;
                if available.jobs < p.jobs {
                    "Draining active jobs"
                } else if now.duration_since(self.idle_since) < Duration::from_secs(p.settle.into())
                {
                    "Settling before benchmark"
                } else {
                    exclusive = true;
                    j.reserve(now)
                }
            } else if reserve {
                "Earlier reservation"
            } else if available.blocker(g).is_none() {
                available.charge(g);
                j.reserve(now)
            } else {
                reserve = now.duration_since(j.queued).as_secs() >= 60;
                ""
            };
        }
        // Backfill can change which resource blocks an earlier request.
        for (_, _, i) in queue {
            let j = &mut self.jobs[i];
            if j.reason.is_empty() {
                j.reason = available.blocker(j.grant).unwrap_or("Waiting for capacity");
            }
        }
    }
}

impl Job {
    fn reserve(&mut self, now: Instant) -> &'static str {
        self.phase = Phase::Reserved(now);
        "Starting"
    }

    fn expire(&mut self, now: Instant) {
        let (since, seconds, code) = match self.phase {
            Phase::Waiting => (self.queued, self.spec.wait.unwrap_or(3600), 75),
            Phase::Reserved(at) => (at, REGISTRATION.as_secs(), 75),
            Phase::Running(at) => (at, self.grant.timeout, 124),
        };
        if now.duration_since(since).as_secs() >= seconds {
            self.stop.get_or_insert(code);
        }
    }
}

impl Policy {
    fn offer(&self, s: &Spec, m: Machine) -> Grant {
        let boost = s.bench && self.boost;
        let limit = if boost { m.cpu } else { self.cpu };
        Grant {
            cpu: s.cpu.unwrap_or(if s.bench { limit } else { limit.min(4) }),
            memory: s.memory.unwrap_or(self.memory.min(2)),
            gpu: s.gpu,
            boost,
            quiet: !s.bench
                && (self.profile == Profile::Quiet || s.priority == Priority::Background),
            timeout: s.timeout.unwrap_or(self.timeout),
        }
    }

    fn charge(&mut self, g: Grant) {
        self.cpu = self.cpu.saturating_sub(g.cpu);
        self.memory = self.memory.saturating_sub(g.memory);
        self.gpu = self.gpu.saturating_sub(u32::from(g.gpu));
        self.jobs = self.jobs.saturating_sub(1);
    }

    fn blocker(&self, g: Grant) -> Option<&'static str> {
        if self.jobs == 0 {
            Some("Parallel job limit")
        } else if g.cpu > self.cpu {
            Some("Waiting for CPU")
        } else if g.memory > self.memory {
            Some("Waiting for memory")
        } else if g.gpu && self.gpu == 0 {
            Some("GPU busy")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
