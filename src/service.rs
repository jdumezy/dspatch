use crate::groups::{self, Group};
use crate::scheduler::*;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status,
    Monitor,
    Update { patch: Patch },
    Cancel { id: u64 },
    Submit { spec: Spec },
    Tick { pid: Option<i32> },
    Launch { id: u64 },
    Done,
    Shutdown,
}

pub type Wire = BufReader<UnixStream>;

fn home(create: bool) -> Result<PathBuf> {
    let dir = if let Some(v) = env::var_os("DSPATCH_HOME") {
        PathBuf::from(v)
    } else {
        PathBuf::from(env::var_os("HOME").context("Missing HOME")?).join(".dspatch")
    };
    ensure!(dir.is_absolute(), "DSPATCH_HOME must be absolute");
    if create && !dir.exists() {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "{} must be a private directory (chmod 700)",
        dir.display()
    );
    Ok(dir)
}

fn wire(stream: UnixStream) -> Result<Wire> {
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(BufReader::new(stream))
}

fn read<T: serde::de::DeserializeOwned>(s: &mut Wire) -> Result<T> {
    use std::io::Read;
    let mut line = Vec::new();
    s.take(2_000_000).read_until(b'\n', &mut line)?;
    ensure!(
        line.last() == Some(&b'\n'),
        "Scheduler connection closed or frame too large"
    );
    Ok(serde_json::from_slice(&line)?)
}

fn write(s: &mut Wire, value: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    s.get_mut().write_all(&line)?;
    Ok(())
}

// A replacement scheduler waits for old wrappers to finish cleanup.
fn barrier() -> Result<fs::File> {
    Ok(fs::File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(home(false)?.join("groups.lock"))?)
}

pub fn hold_group() -> Result<fs::File> {
    let file = barrier()?;
    file.lock_shared()?;
    Ok(file)
}

pub fn connect(start: bool) -> Result<Wire> {
    let dir = home(start)?;
    let path = dir.join("service.sock");
    match UnixStream::connect(&path) {
        Ok(s) => return wire(s),
        Err(e)
            if start
                && matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) => {}
        Err(e) => return Err(e).context("Cannot connect to dspatch"),
    }
    let mut cmd = Command::new(env::current_exe()?);
    cmd.env_clear()
        .env("DSPATCH_HOME", dir)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir("/");
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..350 {
        thread::sleep(Duration::from_millis(20));
        if let Ok(s) = UnixStream::connect(&path) {
            return wire(s);
        }
    }
    bail!("Scheduler did not start. Run 'dspatch serve' for details")
}

pub fn request(s: &mut Wire, req: Request) -> Result<Value> {
    write(s, &req)?;
    let v: Value = read(s)?;
    if let Some(message) = v["error"].as_str() {
        bail!("{message}");
    }
    Ok(v)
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

pub fn finish(stream: &mut Wire) -> Option<i32> {
    let grace = Some(Duration::from_millis(200));
    let _ = stream.get_ref().set_read_timeout(grace);
    let _ = stream.get_ref().set_write_timeout(grace);
    let _ = write(stream, &Request::Done);
    read::<Value>(stream).ok()?["stop"]
        .as_i64()
        .map(|code| code as i32)
}

fn pressure() -> &'static str {
    let mut n = 0i32;
    let mut size = size_of_val(&n);
    unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut n as *mut i32).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        );
    }
    match n {
        1 => "normal",
        2 => "warning",
        4 => "critical",
        _ => "unknown",
    }
}

fn job_snapshot(j: &Job, now: Instant) -> Value {
    let (state, since) = match j.phase {
        Phase::Waiting => ("waiting", j.queued),
        Phase::Reserved(at) => ("reserved", at),
        Phase::Running(at) => ("running", at),
    };
    let waited = if j.phase == Phase::Waiting {
        now
    } else {
        since
    };
    json!({
        "id":j.id, "name":j.spec.name, "project":j.spec.project, "agent":j.spec.agent,
        "bench":j.spec.bench, "priority":j.spec.priority, "grant":j.grant, "reason":j.reason,
        "state": if j.stop.is_some() {"stopping"} else {state},
        "elapsed":now.duration_since(since).as_secs(),
        "waited":waited.duration_since(j.queued).as_secs(),
    })
}

