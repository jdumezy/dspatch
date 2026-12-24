use super::Machine;
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Quiet,
    Balanced,
    Performance,
    Max,
    Custom,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Limits {
    pub profile: Profile,
    pub cpu: u32,
    pub memory: u32,
    pub gpu: u32,
    pub jobs: u32,
}

impl Limits {
    fn preset(profile: Profile, m: Machine) -> Self {
        let (cpu, memory, jobs, gpu) = match profile {
            Profile::Quiet => (m.cpu / 4, m.memory / 4, 1, 0),
            Profile::Balanced => (m.cpu / 2, m.memory / 2, 3, 1),
            Profile::Performance => (m.cpu.saturating_sub(2), m.memory * 3 / 4, 6, 1),
            Profile::Max => (m.cpu, m.memory.saturating_sub(2), m.cpu, 2),
            Profile::Custom => unreachable!("Custom uses saved limits"),
        };
        Self {
            profile,
            cpu: cpu.max(1),
            memory: (memory / 4 * 4).max(4).min(m.memory),
            jobs: jobs.min(m.cpu),
            gpu,
        }
    }

    fn validate(&self, m: Machine) -> Result<()> {
        ensure!(
            (1..=m.cpu).contains(&self.cpu),
            "CPU workers must be between 1 and {}",
            m.cpu
        );
        ensure!(
            (1..=m.memory).contains(&self.memory),
            "Memory must be between 1 and {} GiB",
            m.memory
        );
        ensure!(
            (1..=m.cpu).contains(&self.jobs),
            "Parallel jobs must be between 1 and {}",
            m.cpu
        );
        ensure!(self.gpu <= 8, "GPU jobs must be between 0 and 8");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Timer {
    until_ms: u64,
    restore: Limits,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Policy {
    #[serde(flatten)]
    pub limits: Limits,
    custom: Option<Limits>,
    temporary: Option<Timer>,
    pub boost: bool,
    pub paused: bool,
    pub settle: u32,
    pub timeout: u64,
    pub pressure_guard: bool,
}

impl Policy {
    pub fn new(machine: Machine) -> Self {
        Self {
            limits: Limits::preset(Profile::Balanced, machine),
            custom: None,
            temporary: None,
            boost: true,
            paused: false,
            settle: 3,
            timeout: 1800,
            pressure_guard: true,
        }
    }

    pub fn expire(&mut self, now_ms: u64) {
        if let Some(timer) = self.temporary
            && now_ms >= timer.until_ms
        {
            self.limits = timer.restore;
            self.temporary = None;
        }
    }

    pub fn update(&self, patch: Patch, m: Machine, now_ms: u64) -> Result<Self> {
        let mut p = self.clone();
        p.expire(now_ms);
        let manual = patch.cpu.is_some()
            || patch.memory.is_some()
            || patch.jobs.is_some()
            || patch.gpu.is_some();
        if patch.restore {
            ensure!(
                !manual && patch.profile.is_none() && patch.duration.is_none(),
                "Restore cannot change limits"
            );
            p.limits = p.temporary.take().context("No temporary profile")?.restore;
        } else if let Some(seconds) = patch.duration {
            ensure!(
                patch.profile.is_some() && !manual && (1..=604800).contains(&seconds),
                "Choose a profile for 1s to 7d without manual limits"
            );
            p.temporary = Some(Timer {
                until_ms: now_ms + seconds * 1000,
                restore: p.temporary.map_or(p.limits, |t| t.restore),
            });
        } else if patch.profile.is_some() || manual {
            p.temporary = None;
        }
        if let Some(profile) = patch.profile {
            p.limits = match profile {
                Profile::Custom => p.custom.context("No custom limits saved")?,
                _ => Limits::preset(profile, m),
            };
        }
        if manual {
            let l = &mut p.limits;
            l.profile = Profile::Custom;
            l.cpu = patch.cpu.unwrap_or(l.cpu);
            l.memory = patch.memory.unwrap_or(l.memory);
            l.jobs = patch.jobs.unwrap_or(l.jobs);
            l.gpu = patch.gpu.unwrap_or(l.gpu);
        }
        if p.limits.profile == Profile::Custom {
            p.custom = Some(p.limits);
        }
        p.boost = patch.boost.unwrap_or(p.boost);
        p.settle = patch.settle.unwrap_or(p.settle);
        p.timeout = patch.timeout.unwrap_or(p.timeout);
        p.pressure_guard = patch.pressure_guard.unwrap_or(p.pressure_guard);
        p.paused = patch.paused.unwrap_or(p.paused);
        p.limits.validate(m)?;
        if let Some(t) = p.temporary {
            t.restore.validate(m)?;
        }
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
    #[arg(long="for", requires="profile", value_parser=crate::duration, help="Apply a profile temporarily, for example 30m")]
    pub duration: Option<u64>,
    #[arg(long, help = "End the temporary profile early")]
    #[serde(default)]
    pub restore: bool,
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
