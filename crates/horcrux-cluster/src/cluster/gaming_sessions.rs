//! The gaming pool's session book: templates, per-user VMs, the queue,
//! sessions, quotas and idle/time limits (docs/design/gaming-vm.md section
//! 11, "Phase 5 as built"). Pure state machine: the caller (horcrux-api)
//! brings the clock, the GPU placement and the real start/stop of VMs, and
//! tells the book what happened. That keeps every rule testable without a
//! VM.
use chrono::{Datelike, TimeZone, Utc};
use horcrux_common::gpu_pool::{
    GamingSession, GamingTemplate, GpuPoolSettings, PoolQuota, SessionState, UserVm,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Why a request was refused. The message is shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    UnknownTemplate(String),
    NotAllowed(String),
    Blocked,
    DayQuota { used: u64, limit: u64 },
    MonthQuota { used: u64, limit: u64 },
    QueueFull(u32),
    TooManySessions(u32),
    TooManyQueued(u32),
    TooManyVms(u32),
}

fn hm(s: u64) -> String {
    format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::UnknownTemplate(t) => write!(f, "unknown template {t}"),
            Refusal::NotAllowed(t) => write!(f, "template {t} is not available to you"),
            Refusal::Blocked => {
                write!(f, "your account may not start gaming sessions (quota is 0)")
            }
            Refusal::DayQuota { used, limit } => write!(
                f,
                "daily play time used up ({} of {}); it resets at 00:00 UTC",
                hm(*used),
                hm(*limit)
            ),
            Refusal::MonthQuota { used, limit } => write!(
                f,
                "monthly play time used up ({} of {}); it resets on the 1st (UTC)",
                hm(*used),
                hm(*limit)
            ),
            Refusal::QueueFull(n) => write!(f, "the queue is full ({n} waiting); try again later"),
            Refusal::TooManySessions(n) => {
                write!(
                    f,
                    "you already run {n} session(s), the most your quota allows"
                )
            }
            Refusal::TooManyQueued(n) => {
                write!(
                    f,
                    "you already wait in the queue {n} time(s), the most your quota allows"
                )
            }
            Refusal::TooManyVms(n) => write!(
                f,
                "you already have {n} gaming VM(s), the most your quota allows"
            ),
        }
    }
}

pub use horcrux_common::gpu_pool::Usage;

/// Why a session has to end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueStop {
    pub session: String,
    pub reason: String,
}

/// When the session ends if the user does nothing (for the UI banner).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndsAt {
    pub at: i64,
    /// `idle`, `time_limit`, `day_quota`, `month_quota`
    pub why: &'static str,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PoolBook {
    pub templates: Vec<GamingTemplate>,
    pub user_vms: Vec<UserVm>,
    pub sessions: Vec<GamingSession>,
    /// Next session number.
    pub seq: u64,
    /// Bumped on every change; peers adopt the higher one.
    pub version: u64,
    /// Last input counter seen per VM (not persisted: a restart re-reads it).
    #[serde(skip)]
    counters: HashMap<String, u64>,
}

fn day_start(now: i64) -> i64 {
    now - now.rem_euclid(86_400)
}

fn month_start(now: i64) -> i64 {
    let d = Utc.timestamp_opt(now, 0).single().unwrap_or_default();
    Utc.with_ymd_and_hms(d.year(), d.month(), 1, 0, 0, 0)
        .single()
        .map(|t| t.timestamp())
        .unwrap_or(0)
}

fn next_month_start(now: i64) -> i64 {
    let d = Utc.timestamp_opt(now, 0).single().unwrap_or_default();
    let (y, m) = if d.month() == 12 {
        (d.year() + 1, 1)
    } else {
        (d.year(), d.month() + 1)
    };
    Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0)
        .single()
        .map(|t| t.timestamp())
        .unwrap_or(now + 31 * 86_400)
}

impl PoolBook {
    fn touch(&mut self) {
        self.version += 1;
    }

    /// Mark a change made outside the book (the pool settings).
    pub fn bump(&mut self) {
        self.touch();
    }

    // ---- templates and user VMs

    pub fn put_template(&mut self, t: GamingTemplate) {
        match self.templates.iter_mut().find(|x| x.id == t.id) {
            Some(x) => *x = t,
            None => self.templates.push(t),
        }
        self.touch();
    }

    /// Remove a template; refused while a session uses it.
    pub fn remove_template(&mut self, id: &str) -> Result<(), String> {
        if self
            .sessions
            .iter()
            .any(|s| s.is_open() && s.template == id)
        {
            return Err(format!("template {id} has open sessions"));
        }
        let n = self.templates.len();
        self.templates.retain(|t| t.id != id);
        if self.templates.len() == n {
            return Err(format!("unknown template {id}"));
        }
        self.touch();
        Ok(())
    }

