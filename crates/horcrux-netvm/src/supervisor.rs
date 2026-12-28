//! Keeps the net VM running, and keeps its failure away from everything else.
//!
//! The decision logic is a pure state machine over a [`Backend`] (everything that touches the machine), so crash, hang, crash loop and operator
//! commands are tested with a fake backend and a fake clock; [`crate::qemu::Real`] is the production backend.
//!
//! Containment rules this loop enforces:
//! * a net VM that exits or hangs is restarted with backoff; more than `max_per_hour` crashes and it STAYS DOWN (`Failed`): the domains then have no
//!   uplink, and nothing falls back to the host (fail closed);
//! * restart only removes and re-creates the net VM's own ports (`hxn-*`) and its QEMU; domain taps, domain QEMUs and the bridges are not touched;
//! * `netvm.json` (policy lane) exists only while the guest answers.

use crate::config::{Netvm, Restart};
use crate::status::{Crash, State, Status};
use std::collections::VecDeque;

/// A run that lasted at least this long counts as healthy: the backoff index starts again.
pub const STABLE_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Restart { after_secs: u64 },
    GiveUp { reason: String },
}

#[derive(Debug, Clone)]
pub struct Tracker {
    policy: Restart,
    crashes: VecDeque<u64>,
    consecutive: usize,
    pub total: u32,
}

impl Tracker {
    pub fn new(policy: Restart) -> Self {
        Tracker {
            policy,
            crashes: VecDeque::new(),
            consecutive: 0,
            total: 0,
        }
    }
    fn prune(&mut self, now: u64) {
        while self
            .crashes
            .front()
            .map(|t| now.saturating_sub(*t) >= 3600)
            .unwrap_or(false)
        {
            self.crashes.pop_front();
        }
    }
    pub fn last_hour(&mut self, now: u64) -> u32 {
        self.prune(now);
        self.crashes.len() as u32
    }
    /// The net VM is gone (`ran_secs` = how long it ran). What now?
    pub fn on_exit(&mut self, now: u64, ran_secs: u64, reason: &str) -> Decision {
        if ran_secs >= STABLE_SECS {
            self.consecutive = 0;
        }
        self.prune(now);
        self.crashes.push_back(now);
        self.total += 1;
        if self.crashes.len() as u32 > self.policy.max_per_hour {
            return Decision::GiveUp {
                reason: format!(
                    "{} exits in the last hour (limit {}); last: {reason}",
                    self.crashes.len(),
                    self.policy.max_per_hour
                ),
            };
        }
        let i = self.consecutive.min(self.policy.backoff_secs.len() - 1);
        self.consecutive += 1;
        Decision::Restart {
            after_secs: self.policy.backoff_secs[i],
        }
    }
    /// An operator restart gives the budget back.
    pub fn reset(&mut self) {
        self.crashes.clear();
        self.consecutive = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    None,
    /// kill and start again, budget reset
    Restart,
    /// kill and stay down
    Stop,
    /// leave the VM running and return (supervisor upgrade/stop: the VM is adopted at the next start)
    Exit,
}

pub trait Backend {
    fn now(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
    /// bridges for every zone, nft tables, ip_forward untouched: idempotent
    fn prepare_network(&mut self) -> Result<(), String>;
    /// a QEMU of ours already running (after a supervisor restart): adopt it
    fn adopt(&mut self) -> Option<u32>;
    /// ports + QEMU. Returns the pid. Err = could not start (counted like a crash)
    fn start(&mut self) -> Result<u32, String>;
    fn alive(&mut self, pid: u32) -> bool;
    fn exit_reason(&mut self, pid: u32) -> String;
    /// The guest's own console says its kernel panicked (QEMU stays alive when a hardened guest cannot reboot itself, so "alive" is not "working").
    /// `Some(line)` = a panic of THIS run. Seen at once, no wait for the vsock hang timer.
    fn panicked(&mut self, _pid: u32) -> Option<String> {
        None
    }
    /// guest answered on vsock 4041
    fn ping(&mut self) -> bool;
    fn kill(&mut self, pid: u32);
    /// remove the net VM's own ports (never a domain's)
    fn remove_ports(&mut self);
    /// set `isolated on` on domain ports that appeared
    fn isolate_domain_ports(&mut self);
    fn publish_up(&mut self, up: bool);
    fn publish(&mut self, s: &Status);
    fn command(&mut self) -> Cmd;
    fn isolated(&mut self) -> Option<bool>;
}

enum Run {
    Idle,
    Running {
        pid: u32,
        started: u64,
        up: bool,
        last_ok: u64,
        silent: bool,
    },
    Backoff {
        until: u64,
        reason: String,
    },
    Failed(String),
    Stopped,
}

pub struct Loop<B: Backend> {
    pub b: B,
    cfg: Netvm,
    run: Run,
    t: Tracker,
    since: u64,
    last_crash: Option<Crash>,
    last_pub: Option<State>,
    started_once: bool,
}

impl<B: Backend> Loop<B> {
    pub fn new(b: B, cfg: Netvm) -> Self {
        let t = Tracker::new(cfg.restart.clone());
        Loop {
            b,
            cfg,
            run: Run::Idle,
            t,
            since: 0,
            last_crash: None,
            last_pub: None,
            started_once: false,
        }
    }

