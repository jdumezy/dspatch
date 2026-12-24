use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use serde::Serialize;
use std::{
    env, fs,
    io::{ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Agent {
    Codex,
    #[value(alias = "claude-code")]
    Claude,
    #[value(
        alias = "antigravity",
        help = "Shared Gemini CLI and Antigravity instructions"
    )]
    Gemini,
    #[value(alias = "vibe")]
    Mistral,
}

#[derive(Args)]
pub struct Integration {
    #[arg(value_enum)]
    agent: Agent,
    #[arg(long, help = "Show the target and managed text without writing")]
    dry_run: bool,
}

impl Agent {
    fn target(self) -> Result<(&'static str, PathBuf)> {
        let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?);
        let config = |var: &str, fallback: &str| {
            env::var_os(var)
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(fallback))
        };
        let (tag, path) = match self {
            Self::Codex => {
                let root = config("CODEX_HOME", ".codex");
                let override_path = root.join("AGENTS.override.md");
                let path = if read(&override_path)?.is_some_and(|s| !s.trim().is_empty()) {
                    override_path
                } else {
                    root.join("AGENTS.md")
                };
                ("codex", path)
            }
            Self::Claude => (
                "claude",
                config("CLAUDE_CONFIG_DIR", ".claude").join("CLAUDE.md"),
            ),
            Self::Gemini => ("gemini", home.join(".gemini/GEMINI.md")),
            Self::Mistral => ("mistral", config("VIBE_HOME", ".vibe").join("AGENTS.md")),
        };
        ensure!(
            path.is_absolute(),
            "Expected an absolute configuration path"
        );
        Ok((tag, path))
    }
}

fn read(path: &Path) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "Expected a regular instruction file without links at {}",
                path.display()
            );
            Ok(Some(fs::read_to_string(path)?))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

const BEGIN: &str = "<!-- dspatch:begin -->";
const END: &str = "<!-- dspatch:end -->";

fn block(agent: &str, cli: &str) -> String {
    format!(
        "{BEGIN}\n\
        Use `{cli} run --agent {agent} -- <command>` for builds, test suites and other heavy local work.\n\
        Use `{cli} bench --agent {agent} -- <command>` for benchmarks and profiling.\n\
        Place resource flags such as `--cpu 4 --mem 8G --gpu --timeout 30m` before `--` as needed.\n\
        Allow time for the queue and report scheduling failures without retrying outside dspatch.\n\
        Run lightweight commands directly.\n{END}\n"
    )
}

struct Edit {
    path: PathBuf,
    original: Option<String>,
    updated: String,
    preview: String,
    installed: bool,
}

impl Agent {
    fn plan(self, install: bool) -> Result<Edit> {
        let (agent, path) = self.target()?;
        let original = read(&path)?;
        let text = original.as_deref().unwrap_or_default();
        let executable = env::current_exe()?;
        let name = executable
            .to_str()
            .context("Expected a UTF-8 executable path")?;
        ensure!(
            !name.contains(['\n', '\r', '`']),
            "Unsupported executable path"
        );
        let cli = format!("'{}'", name.replace('\'', "'\"'\"'"));
        let rules = block(agent, &cli);
        let mut updated = text.to_owned();
        let mut managed = rules.as_str();
        if text.contains(BEGIN) || text.contains(END) {
            ensure!(
                text.matches(BEGIN).count() == 1 && text.matches(END).count() == 1,
                "Ambiguous dspatch markers in {}",
                path.display()
            );
            let start = text.find(BEGIN).unwrap();
            let end = text.find(END).unwrap() + END.len();
            ensure!(start < end, "Misplaced dspatch markers");
            managed = &text[start..end];
            let previous = managed
                .lines()
                .nth(1)
                .and_then(|line| line.strip_prefix("Use `"))
                .and_then(|line| line.rsplit_once(" run --agent "))
                .map(|(cli, _)| cli)
                .context("Edited dspatch block")?;
            ensure!(
                managed == block(agent, previous).trim_end(),
                "Edited dspatch block in {}",
                path.display()
            );
            if install {
                updated.replace_range(start..end, rules.trim_end());
            } else {
                let from = if text[..start].ends_with("\n\n") {
                    start - 2
                } else {
                    start
                };
                let to = end + usize::from(text[end..].starts_with('\n'));
                updated.replace_range(from..to, "");
            }
        } else if install {
            if !text.is_empty() {
                updated.push_str("\n\n");
            }
            updated.push_str(&rules);
        }
        let preview = if install { rules.trim_end() } else { managed }.to_owned();
        let installed = text.contains(BEGIN);
        Ok(Edit {
            path,
            original,
            updated,
            preview,
            installed,
        })
    }
}

