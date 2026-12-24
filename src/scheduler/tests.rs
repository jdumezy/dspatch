use super::*;
fn queue() -> Scheduler {
    let m = Machine {
        cpu: 16,
        memory: 32,
    };
    Scheduler::new(m, Policy::new(m), Instant::now())
}
fn job() -> Spec {
    Spec {
        name: "build".into(),
        ..Default::default()
    }
}
#[test]
fn exclusive_drains_and_waits_for_cooldown() {
    let mut q = queue();
    let now = Instant::now();
    q.add(job(), now).unwrap();
    q.schedule(now);
    q.add(
        Spec {
            bench: true,
            ..job()
        },
        now,
    )
    .unwrap();
    q.add(job(), now).unwrap();
    q.schedule(now);
    assert!(q.jobs[1..].iter().all(|j| j.phase == Phase::Waiting));
    q.remove(1, now);
    q.schedule(now + Duration::from_secs(2));
    assert!(q.jobs[0].phase == Phase::Waiting);
    q.schedule(now + Duration::from_secs(3));
    assert_eq!(q.jobs[0].grant.cpu, 16);
    assert!(q.jobs[0].phase != Phase::Waiting);
    assert!(q.jobs[1].phase == Phase::Waiting);
}
#[test]
fn boost_never_skips_memory_or_pause() {
    let mut q = queue();
    let now = Instant::now();
    q.policy.gpu = 0;
    q.policy.settle = 0;
    q.add(
        Spec {
            bench: true,
            gpu: true,
            memory: Some(18),
            ..job()
        },
        now,
    )
    .unwrap();
    q.schedule(now);
    assert_eq!(q.jobs[0].reason, "Above memory budget");
    q.policy.memory = 18;
    q.policy.paused = true;
    q.schedule(now);
    assert!(q.jobs[0].phase == Phase::Waiting);
    q.policy.paused = false;
    q.pressure = "warning";
    q.schedule(now);
    assert!(q.jobs[0].phase == Phase::Waiting);
    q.pressure = "normal";
    q.policy.boost = false;
    q.schedule(now);
    assert_eq!(q.jobs[0].reason, "GPU disabled");
    q.policy.boost = true;
    q.schedule(now);
    assert!(q.jobs[0].phase != Phase::Waiting);
}
#[test]
fn atomic_capacity_and_age() {
    let mut q = queue();
    let now = Instant::now();
    q.add(
        Spec {
            gpu: true,
            priority: Priority::Background,
            ..job()
        },
        now,
    )
    .unwrap();
    q.add(
        Spec {
            gpu: true,
            priority: Priority::High,
            ..job()
        },
        now,
    )
    .unwrap();
    q.add(
        Spec {
            memory: Some(15),
            ..job()
        },
        now,
    )
    .unwrap();
    q.add(job(), now).unwrap();
    q.schedule(now);
    assert!(q.jobs[1].phase != Phase::Waiting && q.jobs[3].phase != Phase::Waiting);
    assert!(q.jobs[0].phase == Phase::Waiting && q.jobs[2].phase == Phase::Waiting);
    let later = now + Duration::from_secs(180);
    q.remove(2, later);
    q.add(
        Spec {
            gpu: true,
            priority: Priority::High,
            ..job()
        },
        later,
    )
    .unwrap();
    q.remove(4, later);
    q.remove(3, later);
    q.schedule(later);
    assert!(q.jobs[0].phase != Phase::Waiting);
    assert!(q.jobs[1].phase == Phase::Waiting);
}
#[test]
fn cutoff_does_not_release_before_reap() {
    let mut q = queue();
    q.policy.jobs = 1;
    let now = Instant::now();
    q.add(
        Spec {
            timeout: Some(2),
            ..job()
        },
        now,
    )
    .unwrap();
    q.add(job(), now).unwrap();
    q.add(
        Spec {
            wait: Some(1),
            ..job()
        },
        now,
    )
    .unwrap();
    q.schedule(now);
    q.start(1, now).unwrap();
    q.schedule(now + Duration::from_secs(3));
    assert_eq!(q.jobs[0].stop, Some(124));
    assert_eq!(q.jobs[2].stop, Some(75));
    assert!(q.jobs[1].phase == Phase::Waiting);
}