    fn state(&self) -> State {
        match &self.run {
            Run::Idle => State::Starting,
            Run::Running {
                up: true,
                silent: true,
                last_ok,
                ..
            } => State::Hung { since: *last_ok },
            Run::Running { up: true, .. } => State::Up,
            Run::Running { .. } => State::Starting,
            Run::Backoff { until, reason } => State::Backoff {
                until: *until,
                reason: reason.clone(),
            },
            Run::Failed(r) => State::Failed { reason: r.clone() },
            Run::Stopped => State::Stopped,
        }
    }
    fn publish(&mut self) {
        let now = self.b.now();
        let st = self.state();
        if self.last_pub.as_ref() != Some(&st) {
            self.since = now;
            self.last_pub = Some(st.clone());
        }
        let pid = if let Run::Running { pid, .. } = &self.run {
            Some(*pid)
        } else {
            None
        };
        let isolated = self.b.isolated();
        let s = Status {
            state: st,
            since: self.since,
            restarts_last_hour: self.t.last_hour(now),
            total_restarts: self.t.total,
            last_crash: self.last_crash.clone(),
            zones: self.cfg.zones.clone(),
            isolated,
            qemu_pid: pid,
        };
        self.b.publish(&s);
    }

    fn down(&mut self, reason: String, ran: u64) {
        let now = self.b.now();
        self.b.publish_up(false);
        self.b.remove_ports();
        self.last_crash = Some(Crash {
            at: now,
            reason: reason.clone(),
        });
        self.run = match self.t.on_exit(now, ran, &reason) {
            Decision::Restart { after_secs } => Run::Backoff {
                until: now + after_secs,
                reason,
            },
            Decision::GiveUp { reason } => Run::Failed(reason),
        };
    }

