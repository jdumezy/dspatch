use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

fn cli(home: &Path, action: &str, agent: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dspatch"));
    cmd.env_clear().env("HOME", home).args([action, agent]);
    cmd
}

#[test]
fn profiles_round_trip_without_duplicate_instructions() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    for (name, file) in [
        ("codex", ".codex/AGENTS.md"),
        ("claude", ".claude/CLAUDE.md"),
        ("gemini", ".gemini/GEMINI.md"),
        ("mistral", ".vibe/AGENTS.md"),
    ] {
        let path = root.join(file);
        let preview = cli(root, "install", name)
            .arg("--dry-run")
            .output()
            .unwrap();
        assert!(preview.status.success());
        assert!(!path.exists());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = "Existing settings.\nOne more line.";
        fs::write(&path, original).unwrap();
        for _ in 0..2 {
            assert!(
                cli(root, "install", name)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original));
        assert_eq!(text.matches("<!-- dspatch:begin -->").count(), 1);
        assert!(text.contains(&format!("bench --agent {name}")));
        assert!(text.contains(env!("CARGO_BIN_EXE_dspatch")));
        assert!(
            cli(root, "uninstall", name)
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }
}

#[test]
fn custom_codex_home_and_override_are_respected() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let path = root.join("AGENTS.override.md");
    fs::write(&path, "Personal rules.\n").unwrap();
    let install = || {
        cli(root, "install", "codex")
            .env("CODEX_HOME", root)
            .output()
            .unwrap()
    };
    assert!(install().status.success());
    assert!(!root.join("AGENTS.md").exists());
    let modified = fs::read_to_string(&path)
        .unwrap()
        .replace("lightweight", "quick");
    fs::write(&path, &modified).unwrap();
    assert!(!install().status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), modified);
}

#[test]
fn shared_google_profile_and_link_protection() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    assert!(
        cli(root, "install", "antigravity")
            .output()
            .unwrap()
            .status
            .success()
    );
    let path = root.join(".gemini/GEMINI.md");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("--agent gemini")
    );
    assert!(
        cli(root, "uninstall", "gemini")
            .output()
            .unwrap()
            .status
            .success()
    );
    let target = root.join("AGENTS.md");
    symlink(&path, &target).unwrap();
    assert!(
        !cli(root, "install", "mistral")
            .env("VIBE_HOME", root)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "");
}

#[test]
fn doctor_reports_missing_stale_and_modified_rules_without_touching_them() {
    let temp = tempfile::Builder::new()
        .prefix("dspatch-doctor")
        .tempdir_in("/tmp")
        .unwrap();
    let home = temp.path();
    let report = || {
        let result = cli(home, "doctor", "--json").output().unwrap();
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()
    };
    let initial = report();
    assert_eq!(initial["scheduler"], "stopped");
    assert!(!home.join(".dspatch").exists());
    assert!(
        initial["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["state"] == "missing")
    );
    assert!(!home.join(".codex").exists());
    assert!(
        cli(home, "install", "codex")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(report()["agents"][0]["state"], "installed");
    let file = home.join(".codex/AGENTS.md");
    let stale = fs::read_to_string(&file)
        .unwrap()
        .replace(env!("CARGO_BIN_EXE_dspatch"), "/old/cli");
    fs::write(&file, &stale).unwrap();
    assert_eq!(report()["agents"][0]["state"], "outdated");
    let edited = stale.replace("directly", "unwrapped");
    fs::write(&file, &edited).unwrap();
    assert_eq!(report()["agents"][0]["state"], "blocked");
    assert_eq!(fs::read_to_string(file).unwrap(), edited);
}