fn snapshot(state: &State, now: Instant, monitor: bool) -> Value {
    let q = &state.queue;
    let jobs: Vec<_> = q
        .jobs
        .iter()
        .map(|j| {
            let mut row = job_snapshot(j, now);
            if monitor && let Some(group) = state.groups.get(&j.id) {
                row["pgid"] = json!(group.pid);
            }
            row
        })
        .collect();
    let mut result = json!({"machine":q.machine,"policy":q.policy,"available":q.available(),"pressure":q.pressure,"jobs":jobs,
        "version":env!("CARGO_PKG_VERSION")});
    if monitor {
        result["recent"] = json!(state.recent);
    }
    result
}

struct State {
    queue: Scheduler,
    groups: HashMap<u64, Group>,
    recent: VecDeque<Value>,
    dir: PathBuf,
}
type Shared = Arc<Mutex<State>>;

pub fn epoch_ms() -> u64 {
    std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_millis() as u64
}

fn access(shared: &Shared) -> std::sync::MutexGuard<'_, State> {
    let mut state = shared.lock().unwrap();
    state.queue.policy.expire(epoch_ms());
    state
}

struct Lease {
    id: u64,
    state: Shared,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = access(&self.state);
        if let Some(group) = state.groups.remove(&self.id) {
            let dir = state.dir.clone();
            drop(state);
            group.finish(&dir);
            state = access(&self.state);
        }
        let now = Instant::now();
        if let Ok(job) = state.queue.job(self.id)
            && matches!(job.phase, Phase::Running(_))
        {
            let mut row = job_snapshot(job, now);
            row["state"] = json!("ended");
            row["ended_ms"] = json!(epoch_ms());
            state.recent.push_front(row);
            state.recent.truncate(32);
        }
        state.queue.remove(self.id, now);
        state.queue.schedule(now);
    }
}

fn peer_pid(stream: &Wire) -> Result<i32> {
    use std::os::fd::AsRawFd;
    let mut peer = 0i32;
    let mut len = size_of_val(&peer) as libc::socklen_t;
    unsafe {
        if libc::getsockopt(
            stream.get_ref().as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut peer as *mut i32).cast(),
            &mut len,
        ) != 0
        {
            return Err(io::Error::last_os_error().into());
        }
    }
    ensure!(peer > 0, "Invalid peer");
    Ok(peer)
}