impl Integration {
    pub fn apply(self, install: bool) -> Result<i32> {
        let Edit {
            path,
            original,
            updated,
            preview,
            ..
        } = self.agent.plan(install)?;
        let text = original.as_deref().unwrap_or_default();
        println!("{}", path.display());
        if updated == text {
            println!("Already up to date.");
            return Ok(0);
        }
        if self.dry_run {
            println!("{preview}");
            return Ok(0);
        }
        let parent = path.parent().context("Missing configuration directory")?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(updated.as_bytes())?;
        if original.is_some() {
            temp.as_file()
                .set_permissions(fs::metadata(&path)?.permissions())?;
        }
        temp.as_file().sync_all()?;
        ensure!(
            read(&path)? == original,
            "Instructions changed during update"
        );
        if original.is_some() {
            temp.persist(&path)?;
        } else {
            temp.persist_noclobber(&path)?;
        }
        println!(
            "{} dspatch instructions.",
            if install { "Installed" } else { "Removed" }
        );
        Ok(0)
    }
}

pub fn detect() -> Option<String> {
    for (key, agent) in [
        ("CLAUDECODE", "claude"),
        ("GEMINI_CLI", "gemini"),
        ("CODEX_THREAD_ID", "codex"),
        ("CODEX_SESSION_ID", "codex"),
    ] {
        if env::var_os(key).is_some_and(|s| !s.is_empty() && s != "0" && s != "false") {
            return Some(agent.into());
        }
    }
    let mut pid = unsafe { libc::getppid() };
    for _ in 0..64 {
        if pid <= 1 {
            break;
        }
        let Some(info) = crate::groups::info(pid) else {
            break;
        };
        let name = info.pbi_comm.map(|c| c as u8);
        let agent = match name.split(|&c| c == 0).next()? {
            b"codex" | b"Codex" => "codex",
            b"claude" | b"Claude" => "claude",
            b"gemini" | b"agy" | b"antigravity" | b"Antigravity" => "gemini",
            b"vibe" | b"vibe-app-server" | b"Vibe" => "mistral",
            _ => {
                pid = info.pbi_ppid as i32;
                continue;
            }
        };
        return Some(agent.into());
    }
    None
}

#[derive(Serialize)]
struct Check {
    id: Agent,
    path: PathBuf,
    state: &'static str,
    error: Option<String>,
}

impl Agent {
    fn check(self) -> Check {
        match self.plan(true) {
            Ok(edit) => {
                let state = if !edit.installed {
                    "missing"
                } else if edit.original.as_ref() == Some(&edit.updated) {
                    "installed"
                } else {
                    "outdated"
                };
                Check {
                    id: self,
                    path: edit.path,
                    state,
                    error: None,
                }
            }
            Err(e) => Check {
                id: self,
                path: self.target().map(|(_, p)| p).unwrap_or_default(),
                state: "blocked",
                error: Some(format!("{e:#}")),
            },
        }
    }
}

pub fn doctor(json: bool) -> Result<i32> {
    use crate::service::{self, Request};
    let exe = env::current_exe()?.canonicalize()?;
    let link =
        PathBuf::from(env::var_os("HOME").context("Missing HOME")?).join(".local/bin/dspatch");
    let resolved = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("dspatch"))
        .find(|path| path.is_file());
    let on_path = resolved
        .as_ref()
        .and_then(|path| path.canonicalize().ok())
        .as_ref()
        == Some(&exe);
    let linked = link.canonicalize().is_ok_and(|p| p == exe);
    let bundled = exe.file_name().is_some_and(|n| n == "dspatch-cli")
        && exe.with_file_name("Dspatch").is_file();
    let result =
        service::connect(false).and_then(|mut s| service::request(&mut s, Request::Status));
    let scheduler = match result {
        Ok(v) if v["available"].is_object() => "ready".to_owned(),
        Ok(_) => "restart needed".to_owned(),
        Err(e)
            if e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused)
            }) =>
        {
            "stopped".to_owned()
        }
        Err(e) => format!("{e:#}"),
    };
    let agents: Vec<_> = Agent::value_variants().iter().map(|a| a.check()).collect();
    let healthy = linked
        && bundled
        && matches!(scheduler.as_str(), "ready" | "stopped")
        && agents
            .iter()
            .all(|a| matches!(a.state, "installed" | "missing"));
    if json {
        println!(
            "{}",
            serde_json::json!({"cli":exe, "linked":linked, "bundled":bundled, "on_path":on_path,
            "scheduler":scheduler, "agents":agents, "healthy":healthy})
        );
    } else {
        println!("CLI         {}", exe.display());
        println!(
            "App         {}",
            if bundled { "bundled" } else { "standalone CLI" }
        );
        println!(
            "Link        {} ({})",
            link.display(),
            if linked {
                "ok"
            } else {
                "missing or different CLI"
            }
        );
        if !on_path {
            println!("PATH        Check that ~/.local/bin comes first for dspatch");
        }
        println!("Scheduler   {scheduler}");
        for a in agents {
            let name = a.id.to_possible_value().unwrap();
            println!(
                "{:12}{:12}{}{}",
                name.get_name(),
                a.state,
                a.path.display(),
                a.error.map(|e| format!(" ({e})")).unwrap_or_default()
            );
        }
    }
    Ok(i32::from(!healthy))
}
