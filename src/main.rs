mod agents;
mod groups;
mod runner;
mod scheduler;
mod service;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use scheduler::*;
use service::Request;
use std::{env, ffi::OsString, path::Path};

fn duration(s: &str) -> Result<u64, String> {
    let (n, factor) = match s.as_bytes().last() {
        Some(b's') => (&s[..s.len() - 1], 1),
        Some(b'm') => (&s[..s.len() - 1], 60),
        Some(b'h') => (&s[..s.len() - 1], 3600),
        Some(b'd') => (&s[..s.len() - 1], 86400),
        _ => (s, 1),
    };
    n.parse::<u64>()
        .ok()
        .and_then(|v| v.checked_mul(factor))
        .filter(|v| (1..=604800).contains(v))
        .ok_or_else(|| "Use 1s to 7d, for example 15m".to_owned())
}
fn memory(s: &str) -> Result<u32, String> {
    let lower = s.to_ascii_lowercase();
    ["gib", "gb", "g"]
        .into_iter()
        .find_map(|suffix| lower.strip_suffix(suffix))
        .unwrap_or(&lower)
        .parse()
        .map_err(|_| "Use a whole number of GiB, for example 4G".to_owned())
}

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Action>,
}
#[derive(Subcommand)]
enum Action {
    /// Add scheduling instructions to an agent profile
    Install(agents::Integration),
    /// Remove managed scheduling instructions
    Uninstall(agents::Integration),
    /// Check the installed CLI, scheduler and agent instructions
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Share capacity with other jobs
    Run(Run),
    /// Drain shared work and run exclusively
    Bench(Run),
    /// Inspect live reservations and the queue
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Change resource limits or apply a temporary profile
    Config(Patch),
    /// Stop admitting new work
    Pause,
    /// Reopen the queue
    Resume,
    /// Stop a running or queued job
    Cancel { id: u64 },
    /// Run the scheduler in the foreground
    Serve,
    /// Shut down an idle scheduler
    Shutdown,
    #[command(name = "__exec", hide = true)]
    Exec {
        fd: i32,
        #[arg(required = true, trailing_var_arg = true)]
        argv: Vec<OsString>,
    },
}
#[derive(Args)]
struct Run {
    #[arg(
        long,
        help = "Worker count (default up to four, or all for benchmarks)"
    )]
    cpu: Option<u32>,
    #[arg(long="mem",alias="memory",value_parser=memory,value_name="GiB")]
    memory: Option<u32>,
    #[arg(long, help = "Reserve one GPU slot")]
    gpu: bool,
    #[arg(long, value_enum, default_value = "normal")]
    priority: Priority,
    #[arg(long, short='t',value_parser=duration,help="Runtime cutoff, for example 15m")]
    timeout: Option<u64>,
    #[arg(long, value_parser=duration,help="Queue deadline, default 1h")]
    wait: Option<u64>,
    #[arg(long, help = "Display label instead of the executable name")]
    name: Option<String>,
    #[arg(long, help = "Agent label shown in the queue")]
    agent: Option<String>,
    #[arg(trailing_var_arg = true, required = true)]
    argv: Vec<OsString>,
}

impl Run {
    fn start(self, bench: bool) -> Result<i32> {
        let name = self.name.unwrap_or_else(|| {
            Path::new(&self.argv[0])
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let dir = env::current_dir()?;
        let project = dir
            .ancestors()
            .find(|p| p.join(".git").exists())
            .unwrap_or(&dir)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        runner::run(
            Spec {
                name,
                project,
                agent: self.agent.or_else(agents::detect),
                bench,
                cpu: self.cpu,
                memory: self.memory,
                gpu: self.gpu,
                priority: self.priority,
                timeout: self.timeout,
                wait: self.wait,
            },
            self.argv,
        )
    }
}

fn main_result() -> Result<i32> {
    let mut json = false;
    let req = match Cli::parse()
        .command
        .unwrap_or(Action::Status { json: false })
    {
        Action::Doctor { json } => return agents::doctor(json),
        Action::Install(opts) => return opts.apply(true),
        Action::Uninstall(opts) => return opts.apply(false),
        Action::Serve => {
            service::serve()?;
            return Ok(0);
        }
        Action::Exec { fd, argv } => return runner::gate(fd, argv),
        Action::Run(run) => return run.start(false),
        Action::Bench(run) => return run.start(true),
        Action::Shutdown => Request::Shutdown,
        Action::Pause => Request::Update {
            patch: Patch {
                paused: Some(true),
                ..Default::default()
            },
        },
        Action::Resume => Request::Update {
            patch: Patch {
                paused: Some(false),
                ..Default::default()
            },
        },
        Action::Config(patch) => Request::Update { patch },
        Action::Status { json: output } => {
            json = output;
            Request::Status
        }
        Action::Cancel { id } => Request::Cancel { id },
    };
    let mut s = service::connect(!matches!(req, Request::Shutdown))?;
    let v = service::request(&mut s, req)?;
    if json {
        println!("{v}");
        return Ok(0);
    }
    if v["ok"] == true {
        return Ok(0);
    }
    let p = &v["policy"];
    println!(
        "dspatch  {}  ·  {}  ·  {} CPU  ·  {} GiB  ·  {} GPU  ·  {} jobs  ·  pressure {}",
        if p["paused"] == true {
            "paused"
        } else {
            "active"
        },
        p["profile"].as_str().unwrap_or_default(),
        p["cpu"],
        p["memory"],
        p["gpu"],
        p["jobs"],
        v["pressure"].as_str().unwrap_or_default()
    );
    if let Some(until) = p["temporary"]["until_ms"].as_u64() {
        let remaining = until.saturating_sub(service::epoch_ms()).div_ceil(1000);
        println!(
            "Restoring {} in {remaining}s",
            p["temporary"]["restore"]["profile"]
                .as_str()
                .unwrap_or_default()
        );
    }
    for j in v["jobs"].as_array().into_iter().flatten() {
        let g = &j["grant"];
        let label = j["agent"]
            .as_str()
            .map(|name| format!("[{name}] "))
            .unwrap_or_default();
        println!(
            "#{}  {:8}  {}  {} CPU  {} GiB  {}s  {label}{} / {}  {}",
            j["id"],
            j["state"].as_str().unwrap_or_default(),
            if j["bench"] == true { "bench" } else { "share" },
            g["cpu"],
            g["memory"],
            j["elapsed"],
            j["project"].as_str().unwrap_or_default(),
            j["name"].as_str().unwrap_or_default(),
            j["reason"].as_str().unwrap_or_default()
        );
    }
    Ok(0)
}

fn main() {
    std::process::exit(match main_result() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dspatch: {e:#}");
            1
        }
    });
}
