use crate::scheduler::*;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    Update { patch: Patch },
    Cancel { id: u64 },
    Submit { spec: Spec },
    Tick { pid: Option<i32> },
    Done,
    Shutdown,
}

pub type Wire = BufReader<UnixStream>;

fn home() -> Result<PathBuf> {
    let dir = if let Some(v) = env::var_os("DSPATCH_HOME") {
        PathBuf::from(v)
    } else {
        PathBuf::from(env::var_os("HOME").context("Missing HOME")?).join(".dspatch")
    };
    ensure!(dir.is_absolute(), "DSPATCH_HOME must be absolute");
    if !dir.exists() {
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
        .open(home()?.join("groups.lock"))?)
}

pub fn hold_group() -> Result<fs::File> {
    let file = barrier()?;
    file.lock_shared()?;
    Ok(file)
}

pub fn connect(start: bool) -> Result<Wire> {
    let path = home()?.join("service.sock");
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
        .env("DSPATCH_HOME", home()?)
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

fn snapshot(q: &Scheduler, now: Instant) -> Value {
    let jobs: Vec<_> = q.jobs.iter().map(|j| json!({
        "id":j.id, "name":j.spec.name, "project":j.spec.project, "agent":j.spec.agent, "bench":j.spec.bench,
        "priority":j.spec.priority, "grant":j.grant, "reason":j.reason,
        "state": if j.stop.is_some() {"stopping"} else if j.started.is_some() {"running"} else {"waiting"},
        "elapsed":now.duration_since(j.started.unwrap_or(j.queued)).as_secs(),
        "waited":j.started.unwrap_or(now).duration_since(j.queued).as_secs(),
    })).collect();
    json!({"machine":q.machine,"policy":q.policy,"pressure":q.pressure,"jobs":jobs,
        "version":env!("CARGO_PKG_VERSION")})
}

type Shared = Arc<Mutex<Scheduler>>;

// Disconnect cleanup retains the reservation until the group exits.
struct Lease {
    id: u64,
    queue: Shared,
    pid: Option<i32>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            crate::runner::cleanup(pid);
        }
        let mut q = self.queue.lock().unwrap();
        let now = Instant::now();
        q.remove(self.id, now);
        q.schedule(now);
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

fn owns_group(peer: i32, pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    unsafe {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) != size
        {
            return false;
        }
        let info = info.assume_init();
        info.pbi_ppid == peer as u32 && info.pbi_pgid == pid as u32
    }
}