    pub fn template(&self, id: &str) -> Option<&GamingTemplate> {
        self.templates.iter().find(|t| t.id == id)
    }

    pub fn user_vm(&self, user: &str, template: &str) -> Option<&UserVm> {
        self.user_vms
            .iter()
            .find(|v| v.user == user && v.template == template)
    }

    pub fn add_user_vm(&mut self, v: UserVm) {
        self.user_vms
            .retain(|x| !(x.user == v.user && x.template == v.template));
        // a session that was waiting without a VM now has one
        for s in self
            .sessions
            .iter_mut()
            .filter(|s| s.is_open() && s.user == v.user && s.template == v.template)
        {
            s.vm_id = v.vm_id.clone();
        }
        self.user_vms.push(v);
        self.touch();
    }

    pub fn remove_user_vm(&mut self, vm_id: &str) {
        self.user_vms.retain(|v| v.vm_id != vm_id);
        self.touch();
    }

    pub fn vm_count(&self, user: &str) -> usize {
        self.user_vms.iter().filter(|v| v.user == user).count()
    }

    fn allowed(t: &GamingTemplate, user: &str, groups: &[String]) -> bool {
        t.allowed.is_empty()
            || t.allowed.iter().any(|a| match a.strip_prefix('@') {
                Some(g) => groups.iter().any(|x| x == g),
                None => a == user,
            })
    }

    // ---- usage and quotas

    pub fn usage(&self, user: &str, now: i64) -> Usage {
        let (d, m) = (day_start(now), month_start(now));
        let mut u = Usage::default();
        for s in self.sessions.iter().filter(|s| s.user == user) {
            u.day_secs += s.played_between(d, now + 1, now);
            u.month_secs += s.played_between(m, now + 1, now);
        }
        u
    }

    /// Everybody's play time this month (admin view).
    pub fn usage_by_user(&self, now: i64) -> Vec<(String, Usage)> {
        let mut users: Vec<&str> = self.sessions.iter().map(|s| s.user.as_str()).collect();
        users.sort();
        users.dedup();
        users
            .into_iter()
            .map(|u| (u.to_string(), self.usage(u, now)))
            .collect()
    }

    fn check_play_quota(&self, q: &PoolQuota, user: &str, now: i64) -> Result<(), Refusal> {
        let u = self.usage(user, now);
        if q.max_secs_per_day > 0 && u.day_secs >= q.max_secs_per_day {
            return Err(Refusal::DayQuota {
                used: u.day_secs,
                limit: q.max_secs_per_day,
            });
        }
        if q.max_secs_per_month > 0 && u.month_secs >= q.max_secs_per_month {
            return Err(Refusal::MonthQuota {
                used: u.month_secs,
                limit: q.max_secs_per_month,
            });
        }
        Ok(())
    }

    // ---- requests and the queue

    /// A user asks to play. Idempotent: a user with an open session on the
    /// template gets that session back. Queued until [`PoolBook::next_to_start`]
    /// hands it out.
    pub fn request(
        &mut self,
        st: &GpuPoolSettings,
        user: &str,
        groups: &[String],
        template: &str,
        now: i64,
    ) -> Result<GamingSession, Refusal> {
        let Some(t) = self.template(template) else {
            return Err(Refusal::UnknownTemplate(template.to_string()));
        };
        if !Self::allowed(t, user, groups) {
            return Err(Refusal::NotAllowed(template.to_string()));
        }
        if let Some(s) = self.sessions.iter().find(|s| {
            matches!(
                s.state,
                SessionState::Queued | SessionState::Starting | SessionState::Active
            ) && s.user == user
                && s.template == template
        }) {
            return Ok(s.clone());
        }
        let q = st.quota_for(user).clone();
        if q.max_concurrent == 0 {
            return Err(Refusal::Blocked);
        }
        self.check_play_quota(&q, user, now)?;
        let running = self
            .sessions
            .iter()
            .filter(|s| {
                s.user == user && matches!(s.state, SessionState::Starting | SessionState::Active)
            })
            .count() as u32;
        let queued = self
            .sessions
            .iter()
            .filter(|s| s.user == user && s.state == SessionState::Queued)
            .count() as u32;
        if running >= q.max_concurrent {
            return Err(Refusal::TooManySessions(running));
        }
        if queued >= q.max_queued.max(1) {
            return Err(Refusal::TooManyQueued(queued));
        }
        let waiting = self
            .sessions
            .iter()
            .filter(|s| s.state == SessionState::Queued)
            .count() as u32;
        if waiting >= st.queue_max {
            return Err(Refusal::QueueFull(waiting));
        }
        if self.user_vm(user, template).is_none() && self.vm_count(user) as u32 >= q.max_vms {
            return Err(Refusal::TooManyVms(self.vm_count(user) as u32));
        }
        self.seq += 1;
        let s = GamingSession {
            id: format!("gs-{:06}", self.seq),
            user: user.to_string(),
            template: template.to_string(),
            vm_id: self
                .user_vm(user, template)
                .map(|v| v.vm_id.clone())
                .unwrap_or_default(),
            state: SessionState::Queued,
            queued_at: now,
            ..Default::default()
        };
        self.sessions.push(s.clone());
        self.touch();
        Ok(s)
    }