#[test]
fn registration_has_its_own_deadline() {
    let mut q = queue();
    let t = q.idle_since;
    let id = q
        .add(
            Spec {
                timeout: Some(1),
                ..job()
            },
            t,
        )
        .unwrap();
    q.schedule(t);
    q.schedule(t + REGISTRATION);
    assert_eq!(q.jobs[0].stop, Some(75));
    assert!(q.start(id, t + REGISTRATION).is_err());
}

#[test]
fn generated_transitions_preserve_reservations() {
    for seed in 0..256 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut q = queue();
        let mut now = q.idle_since;
        for step in 0..400 {
            now += Duration::from_millis(rng.u64(0..1500));
            let index = rng.usize(0..q.jobs.len().max(1));
            match rng.u8(0..12) {
                0..=3 if q.jobs.len() < 24 => {
                    let spec = Spec {
                        cpu: Some(rng.u32(1..=8)),
                        memory: Some(rng.u32(1..=12)),
                        gpu: rng.bool(),
                        bench: rng.u8(0..8) == 0,
                        priority: *rng
                            .choice(&[Priority::Normal, Priority::High, Priority::Background])
                            .unwrap(),
                        wait: Some(rng.u64(1..100)),
                        timeout: Some(rng.u64(1..25)),
                        ..job()
                    };
                    q.add(spec, now).unwrap();
                }
                4 => q.policy.paused = !q.policy.paused,
                5 => q.pressure = if rng.bool() { "warning" } else { "normal" },
                6 => {
                    q.policy.cpu = rng.u32(1..=16);
                    q.policy.memory = rng.u32(1..=32);
                    q.policy.jobs = rng.u32(1..=6);
                    q.policy.gpu = rng.u32(0..=3);
                    q.policy.boost = rng.bool();
                }
                7 if !q.jobs.is_empty() => {
                    q.cancel(q.jobs[index].id).unwrap();
                }
                8 if !q.jobs.is_empty() => q.remove(q.jobs[index].id, now),
                _ => {
                    if let Some(id) = q
                        .jobs
                        .iter()
                        .find(|j| matches!(j.phase, Phase::Reserved(_)))
                        .map(|j| j.id)
                    {
                        let _ = q.start(id, now);
                    }
                }
            }
            q.jobs
                .retain(|j| j.stop.is_none() || j.phase != Phase::Waiting);
            let held = |j: &&Job| j.phase != Phase::Waiting;
            let held_gpu = q.jobs.iter().filter(held).filter(|j| j.grant.gpu).count();
            let previous: Vec<_> = q.jobs.iter().filter(held).map(|j| j.id).collect();
            q.schedule(now);
            let active: Vec<_> = q.jobs.iter().filter(held).collect();
            let p = &q.policy;
            let message = || format!("seed {seed}, step {step}");
            assert!(
                previous.iter().all(|id| active.iter().any(|j| j.id == *id)),
                "{}",
                message()
            );
            if active.iter().any(|j| j.spec.bench) {
                assert_eq!(active.len(), 1, "{}", message());
            }
            if active.len() > previous.len() {
                assert!(!p.paused && q.pressure == "normal", "{}", message());
                assert!(active.len() <= p.jobs as usize, "{}", message());
                assert!(
                    active.iter().map(|j| j.grant.memory).sum::<u32>() <= p.memory,
                    "{}",
                    message()
                );
                if !active.iter().any(|j| j.spec.bench && j.grant.boost) {
                    assert!(
                        active.iter().map(|j| j.grant.cpu).sum::<u32>() <= p.cpu,
                        "{}",
                        message()
                    );
                    assert!(
                        active.iter().filter(|j| j.grant.gpu).count()
                            <= held_gpu.max(p.gpu as usize),
                        "{}",
                        message()
                    );
                }
            }
            for j in &q.jobs {
                let expired = match j.phase {
                    Phase::Waiting => now - j.queued >= Duration::from_secs(j.spec.wait.unwrap()),
                    Phase::Reserved(at) => now - at >= REGISTRATION,
                    Phase::Running(at) => now - at >= Duration::from_secs(j.grant.timeout),
                };
                if expired {
                    assert!(j.stop.is_some(), "{}", message());
                }
            }
            let before = q.jobs.clone();
            q.schedule(now);
            assert_eq!(before, q.jobs, "{}", message());
        }
    }
}