fn handle(stream: &mut Wire, shared: Shared) -> Result<()> {
    let req: Request = read(stream)?;
    let mut q = shared.lock().unwrap();
    let now = Instant::now();
    if let Request::Submit { spec } = req {
        let peer = peer_pid(stream)?;
        let group = unsafe { libc::getpgid(peer) };
        ensure!(group > 0, "Submitting process is gone");
        q.schedule(now);
        if let Some(parent) = q.jobs.iter().find(|j| j.group == Some(group)) {
            ensure!(parent.stop.is_none(), "Parent lease is ending");
            ensure!(
                !spec.bench || parent.spec.bench,
                "Use bench on the outer command"
            );
            ensure!(
                spec.timeout.is_none() && spec.wait.is_none(),
                "Set deadlines on the outer command"
            );
            let mut grant = parent.grant;
            ensure!(
                spec.cpu.is_none_or(|n| (1..=grant.cpu).contains(&n))
                    && spec.memory.is_none_or(|n| (1..=grant.memory).contains(&n))
                    && (!spec.gpu || grant.gpu),
                "Nested job exceeds its parent reservation"
            );
            grant.cpu = spec.cpu.unwrap_or(grant.cpu);
            grant.memory = spec.memory.unwrap_or(grant.memory);
            let reply = json!({"id":parent.id, "inherited":true, "bench":parent.spec.bench,
                "limit":spec.cpu.is_some() || parent.spec.cpu.is_some(), "grant":grant});
            drop(q);
            return write(stream, &reply);
        }
        let dir = home()?;
        let id = q.add(spec, now)?;
        let tmp = dir.join("next-id.tmp");
        if let Err(e) =
            fs::write(&tmp, q.next.to_string()).and_then(|_| fs::rename(tmp, dir.join("next-id")))
        {
            q.remove(id, now);
            return Err(e.into());
        }
        drop(q);
        let mut lease = Lease {
            id,
            pid: None,
            queue: shared,
        };
        loop {
            let response = {
                let mut q = lease.queue.lock().unwrap();
                q.schedule(Instant::now());
                let job = q.jobs.iter().find(|j| j.id == id).unwrap();
                json!({"id":id, "stop":job.stop, "reason":job.reason,
                    "grant":job.started.map(|_| job.grant)})
            };
            write(stream, &response)?;
            match read(stream)? {
                Request::Tick { pid } => {
                    if let Some(pid) = pid {
                        ensure!(
                            !response["grant"].is_null()
                                && lease.pid.is_none()
                                && owns_group(peer, pid),
                            "Invalid process group"
                        );
                        lease.pid = Some(pid);
                        let mut q = lease.queue.lock().unwrap();
                        q.jobs.iter_mut().find(|j| j.id == id).unwrap().group = Some(pid);
                    }
                }
                Request::Done => {
                    let stop = {
                        let mut q = lease.queue.lock().unwrap();
                        q.schedule(Instant::now());
                        let job = q.jobs.iter_mut().find(|j| j.id == id).unwrap();
                        job.group = None;
                        job.stop
                    };
                    lease.pid = None;
                    drop(lease);
                    return write(stream, &json!({"ok":true,"stop":stop}));
                }
                _ => bail!("Expected lease heartbeat"),
            }
        }
    }
    match req {
        Request::Update { patch } => {
            let policy = q.policy.update(patch, q.machine)?;
            let dir = home()?;
            let tmp = dir.join("policy.tmp");
            fs::write(&tmp, serde_json::to_vec_pretty(&policy)?)?;
            fs::rename(tmp, dir.join("policy.json"))?;
            q.policy = policy;
        }
        Request::Cancel { id } => {
            let j = q
                .jobs
                .iter_mut()
                .find(|j| j.id == id)
                .context("No such job")?;
            j.stop.get_or_insert(125);
        }
        Request::Shutdown => {
            ensure!(q.jobs.is_empty(), "Jobs still active or queued");
            write(stream, &json!({"ok":true}))?;
            let _ = fs::remove_file(home()?.join("service.sock"));
            std::process::exit(0);
        }
        Request::Status => (),
        _ => bail!("Invalid request"),
    }
    q.schedule(now);
    let response = snapshot(&q, now);
    drop(q);
    write(stream, &response)
}

pub fn serve() -> Result<()> {
    let dir = home()?;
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
    drop(drain);
    let machine = Machine::detect();
    let policy = match fs::read(dir.join("policy.json")) {
        Ok(bytes) => serde_json::from_slice::<Policy>(&bytes)?.update(Patch::default(), machine)?,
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
    let mut q = Scheduler::new(machine, policy);
    q.next = match fs::read_to_string(dir.join("next-id")) {
        Ok(value) => value.trim().parse()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => 1,
        Err(e) => return Err(e.into()),
    };
    q.pressure = pressure();
    let shared = Arc::new(Mutex::new(q));
    let watcher = shared.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let p = pressure();
            let mut q = watcher.lock().unwrap();
            q.pressure = p;
            let now = Instant::now();
            q.schedule(now);
            // Suspended wrappers rely on the scheduler for termination.
            for job in &mut q.jobs {
                if let (Some(_), Some(pid)) = (job.stop, job.group) {
                    let sent = job.signalled.get_or_insert(now);
                    let signal = if now.duration_since(*sent) >= Duration::from_secs(2) {
                        libc::SIGKILL
                    } else {
                        libc::SIGTERM
                    };
                    crate::runner::signal_group(pid, signal);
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