    pub fn session(&self, id: &str) -> Option<&GamingSession> {
        self.sessions.iter().find(|s| s.id == id)
    }

    fn session_mut(&mut self, id: &str) -> Option<&mut GamingSession> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    /// 1-based place in the queue, `None` when not queued.
    pub fn queue_position(&self, id: &str) -> Option<usize> {
        self.queue().iter().position(|s| s.id == id).map(|i| i + 1)
    }

    /// Waiting sessions, oldest first.
    pub fn queue(&self) -> Vec<&GamingSession> {
        let mut q: Vec<&GamingSession> = self
            .sessions
            .iter()
            .filter(|s| s.state == SessionState::Queued)
            .collect();
        q.sort_by_key(|s| (s.queued_at, s.id.clone()));
        q
    }

    /// Queued sessions the caller should try to place now, oldest first.
    /// Sessions whose user ran out of play time meanwhile are ended here.
    pub fn next_to_start(&mut self, st: &GpuPoolSettings, now: i64) -> Vec<GamingSession> {
        let ids: Vec<String> = self.queue().iter().map(|s| s.id.clone()).collect();
        let mut out = Vec::new();
        for id in ids {
            let (user, vm) = {
                let s = self.session(&id).expect("queued session");
                (s.user.clone(), s.vm_id.clone())
            };
            let q = st.quota_for(&user).clone();
            if let Err(r) = self.check_play_quota(&q, &user, now) {
                self.end(&id, &format!("quota: {r}"), now);
                continue;
            }
            // a user whose VM is still running for another reason (a session
            // is Ending) has to wait for it
            if !vm.is_empty()
                && self.sessions.iter().any(|s| {
                    s.vm_id == vm
                        && s.id != id
                        && matches!(
                            s.state,
                            SessionState::Starting | SessionState::Active | SessionState::Ending
                        )
                })
            {
                continue;
            }
            out.push(self.session(&id).cloned().expect("queued session"));
        }
        out
    }

    /// Drop queued requests that waited longer than `queue_wait_secs`.
    pub fn expire_queue(&mut self, st: &GpuPoolSettings, now: i64) -> Vec<String> {
        if st.queue_wait_secs == 0 {
            return Vec::new();
        }
        let ids: Vec<String> = self
            .queue()
            .iter()
            .filter(|s| now - s.queued_at >= st.queue_wait_secs as i64)
            .map(|s| s.id.clone())
            .collect();
        for id in &ids {
            self.end(id, "queue_timeout", now);
        }
        ids
    }

    // ---- life cycle

