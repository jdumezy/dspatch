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
