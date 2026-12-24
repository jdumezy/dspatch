use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, ValueEnum)]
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

impl Integration {
    pub fn apply(self, install: bool) -> Result<i32> {
        let (agent, path) = self.agent.target()?;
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
        println!("{}", path.display());
        if updated == text {
            println!("Already up to date.");
            return Ok(0);
        }
        if self.dry_run {
            println!("{}", if install { rules.trim_end() } else { managed });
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
