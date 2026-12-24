use serde_json::Value;
use std::{
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Client(tempfile::TempDir);
impl Client {
    fn new() -> Self {
        let c = Self(
            tempfile::Builder::new()
                .prefix("dspatch-test")
                .tempdir_in("/tmp")
                .unwrap(),
        );
        c.ok(&[
            "config",
            "--cpu",
            "2",
            "--jobs",
            "2",
            "--settle",
            "0",
            "--pressure-guard",
            "false",
        ]);
        c
    }
    fn cmd(&self, argv: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dspatch"));
        cmd.env("DSPATCH_HOME", self.0.path().join("private"))
            .env_remove("DSPATCH_JOB_ID")
            .args(argv)
            .current_dir(self.0.path());
        cmd
    }
    fn ok(&self, argv: &[&str]) -> Output {
        let out = self.cmd(argv).output().unwrap();
        assert!(out.status.success(), "{argv:?} {out:?}");
        out
    }
    fn spawn(&self, argv: &[&str]) -> Child {
        self.cmd(argv).stderr(Stdio::null()).spawn().unwrap()
    }
    fn status(&self) -> Value {
        serde_json::from_slice(&self.ok(&["status", "--json"]).stdout).unwrap()
    }
    fn until(&self, f: impl Fn(&Value) -> bool) {
        let start = Instant::now();
        loop {
            let v = self.status();
            if f(&v) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(6), "timeout: {v}");
            thread::sleep(Duration::from_millis(40));
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.cmd(&["shutdown"]).output();
    }
}

#[test]
fn shares_workers_preserves_exit_code_and_nested_lease() {
    let c = Client::new();
    let out = c.ok(&[
        "run",
        "--cpu",
        "1",
        "--",
        "sh",
        "-c",
        "echo $RAYON_NUM_THREADS:$CARGO_BUILD_JOBS:$DSPATCH_CPU",
    ]);
    assert_eq!(out.stdout, b"1:1:1\n");
    let out = c.ok(&[
        "run",
        env!("CARGO_BIN_EXE_dspatch"),
        "run",
        "sh",
        "-c",
        "echo $DSPATCH_CPU",
    ]);
    assert_eq!(out.stdout, b"2\n");
    assert_eq!(
        c.cmd(&["run", "sh", "-c", "exit 42"])
            .status()
            .unwrap()
            .code(),
        Some(42)
    );
    assert_eq!(
        c.cmd(&["run", "dspatch-missing-executable"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(127)
    );
}

#[test]
fn parallel_builds_then_exclusive_then_shared() {
    let c = Client::new();
    let mut a = c.spawn(&[
        "run",
        "--cpu",
        "1",
        "sh",
        "-c",
        "while [ ! -f go ]; do sleep .05; done",
    ]);
    let mut b = c.spawn(&[
        "run",
        "--cpu",
        "1",
        "sh",
        "-c",
        "while [ ! -f go ]; do sleep .05; done",
    ]);
    c.until(|v| v["jobs"][1]["state"] == "running");
    let mut bench = c.spawn(&[
        "bench",
        "sh",
        "-c",
        "echo bench >> log; sleep .4; echo done >> log",
    ]);
    c.until(|v| v["jobs"][2]["reason"] == "Draining active jobs");
    let mut last = c.spawn(&["run", "sh", "-c", "echo shared >> log"]);
    c.until(|v| v["jobs"][3]["state"] == "waiting");
    std::fs::write(c.0.path().join("go"), "").unwrap();
    for child in [&mut a, &mut b, &mut bench, &mut last] {
        assert!(child.wait().unwrap().success());
    }
    assert_eq!(
        std::fs::read_to_string(c.0.path().join("log")).unwrap(),
        "bench\ndone\nshared\n"
    );
}

#[test]
fn queue_timeout_run_timeout_and_pause_persistence() {
    let c = Client::new();
    c.ok(&["pause"]);
    c.ok(&["shutdown"]);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(c.status()["policy"]["paused"], true);
    assert_eq!(
        c.cmd(&["run", "--wait", "1s", "true"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(75)
    );
    c.ok(&["resume"]);
    assert_eq!(
        c.cmd(&["run", "-t", "1s", "sleep", "30"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(124)
    );
    c.until(|v| v["jobs"] == serde_json::json!([]));
}

#[test]
fn group_cleanup_on_disconnect_and_cancel() {
    let c = Client::new();
    for disconnect in [true, false] {
        let mut cli = c.spawn(&["run", "sh", "-c", "sleep 30 & echo $! > pid; wait"]);
        let file = c.0.path().join("pid");
        c.until(|_| file.exists());
        let pid = std::fs::read_to_string(&file)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        if disconnect {
            cli.kill().unwrap();
        } else {
            let id = c.status()["jobs"][0]["id"].to_string();
            c.ok(&["cancel", &id]);
        }
        let status = cli.wait().unwrap();
        if !disconnect {
            assert_eq!(status.code(), Some(125));
        }
        c.until(|v| v["jobs"] == serde_json::json!([]));
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        std::fs::remove_file(file).unwrap();
    }
}

#[test]
fn copied_environment_cannot_reuse_another_group() {
    let c = Client::new();
    let mut parent = c.spawn(&["run", "--agent", "codex", "--cpu", "2", "sleep", "10"]);
    c.until(|v| v["jobs"][0]["state"] == "running");
    assert_eq!(c.status()["jobs"][0]["agent"], "codex");
    let id = c.status()["jobs"][0]["id"].to_string();
    let mut forged = c
        .cmd(&["bench", "--wait", "1s", "touch", "bypassed"])
        .env("DSPATCH_JOB_ID", &id)
        .env("DSPATCH_MODE", "bench")
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    c.until(|v| v["jobs"][1]["state"] == "waiting");
    assert_eq!(forged.wait().unwrap().code(), Some(75));
    assert!(!c.0.path().join("bypassed").exists());
    c.ok(&["cancel", &id]);
    assert_eq!(parent.wait().unwrap().code(), Some(125));
}

#[test]
fn nested_runs_use_verified_limits() {
    let c = Client::new();
    let exe = env!("CARGO_BIN_EXE_dspatch");
    let out = c.ok(&[
        "run",
        "env",
        "-u",
        "DSPATCH_JOB_ID",
        exe,
        "run",
        "--cpu",
        "1",
        "sh",
        "-c",
        "echo $DSPATCH_JOB_ID:$CARGO_BUILD_JOBS",
    ]);
    assert_eq!(out.stdout, b"1:1\n");
    for args in [
        vec!["run", "env", "DSPATCH_MODE=bench", exe, "bench", "true"],
        vec!["run", exe, "run", "--timeout", "1s", "true"],
        vec![
            "run",
            "env",
            "DSPATCH_CPU=8",
            exe,
            "run",
            "--cpu",
            "4",
            "true",
        ],
    ] {
        assert_eq!(c.cmd(&args).output().unwrap().status.code(), Some(1));
    }
}

#[test]
fn restart_waits_for_previous_process_group_and_preserves_ids() {
    let c = Client::new();
    c.ok(&["shutdown"]);
    thread::sleep(Duration::from_millis(100));
    let mut daemon = c.spawn(&["serve"]);
    let socket = c.0.path().join("private/service.sock");
    let start = Instant::now();
    while !socket.exists() {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(10));
    }
    let mut old = c.spawn(&[
        "run",
        "sh",
        "-c",
        "trap '' TERM; echo $$ > leader; exec sleep 15",
    ]);
    c.until(|_| c.0.path().join("leader").exists());
    let first = c.status()["jobs"][0]["id"].to_string();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    let mut bench = c.spawn(&[
        "bench",
        "sh",
        "-c",
        "if kill -0 $(cat leader) 2>/dev/null; then exit 70; fi; touch admitted; sleep .4",
    ]);
    c.until(|_| c.0.path().join("admitted").exists());
    assert!(
        !c.cmd(&["cancel", &first])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!old.wait().unwrap().success());
    assert!(bench.wait().unwrap().success());
}

#[test]
fn deadline_wins_over_late_exit() {
    let c = Client::new();
    let out = c
        .cmd(&["run", "-t", "1s", "sleep", "1.01"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(124));
}

#[test]
fn suspended_wrapper_cannot_disable_timeout() {
    let c = Client::new();
    let mut wrapper = c.spawn(&[
        "run",
        "-t",
        "1s",
        "sh",
        "-c",
        "trap 'touch stopped; exit 0' TERM; touch ready; while true; do sleep .1; done",
    ]);
    c.until(|_| c.0.path().join("ready").exists());
    let pid = wrapper.id() as i32;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let start = Instant::now();
    let stopped = c.0.path().join("stopped");
    while !stopped.exists() && start.elapsed() < Duration::from_secs(4) {
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        libc::kill(pid, libc::SIGCONT);
    }
    assert!(stopped.exists());
    assert_eq!(wrapper.wait().unwrap().code(), Some(124));
}

impl Client {
    fn foreground() -> (Self, Child) {
        let c = Self::new();
        c.ok(&["shutdown"]);
        let socket = c.0.path().join("private/service.sock");
        wait_until(|| !socket.exists());
        let mut daemon = c.spawn(&["serve"]);
        wait_until(|| socket.exists() || daemon.try_wait().unwrap().is_some());
        assert!(socket.exists());
        (c, daemon)
    }
}

fn wait_until(mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "condition timed out"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

struct Suspended(i32);
impl Suspended {
    fn new(child: &Child) -> Self {
        let pid = child.id() as i32;
        assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
        Self(pid)
    }
}
impl Drop for Suspended {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.0, libc::SIGCONT);
        }
    }
}

#[test]
fn restart_after_losing_both_supervisors() {
    let (c, mut daemon) = Client::foreground();
    let mut wrapper = c.spawn(&["run", "sh", "-c", "echo $$ > leader; exec sleep 5"]);
    wait_until(|| c.0.path().join("leader").exists());
    let stopped = Suspended::new(&wrapper);
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    wrapper.kill().unwrap();
    drop(stopped);
    wrapper.wait().unwrap();
    c.ok(&["bench", "sh", "-c", "! kill -0 $(cat leader) 2>/dev/null"]);
}

#[test]
fn reservation_does_not_consume_runtime() {
    let c = Client::new();
    c.ok(&["pause"]);
    let mut wrapper = c.spawn(&["run", "-t", "1s", "touch", "started"]);
    c.until(|v| v["jobs"][0]["state"] == "waiting");
    let stopped = Suspended::new(&wrapper);
    c.ok(&["resume"]);
    thread::sleep(Duration::from_millis(1350));
    let state = c.status();
    drop(stopped);
    let status = wrapper.wait().unwrap();
    assert!(status.success(), "{status} {state}");
    assert_eq!(state["jobs"][0]["state"], "reserved");
    assert!(c.0.path().join("started").exists());
}

#[test]
fn daemon_stall_does_not_extend_runtime() {
    let (c, mut daemon) = Client::foreground();
    let mut wrapper = c.spawn(&[
        "run",
        "-t",
        "1s",
        "sh",
        "-c",
        "touch ready; sleep 1.45; touch late",
    ]);
    wait_until(|| c.0.path().join("ready").exists());
    let stopped = Suspended::new(&daemon);
    thread::sleep(Duration::from_millis(1750));
    let before_resume = wrapper.try_wait().unwrap();
    drop(stopped);
    assert_eq!(wrapper.wait().unwrap().code(), Some(124));
    c.until(|v| v["jobs"] == serde_json::json!([]));
    c.ok(&["shutdown"]);
    daemon.wait().unwrap();
    assert!(!c.0.path().join("late").exists());
    assert!(before_resume.is_some());
}

#[test]
fn nested_limits_only_decrease() {
    let c = Client::new();
    let exe = env!("CARGO_BIN_EXE_dspatch");
    let out = c.ok(&[
        "run",
        "--cpu",
        "2",
        "--mem",
        "2",
        exe,
        "run",
        "--cpu",
        "1",
        "--mem",
        "1",
        exe,
        "run",
        "sh",
        "-c",
        "echo $DSPATCH_CPU:$DSPATCH_MEMORY_GIB:$CARGO_BUILD_JOBS",
    ]);
    assert_eq!(out.stdout, b"1:1:1\n");
    assert!(
        !c.cmd(&[
            "run", exe, "run", "--cpu", "1", exe, "run", "--cpu", "2", "true"
        ])
        .output()
        .unwrap()
        .status
        .success()
    );
}

#[test]
fn concurrent_nested_submissions_cannot_duplicate_a_grant() {
    let c = Client::new();
    let exe = env!("CARGO_BIN_EXE_dspatch");
    c.ok(&[
        "run",
        "--cpu",
        "1",
        "sh",
        "-c",
        r#""$1" run -- touch a & "$1" run -- touch b & wait"#,
        "test",
        exe,
    ]);
    assert!(!c.0.path().join("a").exists() && !c.0.path().join("b").exists());
}

#[test]
fn nested_session_cannot_queue_behind_its_parent() {
    let c = Client::new();
    let exe = env!("CARGO_BIN_EXE_dspatch");
    let script = r#"
import os, subprocess, sys
os.environ.pop("DSPATCH_JOB_ID", None)
cmd = [sys.argv[1], "run", "--wait", "2s", "true"]
sys.exit(subprocess.call(cmd, start_new_session=True))
"#;
    let out = c
        .cmd(&["run", "--cpu", "2", "/usr/bin/python3", "-c", script, exe])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("nested"));
}

#[test]
fn timely_exit_survives_late_completion_receipt() {
    let (c, mut daemon) = Client::foreground();
    let mut wrapper = c.spawn(&[
        "run",
        "-t",
        "1s",
        "sh",
        "-c",
        "touch ready; sleep .25; exit 42",
    ]);
    wait_until(|| c.0.path().join("ready").exists());
    let stopped = Suspended::new(&daemon);
    thread::sleep(Duration::from_millis(1350));
    let before_resume = wrapper.try_wait().unwrap();
    drop(stopped);
    assert_eq!(wrapper.wait().unwrap().code(), Some(42));
    c.until(|v| v["jobs"] == serde_json::json!([]));
    c.ok(&["shutdown"]);
    daemon.wait().unwrap();
    assert!(before_resume.is_some());
}

#[test]
fn cancellation_precedes_a_later_runtime_timeout() {
    let c = Client::new();
    let mut child = c.spawn(&[
        "run",
        "-t",
        "1s",
        "sh",
        "-c",
        "trap '' TERM; touch ready; exec sleep 8",
    ]);
    wait_until(|| c.0.path().join("ready").exists());
    c.ok(&["cancel", "1"]);
    assert_eq!(child.wait().unwrap().code(), Some(125));
}

fn exit_with_lingering_helper(action: &str, expected: i32) {
    let c = Client::new();
    let script = format!(
        "(trap '' TERM; touch ready; exec sleep 8) &
         while [ ! -f ready ]; do sleep .02; done
         {action}"
    );
    let mut child = c.spawn(&["run", "-t", "1s", "sh", "-c", &script]);
    assert_eq!(child.wait().unwrap().code(), Some(expected));
    c.until(|v| v["jobs"] == serde_json::json!([]));
}

#[test]
fn cleanup_preserves_normal_exit() {
    exit_with_lingering_helper("exit 42", 42);
}

#[test]
fn cleanup_preserves_signal_exit() {
    exit_with_lingering_helper("kill -TERM $$", 128 + libc::SIGTERM);
}

#[test]
fn suspended_wrapper_retains_cancel_status_after_release() {
    let c = Client::new();
    let mut child = c.spawn(&["run", "sh", "-c", "touch live; exec sleep 15"]);
    wait_until(|| c.0.path().join("live").exists());
    let stopped = Suspended::new(&child);
    c.ok(&["cancel", "1"]);
    c.until(|v| v["jobs"] == serde_json::json!([]));
    drop(stopped);
    assert_eq!(child.wait().unwrap().code(), Some(125));
}

#[test]
fn timed_profile_survives_restart_and_releases_waiters() {
    let c = Client::new();
    c.ok(&["config", "--gpu", "1", "--mem", "5G"]);
    c.ok(&["config", "--profile", "quiet", "--for", "2s"]);
    c.ok(&["shutdown"]);
    wait_until(|| !c.0.path().join("private/service.sock").exists());
    let mut job = c.spawn(&["run", "--gpu", "--mem", "3G", "true"]);
    c.until(|v| v["jobs"][0]["reason"] == "GPU disabled");
    c.until(|v| v["policy"]["temporary"].is_null());
    assert!(job.wait().unwrap().success());
    let policy = &c.status()["policy"];
    assert_eq!(policy["memory"], 5);
    assert_eq!(policy["profile"], "custom");
    c.ok(&["config", "--profile", "quiet", "--for", "30m"]);
    c.ok(&["config", "--restore"]);
    assert_eq!(c.status()["policy"], *policy);
}

#[test]
fn reservations_reduce_free_capacity_and_detect_project() {
    let c = Client::new();
    c.ok(&["config", "--mem", "8G", "--gpu", "1"]);
    let root = c.0.path().join("example");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let mut job = c
        .cmd(&[
            "run", "--cpu", "1", "--mem", "3G", "--gpu", "--agent", "chosen", "sleep", "10",
        ])
        .current_dir(root.join("src"))
        .env("CLAUDECODE", "1")
        .spawn()
        .unwrap();
    c.until(|v| v["jobs"][0]["state"] == "running");
    let v = c.status();
    assert_eq!(v["jobs"][0]["project"], "example");
    assert_eq!(v["jobs"][0]["agent"], "chosen");
    assert_eq!(v["available"]["cpu"], 1);
    assert_eq!(v["available"]["memory"], 5);
    assert_eq!(v["available"]["gpu"], 0);
    assert_eq!(v["available"]["jobs"], 1);
    c.ok(&["config", "--mem", "2G"]);
    assert_eq!(c.status()["available"]["memory"], 0);
    c.ok(&["cancel", "1"]);
    assert_eq!(job.wait().unwrap().code(), Some(125));
    c.until(|v| v["available"]["memory"] == 2);
}

#[test]
fn session_labels_precede_process_ancestry() {
    let c = Client::new();
    let exe = env!("CARGO_BIN_EXE_dspatch");
    for (key, label) in [
        ("CLAUDECODE", "claude"),
        ("GEMINI_CLI", "gemini"),
        ("CODEX_THREAD_ID", "codex"),
    ] {
        let out = c
            .cmd(&["run", exe, "status", "--json"])
            .env_remove("CLAUDECODE")
            .env_remove("GEMINI_CLI")
            .env(key, "1")
            .output()
            .unwrap();
        assert!(out.status.success());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["jobs"][0]["agent"], label);
    }
}

#[test]
fn monitor_limits_history_and_only_shows_live_process_groups() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let c = Client::new();
    let monitor = || {
        let mut socket = UnixStream::connect(c.0.path().join("private/service.sock")).unwrap();
        socket.write_all(b"{\"op\":\"monitor\"}\n").unwrap();
        let mut reply = String::new();
        BufReader::new(socket).read_line(&mut reply).unwrap();
        serde_json::from_str::<Value>(&reply).unwrap()
    };
    let mut job = c.spawn(&[
        "run",
        "--agent",
        "codex",
        "sh",
        "-c",
        "echo $$ > leader; exec sleep 15",
    ]);
    wait_until(|| c.0.path().join("leader").exists());
    let pid = std::fs::read_to_string(c.0.path().join("leader")).unwrap();
    let live = monitor();
    assert_eq!(live["jobs"][0]["pgid"], pid.trim().parse::<i32>().unwrap());
    assert!(live["recent"].as_array().unwrap().is_empty());
    assert!(c.status()["jobs"][0].get("pgid").is_none());
    c.ok(&["cancel", "1"]);
    assert_eq!(job.wait().unwrap().code(), Some(125));
    let recent = monitor();
    assert_eq!(recent["recent"][0]["agent"], "codex");
    assert!(recent["recent"][0].get("pgid").is_none());
    for _ in 0..33 {
        c.ok(&["run", "true"]);
    }
    let history = monitor();
    let entries = history["recent"].as_array().unwrap();
    assert_eq!(entries.len(), 32);
    assert_eq!(entries[0]["id"], 34);
    assert_eq!(entries[31]["id"], 3);
    assert!(c.status().get("recent").is_none());
}