fn handle(stream: &mut Wire, shared: Shared) -> Result<()> {
    let req: Request = read(stream)?;
    let mut state = access(&shared);
    let now = Instant::now();
    if let Request::Submit { spec } = req {
        let peer = peer_pid(stream)?;
        state.queue.schedule(now);
        if let Some(id) = groups::parent(peer, &state.groups)? {
            let (grant, bench, limit) = state.queue.inherit(id, &spec)?;
            drop(state);
            return write(
                stream,
                &json!({"id":id,"inherited":true,"bench":bench,"limit":limit,"grant":grant}),
            );
        }
        let q = &mut state.queue;
        let dir = home(false)?;
        let id = q.add(spec, now)?;
        let tmp = dir.join("next-id.tmp");
        if let Err(e) =
            fs::write(&tmp, q.next.to_string()).and_then(|_| fs::rename(tmp, dir.join("next-id")))
        {
            q.remove(id, now);
            return Err(e.into());
        }
        drop(state);
        return serve_lease(stream, peer, Lease { id, state: shared });
    }
    if let Request::Launch { id } = req {
        let peer = peer_pid(stream)?;
        ensure!(
            state.groups.get(&id).is_some_and(|group| group.pid == peer),
            "Unregistered launcher"
        );
        state.queue.start(id, now)?;
        drop(state);
        return write(stream, &json!({"ok":true}));
    }
    let State {
        queue: q, groups, ..
    } = &mut *state;
    let monitor = matches!(req, Request::Monitor);
    match req {
        Request::Update { patch } => {
            let policy = q.policy.update(patch, q.machine, epoch_ms())?;
            let dir = home(false)?;
            let tmp = dir.join("policy.tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&policy)?)?;
            fs::rename(tmp, dir.join("policy.json"))?;
            q.policy = policy;
        }
        Request::Cancel { id } => {
            q.cancel(id)?;
            if let Some(group) = groups.get_mut(&id) {
                let j = q.job(id)?;
                if matches!(j.phase, Phase::Running(_)) && j.stop == Some(125) {
                    group.notify_cancel();
                }
                group.stop(now);
            }
        }
        Request::Shutdown => {
            ensure!(q.jobs.is_empty(), "Jobs still active or queued");
            write(stream, &json!({"ok":true}))?;
            let _ = fs::remove_file(home(false)?.join("service.sock"));
            std::process::exit(0);
        }
        Request::Status | Request::Monitor => (),
        _ => bail!("Invalid request"),
    }
    q.schedule(now);
    let response = snapshot(&state, now, monitor);
    drop(state);
    write(stream, &response)
}

fn serve_lease(stream: &mut Wire, peer: i32, lease: Lease) -> Result<()> {
    let id = lease.id;
    loop {
        let response = {
            let mut s = access(&lease.state);
            s.queue.schedule(Instant::now());
            let j = s.queue.job(id)?;
            json!({"id":id,"stop":j.stop,"reason":j.reason,
                "grant":(j.phase!=Phase::Waiting).then_some(j.grant)})
        };
        write(stream, &response)?;
        match read(stream)? {
            Request::Tick { pid: None } => (),
            Request::Tick { pid: Some(pid) } => {
                ensure!(
                    !response["grant"].is_null() && response["stop"].is_null(),
                    "No reservation"
                );
                let mut s = access(&lease.state);
                s.queue.schedule(Instant::now());
                if let Some(stop) = s.queue.job(id)?.stop {
                    drop(s);
                    return write(stream, &json!({"stop":stop}));
                }
                let group = Group::register(peer, pid, &s.dir, stream.get_ref())?;
                s.groups.insert(id, group);
                break;
            }
            _ => bail!("Expected registration"),
        }
    }
    write(stream, &json!({"ok":true}))?;
    stream.get_mut().set_read_timeout(None)?;
    ensure!(
        matches!(read(stream)?, Request::Done),
        "Expected completion"
    );
    let stop = {
        let mut s = access(&lease.state);
        s.queue.schedule(Instant::now());
        s.queue.job(id)?.stop
    };
    drop(lease);
    write(stream, &json!({"ok":true,"stop":stop}))
}

pub fn serve() -> Result<()> {
    let dir = home(true)?;
    let lock = fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("service.lock"))?;
    if let Err(e) = lock.try_lock() {
        if matches!(e, std::fs::TryLockError::WouldBlock) {
            return Ok(());
        }
        return Err(e.into());
    }
    let drain = barrier()?;
    drain.lock()?;
    let active = dir.join("active");
    groups::recover(&active)?;
    drop(drain);
    let machine = Machine::detect();
    let policy = match fs::read(dir.join("policy.json")) {
        Ok(bytes) => serde_json::from_slice::<Policy>(&bytes)?.update(
            Patch::default(),
            machine,
            epoch_ms(),
        )?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Policy::new(machine),
        Err(e) => return Err(e.into()),
    };
    let path = dir.join("service.sock");
    if path.exists() {
        use std::os::unix::fs::FileTypeExt;
        ensure!(
            path.symlink_metadata()?.file_type().is_socket(),
            "Unexpected file at service.sock"
        );
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let mut q = Scheduler::new(machine, policy, Instant::now());
    q.next = match fs::read_to_string(dir.join("next-id")) {
        Ok(value) => value.trim().parse()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => 1,
        Err(e) => return Err(e.into()),
    };
    q.pressure = pressure();
    let shared = Arc::new(Mutex::new(State {
        queue: q,
        groups: HashMap::new(),
        recent: VecDeque::new(),
        dir: active,
    }));
    let watcher = shared.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let p = pressure();
            let mut state = access(&watcher);
            let State {
                queue: q, groups, ..
            } = &mut *state;
            q.pressure = p;
            let now = Instant::now();
            q.schedule(now);
            // Suspended wrappers rely on the scheduler for termination.
            for job in &mut q.jobs {
                if let (Some(_), Some(group)) = (job.stop, groups.get_mut(&job.id)) {
                    group.stop(now);
                }
            }
        }
    });
    for conn in listener.incoming() {
        let Ok(conn) = conn else {
            continue;
        };
        let queue = shared.clone();
        thread::spawn(move || {
            if let Ok(mut s) = wire(conn)
                && let Err(e) = handle(&mut s, queue)
            {
                let _ = write(&mut s, &json!({"error":e.to_string()}));
            }
        });
    }
    Ok(())
}