    /// One step of the loop. Cheap; call about every 500 ms. Returns false when the supervisor should return (`Cmd::Exit`).
    pub fn tick(&mut self) -> bool {
        let now = self.b.now();
        match self.b.command() {
            Cmd::None => {}
            Cmd::Exit => {
                self.b.publish_up(false);
                return false;
            }
            Cmd::Stop => {
                if let Run::Running { pid, .. } = self.run {
                    self.b.kill(pid);
                }
                self.b.publish_up(false);
                self.b.remove_ports();
                self.run = Run::Stopped;
            }
            Cmd::Restart => {
                if let Run::Running { pid, .. } = self.run {
                    self.b.kill(pid);
                    self.b.publish_up(false);
                    self.b.remove_ports();
                }
                self.t.reset();
                self.run = Run::Idle;
            }
        }
        match &mut self.run {
            Run::Idle => {
                if let Err(e) = self.b.prepare_network() {
                    self.run = Run::Backoff {
                        until: now + 5,
                        reason: format!("network setup: {e}"),
                    };
                } else if let (false, Some(pid)) = (self.started_once, self.b.adopt()) {
                    self.started_once = true;
                    self.run = Run::Running {
                        pid,
                        started: now,
                        up: false,
                        last_ok: now,
                        silent: false,
                    };
                } else {
                    self.started_once = true;
                    match self.b.start() {
                        Ok(pid) => {
                            self.run = Run::Running {
                                pid,
                                started: now,
                                up: false,
                                last_ok: now,
                                silent: false,
                            }
                        }
                        Err(e) => self.down(format!("start failed: {e}"), 0),
                    }
                }
            }
            Run::Running {
                pid,
                started,
                up,
                last_ok,
                silent,
            } => {
                let (pid, started) = (*pid, *started);
                if !self.b.alive(pid) {
                    let why = self.b.exit_reason(pid);
                    let ran = now.saturating_sub(started);
                    self.down(why, ran);
                } else if let Some(p) = self.b.panicked(pid) {
                    // reported as a crash, not as a hang: end it now, the restart policy takes over
                    self.b.kill(pid);
                    let ran = now.saturating_sub(started);
                    self.down(format!("guest kernel panic ({p})"), ran);
                } else if self.b.ping() {
                    let was_up = *up;
                    *up = true;
                    *silent = false;
                    *last_ok = now;
                    if !was_up {
                        self.b.publish_up(true);
                    }
                } else if now.saturating_sub(*last_ok)
                    > if *up {
                        self.cfg.hang_secs
                    } else {
                        self.cfg.boot_secs
                    }
                {
                    // alive but silent for too long (a hung or hijacked guest, or one that never finished booting): end it, the policy restarts it
                    let limit = if *up {
                        self.cfg.hang_secs
                    } else {
                        self.cfg.boot_secs
                    };
                    self.b.kill(pid);
                    let ran = now.saturating_sub(started);
                    self.down(format!("no answer on vsock for {limit}s (hung)"), ran);
                } else if *up {
                    *silent = true;
                }
                self.b.isolate_domain_ports();
            }
            Run::Backoff { until, .. } => {
                if now >= *until {
                    self.run = Run::Idle;
                }
            }
            Run::Failed(_) | Run::Stopped => {}
        }
        self.publish();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct World {
        now: u64,
        alive: bool,
        pid: u32,
        answers: bool,
        start_fails: bool,
        cmds: Vec<Cmd>,
        log: Vec<String>,
        up_file: bool,
        published: Option<Status>,
        panic_line: Option<String>,
    }
    struct Fake(Rc<RefCell<World>>);
    impl Backend for Fake {
        fn now(&mut self) -> u64 {
            self.0.borrow().now
        }
        fn sleep_ms(&mut self, _: u64) {}
        fn prepare_network(&mut self) -> Result<(), String> {
            self.0.borrow_mut().log.push("net".into());
            Ok(())
        }
        fn adopt(&mut self) -> Option<u32> {
            None
        }
        fn start(&mut self) -> Result<u32, String> {
            let mut w = self.0.borrow_mut();
            if w.start_fails {
                return Err("no kernel".into());
            }
            w.pid += 1;
            w.panic_line = None; // a fresh guest has a fresh console
            w.alive = true;
            w.answers = true;
            let pid = w.pid;
            w.log.push(format!("start {pid}"));
            Ok(pid)
        }
        fn alive(&mut self, _: u32) -> bool {
            self.0.borrow().alive
        }
        fn exit_reason(&mut self, _: u32) -> String {
            "qemu exited: signal 11".into()
        }
        fn panicked(&mut self, _: u32) -> Option<String> {
            self.0.borrow().panic_line.clone()
        }
        fn ping(&mut self) -> bool {
            self.0.borrow().answers
        }
        fn kill(&mut self, _: u32) {
            let mut w = self.0.borrow_mut();
            w.alive = false;
            w.log.push("kill".into());
        }
        fn remove_ports(&mut self) {
            self.0.borrow_mut().log.push("rm-ports".into());
        }
        fn isolate_domain_ports(&mut self) {}
        fn publish_up(&mut self, up: bool) {
            self.0.borrow_mut().up_file = up;
        }
        fn publish(&mut self, s: &Status) {
            self.0.borrow_mut().published = Some(s.clone());
        }
        fn command(&mut self) -> Cmd {
            let mut w = self.0.borrow_mut();
            if w.cmds.is_empty() {
                Cmd::None
            } else {
                w.cmds.remove(0)
            }
        }
        fn isolated(&mut self) -> Option<bool> {
            Some(true)
        }
    }
    fn cfg() -> Netvm {
        Netvm {
            hang_secs: 10,
            boot_secs: 30,
            ..Netvm::default()
        }
    }
    fn mk() -> (Loop<Fake>, Rc<RefCell<World>>) {
        let w = Rc::new(RefCell::new(World::default()));
        (Loop::new(Fake(w.clone()), cfg()), w)
    }
    fn run_secs(l: &mut Loop<Fake>, w: &Rc<RefCell<World>>, secs: u64) {
        for _ in 0..secs {
            w.borrow_mut().now += 1;
            l.tick();
        }
    }
    fn st(w: &Rc<RefCell<World>>) -> State {
        w.borrow().published.clone().unwrap().state
    }

    #[test]
    fn it_comes_up_and_publishes_netvm_json_only_while_the_guest_answers() {
        let (mut l, w) = mk();
        run_secs(&mut l, &w, 2);
        assert_eq!(st(&w), State::Up);
        assert!(w.borrow().up_file);
    }

    #[test]
    fn a_crash_is_restarted_after_the_first_backoff_and_ports_are_recreated_not_domains() {
        let (mut l, w) = mk();
        run_secs(&mut l, &w, 5);
        w.borrow_mut().alive = false; // the hostile net VM died
        run_secs(&mut l, &w, 1);
        assert!(matches!(st(&w), State::Backoff { .. }));
        assert!(
            !w.borrow().up_file,
            "netvm.json is withdrawn the moment it is gone"
        );
        assert!(w.borrow().log.contains(&"rm-ports".to_string()));
        run_secs(&mut l, &w, 3);
        assert_eq!(st(&w), State::Up);
        assert_eq!(
            w.borrow()
                .log
                .iter()
                .filter(|x| x.starts_with("start"))
                .count(),
            2
        );
        assert!(w
            .borrow()
            .published
            .clone()
            .unwrap()
            .last_crash
            .unwrap()
            .reason
            .contains("signal 11"));
    }

    #[test]
    fn a_panicked_guest_is_seen_at_once_restarted_in_seconds_and_reported_as_a_crash() {
        let (mut l, w) = mk();
        run_secs(&mut l, &w, 5);
        assert_eq!(st(&w), State::Up);
        // the guest kernel panics ("Attempted to kill init"); QEMU stays alive and the guest stops answering
        {
            let mut x = w.borrow_mut();
            x.panic_line = Some("Kernel panic - not syncing: Attempted to kill init!".into());
            x.answers = false;
        }
        run_secs(&mut l, &w, 1);
        assert!(
            w.borrow().log.contains(&"kill".to_string()),
            "killed in the same second, far below hang_secs (10)"
        );
        assert!(matches!(st(&w), State::Backoff { .. }));
        let reason = match st(&w) {
            State::Backoff { reason, .. } => reason,
            s => panic!("{s:?}"),
        };
        assert!(
            reason.contains("panic") && !reason.contains("hung"),
            "{reason}"
        );
        run_secs(&mut l, &w, 4);
        assert_eq!(
            st(&w),
            State::Up,
            "a fresh guest is up again within seconds"
        );
        let lc = w.borrow().published.clone().unwrap().last_crash.unwrap();
        assert!(
            lc.reason.contains("panic") && !lc.reason.contains("hung"),
            "{}",
            lc.reason
        );
    }

    #[test]
    fn a_hung_guest_is_killed_after_hang_secs_and_restarted() {
        let (mut l, w) = mk();
        run_secs(&mut l, &w, 3);
        w.borrow_mut().answers = false;
        run_secs(&mut l, &w, 12);
        assert!(w.borrow().log.contains(&"kill".to_string()));
        run_secs(&mut l, &w, 6);
        assert_eq!(st(&w), State::Up, "a fresh guest answers again");
    }

    #[test]
    fn a_guest_that_never_answers_gets_boot_secs_not_hang_secs() {
        let (mut l, w) = mk();
        run_secs(&mut l, &w, 1); // the first tick starts the guest (a fresh fake guest answers)
        w.borrow_mut().answers = false;
        run_secs(&mut l, &w, 25);
        assert!(
            !w.borrow().log.contains(&"kill".to_string()),
            "still booting: hang_secs (10) must not apply yet"
        );
        run_secs(&mut l, &w, 12);
        assert!(w.borrow().log.contains(&"kill".to_string()));
    }

    #[test]
    fn a_crash_loop_stops_and_stays_down_fail_closed() {
        let (mut l, w) = mk();
        for _ in 0..40 {
            run_secs(&mut l, &w, 3);
            w.borrow_mut().alive = false;
            run_secs(&mut l, &w, 40);
        }
        match st(&w) {
            State::Failed { reason } => assert!(reason.contains("limit 6"), "{reason}"),
            s => panic!("{s:?}"),
        }
        let starts = w
            .borrow()
            .log
            .iter()
            .filter(|x| x.starts_with("start"))
            .count();
        run_secs(&mut l, &w, 200);
        assert_eq!(
            w.borrow()
                .log
                .iter()
                .filter(|x| x.starts_with("start"))
                .count(),
            starts,
            "no more starts once failed"
        );
        assert!(!w.borrow().up_file);
        // the operator brings it back and the budget is fresh
        w.borrow_mut().cmds.push(Cmd::Restart);
        run_secs(&mut l, &w, 3);
        assert_eq!(st(&w), State::Up);
    }

    #[test]
    fn backoff_grows_then_resets_after_a_stable_run() {
        let mut t = Tracker::new(Restart::default());
        assert_eq!(t.on_exit(100, 1, "x"), Decision::Restart { after_secs: 1 });
        assert_eq!(t.on_exit(110, 1, "x"), Decision::Restart { after_secs: 2 });
        assert_eq!(t.on_exit(120, 1, "x"), Decision::Restart { after_secs: 5 });
        assert_eq!(t.on_exit(130, 61, "x"), Decision::Restart { after_secs: 1 });
        for i in 0..10 {
            let _ = t.on_exit(140 + i, 1, "x");
        }
        assert!(matches!(t.on_exit(160, 1, "x"), Decision::GiveUp { .. }));
        // the hour passes
        assert!(matches!(
            t.on_exit(160 + 3601, 1, "x"),
            Decision::Restart { .. }
        ));
    }

    #[test]
    fn start_failures_count_like_crashes() {
        let (mut l, w) = mk();
        w.borrow_mut().start_fails = true;
        run_secs(&mut l, &w, 400);
        assert!(matches!(st(&w), State::Failed { .. }));
    }

    #[test]
    fn stop_stays_down_and_exit_leaves_the_vm_alone() {
        let (mut l, w) = mk();
        run_secs(&mut l, &w, 3);
        w.borrow_mut().cmds.push(Cmd::Stop);
        run_secs(&mut l, &w, 30);
        assert_eq!(st(&w), State::Stopped);
        assert!(!w.borrow().alive);
        let (mut l2, w2) = mk();
        run_secs(&mut l2, &w2, 3);
        w2.borrow_mut().cmds.push(Cmd::Exit);
        w2.borrow_mut().now += 1;
        assert!(!l2.tick());
        assert!(
            w2.borrow().alive,
            "supervisor exit does not stop the net VM"
        );
    }
}
