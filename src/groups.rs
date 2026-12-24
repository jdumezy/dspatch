use crate::runner::{cleanup, signal_group};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
pub struct Group {
    pub pid: i32,
    birth: (u64, u64),
    #[serde(skip)]
    signalled: Option<Instant>,
    #[serde(skip)]
    client: Option<std::os::unix::net::UnixStream>,
}

pub fn info(pid: i32) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    unsafe {
        (libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) == size)
            .then(|| info.assume_init())
    }
}

fn birth(p: &libc::proc_bsdinfo) -> (u64, u64) {
    (p.pbi_start_tvsec, p.pbi_start_tvusec)
}

impl Group {
    pub fn register(
        peer: i32,
        pid: i32,
        dir: &Path,
        stream: &std::os::unix::net::UnixStream,
    ) -> Result<Self> {
        let p = info(pid).ok_or_else(|| anyhow::anyhow!("Missing process"))?;
        ensure!(
            pid > 1 && p.pbi_ppid == peer as u32 && p.pbi_pgid == pid as u32,
            "Invalid process group"
        );
        let group = Self {
            pid,
            birth: birth(&p),
            signalled: None,
            client: Some(stream.try_clone()?),
        };
        let mut marker = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut marker, &group)?;
        marker.persist(dir.join(pid.to_string()))?;
        Ok(group)
    }

    pub fn notify_cancel(&mut self) {
        use std::io::Write;
        if self.signalled.is_none()
            && let Some(s) = self.client.as_mut()
        {
            let _ = s.write_all(b"{\"stop\":125}\n");
        }
    }

    pub fn stop(&mut self, now: Instant) {
        let sig = match self.signalled {
            None => {
                self.signalled = Some(now);
                libc::SIGTERM
            }
            Some(at) if now.duration_since(at) >= Duration::from_secs(2) => {
                if now.duration_since(at) >= Duration::from_secs(4)
                    && let Some(s) = self.client.take()
                {
                    let _ = s.shutdown(std::net::Shutdown::Read);
                }
                libc::SIGKILL
            }
            _ => return,
        };
        if self.owned() {
            signal_group(self.pid, sig);
        }
    }

    fn owned(&self) -> bool {
        info(self.pid).is_none_or(|p| birth(&p) == self.birth && p.pbi_pgid == self.pid as u32)
    }

    pub fn finish(&self, dir: &Path) {
        if !self.owned() {
            return;
        }
        cleanup(self.pid);
        while signal_group(self.pid, 0) {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = fs::remove_file(dir.join(self.pid.to_string()));
    }
}

// Recovery never signals a reused PID or a leaderless group.
pub fn recover(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        let Some(pid) = path
            .file_name()
            .and_then(|s| s.to_str()?.parse::<i32>().ok())
        else {
            continue;
        };
        let g: Group = serde_json::from_slice(&fs::read(&path)?)?;
        ensure!(pid > 1 && pid == g.pid, "Invalid group record");
        if signal_group(pid, 0) {
            ensure!(
                info(pid).is_some_and(|p| birth(&p) == g.birth && p.pbi_pgid == pid as u32),
                "Cannot verify surviving group {pid}"
            );
            g.finish(dir);
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

pub fn parent(peer: i32, groups: &std::collections::HashMap<u64, Group>) -> Result<Option<u64>> {
    if groups.is_empty() {
        return Ok(None);
    }
    let mut pid = peer;
    while pid > 1 {
        let Some(p) = info(pid) else { break };
        for (&id, group) in groups {
            if group.pid == pid || group.pid == p.pbi_pgid as i32 {
                ensure!(
                    peer == group.pid && birth(&p) == group.birth,
                    "Concurrent or detached nested run. Use exec to replace the current command"
                );
                return Ok(Some(id));
            }
        }
        pid = p.pbi_ppid as i32;
    }
    Ok(None)
}