    /// A GPU is reserved on `node` and the VM is being started.
    pub fn mark_starting(
        &mut self,
        id: &str,
        vm_id: &str,
        node: &str,
        gpu: &str,
        warnings: Vec<String>,
        now: i64,
    ) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        if s.state != SessionState::Queued {
            return false;
        }
        s.state = SessionState::Starting;
        s.vm_id = vm_id.to_string();
        s.node = Some(node.to_string());
        s.gpu = Some(gpu.to_string());
        s.warnings = warnings;
        s.started_at = Some(now);
        s.last_active = Some(now);
        self.touch();
        true
    }

    /// The VM runs and the user can connect. The play clock starts when the
    /// session started (the user waited for the VM to boot too).
    pub fn mark_active(&mut self, id: &str, node: &str, now: i64) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        if s.state != SessionState::Starting {
            return false;
        }
        s.state = SessionState::Active;
        s.node = Some(node.to_string());
        s.last_active = Some(now);
        self.touch();
        true
    }

    /// The VM moved (an HA restart on another node): follow it.
    pub fn follow_vm(&mut self, vm_id: &str, node: &str, gpu: Option<&str>, warnings: Vec<String>) {
        let mut changed = false;
        for s in self
            .sessions
            .iter_mut()
            .filter(|s| s.vm_id == vm_id && s.holds_gpu())
        {
            if s.node.as_deref() != Some(node)
                || gpu.is_some() && s.gpu.as_deref() != gpu
                || s.warnings != warnings
            {
                s.node = Some(node.to_string());
                if let Some(g) = gpu {
                    s.gpu = Some(g.to_string());
                }
                s.warnings = warnings.clone();
                changed = true;
            }
        }
        if changed {
            self.touch();
        }
    }

    /// Move a session to Ending; the caller stops the VM and then calls
    /// [`PoolBook::mark_ended`].
    pub fn begin_end(&mut self, id: &str, reason: &str, now: i64) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        match s.state {
            SessionState::Queued => {
                s.state = SessionState::Ended;
                s.ended_at = Some(now);
                s.end_reason = Some(reason.to_string());
            }
            SessionState::Starting | SessionState::Active => {
                s.state = SessionState::Ending;
                s.end_reason = Some(reason.to_string());
            }
            _ => return false,
        }
        self.touch();
        true
    }

    pub fn mark_ended(&mut self, id: &str, now: i64) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        if s.state == SessionState::Ended {
            return false;
        }
        s.state = SessionState::Ended;
        s.ended_at = Some(now);
        if s.end_reason.is_none() {
            s.end_reason = Some("user".into());
        }
        self.touch();
        true
    }

    /// End at once (queued sessions and sessions whose VM is already gone).
    pub fn end(&mut self, id: &str, reason: &str, now: i64) {
        if self.begin_end(id, reason, now) {
            self.mark_ended(id, now);
        }
    }

    /// The start failed (no GPU after all, the VM would not boot).
    pub fn mark_failed(&mut self, id: &str, why: &str, now: i64) {
        self.end(id, &format!("failed: {why}"), now);
    }

    /// Put a session whose start did not work back in the queue (the GPU was
    /// taken in between): keeps its place.
    pub fn requeue(&mut self, id: &str) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        if s.state != SessionState::Starting {
            return false;
        }
        s.state = SessionState::Queued;
        s.node = None;
        s.gpu = None;
        s.started_at = None;
        self.touch();
        true
    }

    // ---- activity, idle, limits

    /// Input counter of a VM (keyboard + pointer + pad events its viewers
    /// sent). A change = the user is playing.
    pub fn observe_activity(&mut self, vm_id: &str, counter: u64, now: i64) {
        let prev = self.counters.insert(vm_id.to_string(), counter);
        if prev.is_some() && prev != Some(counter) {
            let mut changed = false;
            for s in self
                .sessions
                .iter_mut()
                .filter(|s| s.vm_id == vm_id && s.holds_gpu())
            {
                s.last_active = Some(now);
                s.warned = false;
                changed = true;
            }
            if changed {
                self.touch();
            }
        }
    }

    fn limit_for(st: &GpuPoolSettings, q: &PoolQuota) -> u64 {
        if q.max_session_secs > 0 {
            q.max_session_secs
        } else {
            st.max_session_secs
        }
    }

    /// When an open session ends if the user does nothing.
    pub fn ends_at(&self, st: &GpuPoolSettings, id: &str, now: i64) -> Option<EndsAt> {
        let s = self.session(id)?;
        if !s.holds_gpu() {
            return None;
        }
        let q = st.quota_for(&s.user);
        let mut best: Option<EndsAt> = None;
        let mut take = |at: i64, why: &'static str| {
            if best.map(|b| at < b.at).unwrap_or(true) {
                best = Some(EndsAt { at, why });
            }
        };
        if st.idle_timeout_secs > 0 {
            take(
                s.last_active.or(s.started_at).unwrap_or(now) + st.idle_timeout_secs as i64,
                "idle",
            );
        }
        let limit = Self::limit_for(st, q);
        if limit > 0 {
            if let Some(a) = s.started_at {
                take(a + limit as i64, "time_limit");
            }
        }
        let u = self.usage(&s.user, now);
        if q.max_secs_per_day > 0 {
            take(
                now + q.max_secs_per_day.saturating_sub(u.day_secs) as i64,
                "day_quota",
            );
        }
        if q.max_secs_per_month > 0 {
            take(
                now + q.max_secs_per_month.saturating_sub(u.month_secs) as i64,
                "month_quota",
            );
        }
        best
    }

    /// Sessions that have to end now (idle, time limit, quota used up).
    pub fn due_stops(&self, st: &GpuPoolSettings, now: i64) -> Vec<DueStop> {
        self.sessions
            .iter()
            .filter(|s| s.state == SessionState::Active)
            .filter_map(|s| {
                let e = self.ends_at(st, &s.id, now)?;
                (e.at <= now).then(|| DueStop {
                    session: s.id.clone(),
                    reason: e.why.to_string(),
                })
            })
            .collect()
    }

    /// Sessions that should be warned (within `idle_warning_secs` of the end)
    /// and were not yet; marks them warned.
    pub fn due_warnings(&mut self, st: &GpuPoolSettings, now: i64) -> Vec<(String, EndsAt)> {
        let mut out = Vec::new();
        let ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|s| s.state == SessionState::Active && !s.warned)
            .map(|s| s.id.clone())
            .collect();
        for id in ids {
            if let Some(e) = self.ends_at(st, &id, now) {
                if e.at > now && e.at - now <= st.idle_warning_secs as i64 {
                    if let Some(s) = self.session_mut(&id) {
                        s.warned = true;
                    }
                    out.push((id, e));
                }
            }
        }
        if !out.is_empty() {
            self.touch();
        }
        out
    }

    /// Sessions stuck in `Starting` longer than `start_timeout_secs`.
    pub fn start_timeouts(&self, st: &GpuPoolSettings, now: i64) -> Vec<String> {
        self.sessions
            .iter()
            .filter(|s| s.state == SessionState::Starting)
            .filter(|s| now - s.started_at.unwrap_or(now) >= st.start_timeout_secs as i64)
            .map(|s| s.id.clone())
            .collect()
    }

    /// Forget sessions that ended longer than `history_days` ago (their play
    /// time falls out of every quota window long before).
    pub fn prune(&mut self, st: &GpuPoolSettings, now: i64) -> usize {
        let keep_from = now - st.history_days as i64 * 86_400;
        let n = self.sessions.len();
        self.sessions
            .retain(|s| s.is_open() || s.ended_at.map(|e| e >= keep_from).unwrap_or(true));
        let d = n - self.sessions.len();
        if d > 0 {
            self.touch();
        }
        d
    }

    /// Open sessions on a VM.
    pub fn open_for_vm(&self, vm_id: &str) -> Vec<&GamingSession> {
        self.sessions
            .iter()
            .filter(|s| s.is_open() && s.vm_id == vm_id)
            .collect()
    }

    /// Replace this book with a peer's newer one (cluster sync). Runtime
    /// counters are kept.
    pub fn adopt(&mut self, newer: PoolBook) -> bool {
        if newer.version <= self.version {
            return false;
        }
        let counters = std::mem::take(&mut self.counters);
        *self = newer;
        self.counters = counters;
        true
    }

    /// First moment the play-time windows reset (for the UI).
    pub fn resets(now: i64) -> (i64, i64) {
        (day_start(now) + 86_400, next_month_start(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000; // 2027-01-15 08:00 UTC

    fn st() -> GpuPoolSettings {
        GpuPoolSettings::default()
    }

    fn tpl(id: &str) -> GamingTemplate {
        GamingTemplate {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            source_vm: "src".into(),
            allowed: Vec::new(),
            min_vram_mb: 0,
            vendor: String::new(),
            gpus: Vec::new(),
        }
    }

    fn book() -> PoolBook {
        let mut b = PoolBook::default();
        b.put_template(tpl("win11"));
        b
    }

    /// request -> starting -> active
    fn play(b: &mut PoolBook, user: &str, now: i64) -> String {
        let s = b.request(&st(), user, &[], "win11", now).unwrap();
        let vm = format!("vm-{user}");
        b.add_user_vm(UserVm {
            user: user.into(),
            template: "win11".into(),
            vm_id: vm.clone(),
            created: now,
        });
        assert!(b.mark_starting(&s.id, &vm, "n1", "0000:01:00.0", vec![], now));
        assert!(b.mark_active(&s.id, "n1", now + 30));
        s.id
    }

    #[test]
    fn request_is_idempotent_and_queues_in_order() {
        let mut b = book();
        let a = b.request(&st(), "alice", &[], "win11", T0).unwrap();
        let again = b.request(&st(), "alice", &[], "win11", T0 + 5).unwrap();
        assert_eq!(a.id, again.id);
        let c = b.request(&st(), "bob", &[], "win11", T0 + 1).unwrap();
        assert_eq!(b.queue_position(&a.id), Some(1));
        assert_eq!(b.queue_position(&c.id), Some(2));
        let next = b.next_to_start(&st(), T0 + 10);
        assert_eq!(
            next.iter().map(|s| s.user.as_str()).collect::<Vec<_>>(),
            vec!["alice", "bob"]
        );
    }

    #[test]
    fn unknown_and_restricted_templates() {
        let mut b = book();
        assert_eq!(
            b.request(&st(), "a", &[], "nope", T0).unwrap_err(),
            Refusal::UnknownTemplate("nope".into())
        );
        let mut t = tpl("vip");
        t.allowed = vec!["carol".into(), "@players".into()];
        b.put_template(t);
        assert!(matches!(
            b.request(&st(), "dave", &[], "vip", T0),
            Err(Refusal::NotAllowed(_))
        ));
        assert!(b.request(&st(), "carol", &[], "vip", T0).is_ok());
        assert!(b
            .request(&st(), "erin", &["players".into()], "vip", T0)
            .is_ok());
    }

    #[test]
    fn concurrent_session_and_queue_quotas() {
        let mut b = book();
        play(&mut b, "alice", T0);
        // a second template for the same user would be a second session
        b.put_template(tpl("other"));
        let e = b
            .request(&st(), "alice", &[], "other", T0 + 60)
            .unwrap_err();
        assert_eq!(e, Refusal::TooManySessions(1));
        assert!(e.to_string().contains("1 session"));
        // allow two concurrent, one queued
        let mut s = st();
        s.user_quotas.insert(
            "alice".into(),
            PoolQuota {
                max_concurrent: 2,
                max_queued: 1,
                ..Default::default()
            },
        );
        assert!(b.request(&s, "alice", &[], "other", T0 + 60).is_ok());
        // user blocked entirely
        s.user_quotas.insert(
            "mallory".into(),
            PoolQuota {
                max_concurrent: 0,
                ..Default::default()
            },
        );
        assert_eq!(
            b.request(&s, "mallory", &[], "win11", T0).unwrap_err(),
            Refusal::Blocked
        );
    }

    #[test]
    fn queue_limit_and_vm_limit() {
        let mut b = book();
        let mut s = st();
        s.queue_max = 2;
        s.default_quota.max_vms = 1;
        for u in ["a", "b"] {
            b.request(&s, u, &[], "win11", T0).unwrap();
        }
        assert_eq!(
            b.request(&s, "c", &[], "win11", T0).unwrap_err(),
            Refusal::QueueFull(2)
        );
        // vm quota: a user with one VM cannot get a VM from a second template
        let mut b = book();
        b.put_template(tpl("other"));
        b.add_user_vm(UserVm {
            user: "a".into(),
            template: "win11".into(),
            vm_id: "v1".into(),
            created: T0,
        });
        s.default_quota.max_concurrent = 2;
        assert_eq!(
            b.request(&s, "a", &[], "other", T0).unwrap_err(),
            Refusal::TooManyVms(1)
        );
        assert!(b.request(&s, "a", &[], "win11", T0).is_ok());
    }

    #[test]
    fn daily_quota_counts_open_and_finished_sessions() {
        let mut b = book();
        let mut s = st();
        s.default_quota.max_secs_per_day = 3600;
        s.idle_timeout_secs = 0;
        s.idle_warning_secs = 0;
        let id = {
            let r = b.request(&s, "alice", &[], "win11", T0).unwrap();
            b.add_user_vm(UserVm {
                user: "alice".into(),
                template: "win11".into(),
                vm_id: "v".into(),
                created: T0,
            });
            b.mark_starting(&r.id, "v", "n1", "g", vec![], T0);
            b.mark_active(&r.id, "n1", T0 + 20);
            r.id
        };
        // 30 min in: still fine, ends in 30 min by quota
        let e = b.ends_at(&s, &id, T0 + 1800).unwrap();
        assert_eq!(e.why, "day_quota");
        assert_eq!(e.at, T0 + 1800 + 1800);
        assert!(b.due_stops(&s, T0 + 3000).is_empty());
        let due = b.due_stops(&s, T0 + 3600);
        assert_eq!(
            due,
            vec![DueStop {
                session: id.clone(),
                reason: "day_quota".into()
            }]
        );
        b.begin_end(&id, "day_quota", T0 + 3600);
        b.mark_ended(&id, T0 + 3600);
        // the next request the same day is refused with the numbers
        let e = b.request(&s, "alice", &[], "win11", T0 + 3700).unwrap_err();
        assert_eq!(
            e,
            Refusal::DayQuota {
                used: 3600,
                limit: 3600
            }
        );
        assert!(e.to_string().contains("1h 00m of 1h 00m"));
        // the day after, it is allowed again
        assert!(b.request(&s, "alice", &[], "win11", T0 + 86_400).is_ok());
    }

    #[test]
    fn monthly_quota_spans_days() {
        let mut b = book();
        let mut s = st();
        s.default_quota.max_secs_per_month = 7200;
        // two finished 1 h sessions on different days
        for (i, day) in [0i64, 1].iter().enumerate() {
            let start = T0 + day * 86_400;
            let r = b.request(&s, "alice", &[], "win11", start).unwrap();
            b.add_user_vm(UserVm {
                user: "alice".into(),
                template: "win11".into(),
                vm_id: "v".into(),
                created: start,
            });
            b.mark_starting(&r.id, "v", "n1", "g", vec![], start);
            b.mark_active(&r.id, "n1", start);
            b.begin_end(&r.id, "user", start + 3600);
            b.mark_ended(&r.id, start + 3600);
            let _ = i;
        }
        let u = b.usage("alice", T0 + 2 * 86_400);
        assert_eq!(u.month_secs, 7200);
        assert_eq!(u.day_secs, 0);
        assert!(matches!(
            b.request(&s, "alice", &[], "win11", T0 + 2 * 86_400),
            Err(Refusal::MonthQuota { .. })
        ));
    }

    #[test]
    fn idle_timeout_warns_then_stops_and_input_resets_it() {
        let mut b = book();
        let mut s = st();
        s.idle_timeout_secs = 600;
        s.idle_warning_secs = 60;
        let id = play(&mut b, "alice", T0); // active at T0+30, last_active T0+30
        b.observe_activity("vm-alice", 5, T0 + 40); // first sight: baseline, no activity
        assert_eq!(b.session(&id).unwrap().last_active, Some(T0 + 30));
        assert!(b.due_warnings(&s, T0 + 500).is_empty());
        let w = b.due_warnings(&s, T0 + 590);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].1.why, "idle");
        assert!(b.due_warnings(&s, T0 + 595).is_empty(), "warned once");
        // the user touches the keyboard: counter moves, clock and warning reset
        b.observe_activity("vm-alice", 9, T0 + 600);
        assert_eq!(b.session(&id).unwrap().last_active, Some(T0 + 600));
        assert!(!b.session(&id).unwrap().warned);
        assert!(b.due_stops(&s, T0 + 1199).is_empty());
        assert_eq!(b.due_stops(&s, T0 + 1200)[0].reason, "idle");
        // 0 = never
        s.idle_timeout_secs = 0;
        s.idle_warning_secs = 0;
        assert!(b.due_stops(&s, T0 + 100_000).is_empty());
    }

    #[test]
    fn time_limit_comes_from_the_quota_or_the_pool() {
        let mut b = book();
        let mut s = st();
        s.idle_timeout_secs = 0;
        s.idle_warning_secs = 0;
        s.max_session_secs = 7200;
        let id = play(&mut b, "alice", T0);
        assert_eq!(b.ends_at(&s, &id, T0 + 100).unwrap().at, T0 + 7200);
        s.user_quotas.insert(
            "alice".into(),
            PoolQuota {
                max_session_secs: 1800,
                ..Default::default()
            },
        );
        assert_eq!(b.ends_at(&s, &id, T0 + 100).unwrap().at, T0 + 1800);
        assert_eq!(b.due_stops(&s, T0 + 1800)[0].reason, "time_limit");
    }

    #[test]
    fn queued_requests_expire_and_failures_end_the_session() {
        let mut b = book();
        let mut s = st();
        s.queue_wait_secs = 100;
        let a = b.request(&s, "a", &[], "win11", T0).unwrap();
        let c = b.request(&s, "c", &[], "win11", T0 + 60).unwrap();
        let gone = b.expire_queue(&s, T0 + 120);
        assert_eq!(gone, vec![a.id.clone()]);
        assert_eq!(
            b.session(&a.id).unwrap().end_reason.as_deref(),
            Some("queue_timeout")
        );
        assert_eq!(b.queue_position(&c.id), Some(1));
        b.add_user_vm(UserVm {
            user: "c".into(),
            template: "win11".into(),
            vm_id: "v".into(),
            created: T0,
        });
        b.mark_starting(&c.id, "v", "n1", "g", vec![], T0 + 130);
        b.mark_failed(&c.id, "no GPU", T0 + 131);
        let x = b.session(&c.id).unwrap();
        assert_eq!(x.state, SessionState::Ended);
        assert_eq!(x.end_reason.as_deref(), Some("failed: no GPU"));
        // queue wait 0 = forever
        s.queue_wait_secs = 0;
        b.request(&s, "d", &[], "win11", T0).unwrap();
        assert!(b.expire_queue(&s, T0 + 1_000_000).is_empty());
    }

    #[test]
    fn start_timeout_and_requeue_keep_the_place() {
        let mut b = book();
        let s = st();
        let a = b.request(&s, "a", &[], "win11", T0).unwrap();
        let c = b.request(&s, "c", &[], "win11", T0 + 5).unwrap();
        b.add_user_vm(UserVm {
            user: "a".into(),
            template: "win11".into(),
            vm_id: "v".into(),
            created: T0,
        });
        b.mark_starting(&a.id, "v", "n1", "g", vec![], T0 + 10);
        assert!(b.start_timeouts(&s, T0 + 100).is_empty());
        assert_eq!(b.start_timeouts(&s, T0 + 10 + 300), vec![a.id.clone()]);
        assert!(b.requeue(&a.id));
        assert_eq!(
            b.queue_position(&a.id),
            Some(1),
            "keeps its place ahead of c"
        );
        assert_eq!(b.queue_position(&c.id), Some(2));
        assert_eq!(b.session(&a.id).unwrap().gpu, None);
    }

    #[test]
    fn a_vm_still_stopping_blocks_the_next_start_of_the_same_vm() {
        let mut b = book();
        let s = st();
        let first = play(&mut b, "alice", T0);
        b.begin_end(&first, "idle", T0 + 100);
        // alice asks again while her VM shuts down: queued, not offered yet
        let r = b.request(&s, "alice", &[], "win11", T0 + 110).unwrap();
        assert_ne!(r.id, first);
        assert_eq!(r.vm_id, "vm-alice", "reuses her VM");
        assert!(b.next_to_start(&s, T0 + 115).is_empty());
        b.mark_ended(&first, T0 + 120);
        assert_eq!(b.next_to_start(&s, T0 + 131)[0].id, r.id);
    }

    #[test]
    fn follow_vm_updates_node_gpu_and_warnings() {
        let mut b = book();
        let id = play(&mut b, "alice", T0);
        b.follow_vm(
            "vm-alice",
            "n2",
            Some("0000:03:00.0"),
            vec!["stand-in".into()],
        );
        let s = b.session(&id).unwrap();
        assert_eq!(s.node.as_deref(), Some("n2"));
        assert_eq!(s.gpu.as_deref(), Some("0000:03:00.0"));
        assert_eq!(s.warnings, vec!["stand-in".to_string()]);
    }

    #[test]
    fn prune_keeps_recent_history_and_open_sessions() {
        let mut b = book();
        let mut s = st();
        s.history_days = 10;
        let old = play(&mut b, "alice", T0);
        b.end(&old, "user", T0 + 100);
        b.begin_end(&old, "user", T0 + 100);
        b.mark_ended(&old, T0 + 100);
        let now = T0 + 11 * 86_400;
        let open = play(&mut b, "bob", now);
        assert_eq!(b.prune(&s, now), 1);
        assert!(b.session(&old).is_none());
        assert!(b.session(&open).is_some());
    }

    #[test]
    fn peer_snapshot_with_a_higher_version_wins() {
        let mut a = book();
        let mut b = book();
        play(&mut b, "alice", T0);
        assert!(a.adopt(b.clone()));
        assert_eq!(a.sessions.len(), 1);
        assert!(!a.adopt(b), "same version is not newer");
        let j = serde_json::to_string(&a).unwrap();
        let back: PoolBook = serde_json::from_str(&j).unwrap();
        assert_eq!(back.sessions, a.sessions);
    }

    #[test]
    fn reset_times_are_the_next_utc_midnight_and_month() {
        // 2027-01-15 08:00 UTC
        let (d, m) = PoolBook::resets(T0);
        assert_eq!(d, T0 - 8 * 3600 + 86_400);
        let feb1 = Utc
            .with_ymd_and_hms(2027, 2, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(m, feb1);
        let dec = Utc
            .with_ymd_and_hms(2027, 12, 20, 1, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(
            PoolBook::resets(dec).1,
            Utc.with_ymd_and_hms(2028, 1, 1, 0, 0, 0)
                .unwrap()
                .timestamp()
        );
    }

    #[test]
    fn removing_a_template_in_use_is_refused() {
        let mut b = book();
        b.request(&st(), "a", &[], "win11", T0).unwrap();
        assert!(b
            .remove_template("win11")
            .unwrap_err()
            .contains("open sessions"));
        let id = b.sessions[0].id.clone();
        b.end(&id, "admin", T0);
        b.remove_template("win11").unwrap();
        assert!(b.remove_template("win11").is_err());
    }
}
