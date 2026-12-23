//! One power action at a time per guest, and a truthful description of what
//! it is doing right now.
//!
//! Start, shut down, stop (force off), reboot, reset, pause and resume all
//! take a [`PowerGuard`] for the guest first. A second request while the
//! first is still running is refused with a message naming the running
//! action and how long it still waits, except Force off, which cancels a
//! shutdown or reboot that waits for the guest (the whole point of the
//! button) and then runs. Without this, a Stop clicked during a Reboot's wait
//! killed the process, reported "stopped", and the Reboot then saw the
//! process gone and started it again.
//!
//! The guard also feeds `GET /api/vms/:id/power` (and the container twin),
//! which the UI polls to show "waiting for the guest, 25 s left".

use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerKind {
    Start,
    Shutdown,
    Stop,
    Reboot,
    Reset,
    Pause,
    Resume,
}

impl PowerKind {
    /// What the user called it.
    pub fn label(self) -> &'static str {
        match self {
            PowerKind::Start => "Start",
            PowerKind::Shutdown => "Shut down",
            PowerKind::Stop => "Force off",
            PowerKind::Reboot => "Reboot",
            PowerKind::Reset => "Reset",
            PowerKind::Pause => "Pause",
            PowerKind::Resume => "Resume",
        }
    }

    /// Actions that wait for the guest to cooperate: Force off may cancel them.
    pub fn waits_for_guest(self) -> bool {
        matches!(self, PowerKind::Shutdown | PowerKind::Reboot)
    }
}

/// What a power action is doing right now (the `/power` endpoint's answer).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PowerStatus {
    pub kind: PowerKind,
    /// "Reboot", "Shut down", ... as shown to the user.
    pub label: String,
    /// One sentence: "waiting for the guest to power off, 25 s left".
    pub phase: String,
    pub elapsed_secs: u64,
    /// Seconds until the wait for the guest ends (None: not a timed wait).
    pub seconds_left: Option<u64>,
    /// Force off is available (and cancels this action).
    pub can_force_off: bool,
}

#[cfg(not(target_arch = "wasm32"))]
mod registry {
    use super::*;
    use crate::Error;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct Entry {
        kind: PowerKind,
        token: u64,
        started: Instant,
        deadline: Option<Instant>,
        phase: String,
        cancel: Arc<AtomicBool>,
    }

    impl Entry {
        fn status(&self) -> PowerStatus {
            let seconds_left = self
                .deadline
                .map(|d| d.saturating_duration_since(Instant::now()).as_secs());
            let phase = match seconds_left {
                Some(s) => format!("{}, {s} s left", self.phase),
                None => self.phase.clone(),
            };
            PowerStatus {
                kind: self.kind,
                label: self.kind.label().to_string(),
                phase,
                elapsed_secs: self.started.elapsed().as_secs(),
                seconds_left,
                can_force_off: self.kind.waits_for_guest(),
            }
        }
    }

    /// The registry; cheap to clone (shared).
    #[derive(Clone, Default)]
    pub struct PowerOps {
        inner: Arc<Mutex<HashMap<String, Entry>>>,
        next: Arc<AtomicU64>,
    }

    /// Held for the whole power action; dropping it frees the guest.
    pub struct PowerGuard {
        ops: PowerOps,
        id: String,
        token: u64,
        cancel: Arc<AtomicBool>,
    }

    impl PowerGuard {
        /// Say what is happening now; `wait` = how long this phase may last.
        pub fn phase(&self, text: &str, wait: Option<Duration>) {
            if let Some(e) = self.ops.lock().get_mut(&self.id) {
                if e.token == self.token {
                    e.phase = text.to_string();
                    e.deadline = wait.map(|w| Instant::now() + w);
                }
            }
        }

        /// Force off was asked while this action waited for the guest.
        pub fn cancelled(&self) -> bool {
            self.cancel.load(Ordering::SeqCst)
        }
    }

    impl Drop for PowerGuard {
        fn drop(&mut self) {
            let mut m = self.ops.lock();
            if m.get(&self.id).is_some_and(|e| e.token == self.token) {
                m.remove(&self.id);
            }
        }
    }

    impl PowerOps {
        pub fn new() -> Self {
            Self::default()
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
            self.inner.lock().unwrap_or_else(|p| p.into_inner())
        }

        /// The running action of guest `id`, if any.
        pub fn status(&self, id: &str) -> Option<PowerStatus> {
            self.lock().get(id).map(Entry::status)
        }

        /// Take the guest for `kind`. `what` names it in the refusal ("VM 100").
        /// Force off cancels a waiting shutdown/reboot and takes over (it waits
        /// up to 15 s for that action to let go); anything else running makes
        /// this fail with a Conflict that says what is running.
        pub async fn begin(
            &self,
            id: &str,
            kind: PowerKind,
            what: &str,
        ) -> Result<PowerGuard, Error> {
            let give_up = Instant::now() + Duration::from_secs(15);
            loop {
                {
                    let mut m = self.lock();
                    match m.get(id) {
                        None => {
                            let cancel = Arc::new(AtomicBool::new(false));
                            let token = self.next.fetch_add(1, Ordering::SeqCst) + 1;
                            m.insert(
                                id.to_string(),
                                Entry {
                                    kind,
                                    token,
                                    started: Instant::now(),
                                    deadline: None,
                                    phase: "starting".to_string(),
                                    cancel: cancel.clone(),
                                },
                            );
                            return Ok(PowerGuard {
                                ops: self.clone(),
                                id: id.to_string(),
                                token,
                                cancel,
                            });
                        }
                        Some(cur) => {
                            if kind == PowerKind::Stop && cur.kind.waits_for_guest() {
                                cur.cancel.store(true, Ordering::SeqCst);
                            } else {
                                let s = cur.status();
                                let hint = if s.can_force_off {
                                    " Force off cancels it and stops the guest now."
                                } else {
                                    " Try again when it has finished."
                                };
                                return Err(Error::Conflict(format!(
                                    "{what}: {} refused, {} is in progress ({}).{hint}",
                                    kind.label(),
                                    s.label,
                                    s.phase
                                )));
                            }
                        }
                    }
                }
                if Instant::now() >= give_up {
                    return Err(Error::Conflict(format!(
                        "{what}: Force off could not take over, the running action did not let go within 15 s"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub use registry::{PowerGuard, PowerOps};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn second_action_is_refused_with_the_reason() {
        let ops = PowerOps::new();
        let g = ops.begin("a", PowerKind::Reboot, "VM a").await.unwrap();
        g.phase(
            "waiting for the guest to power off",
            Some(Duration::from_secs(30)),
        );
        let e = ops
            .begin("a", PowerKind::Start, "VM a")
            .await
            .err()
            .unwrap();
        let m = e.to_string();
        assert!(m.contains("Reboot is in progress"), "{m}");
        assert!(m.contains("waiting for the guest"), "{m}");
        assert!(m.contains("Force off"), "{m}");
        // another guest is unaffected
        ops.begin("b", PowerKind::Start, "VM b").await.unwrap();
        drop(g);
        ops.begin("a", PowerKind::Start, "VM a").await.unwrap();
    }

    #[tokio::test]
    async fn force_off_cancels_a_waiting_reboot_and_takes_over() {
        let ops = PowerOps::new();
        let g = ops.begin("a", PowerKind::Reboot, "VM a").await.unwrap();
        let o2 = ops.clone();
        let t = tokio::spawn(async move { o2.begin("a", PowerKind::Stop, "VM a").await.is_ok() });
        for _ in 0..50 {
            if g.cancelled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(g.cancelled());
        drop(g);
        assert!(t.await.unwrap());
    }

    #[tokio::test]
    async fn force_off_does_not_cancel_a_start_or_another_stop() {
        let ops = PowerOps::new();
        let _g = ops.begin("a", PowerKind::Start, "VM a").await.unwrap();
        assert!(ops.begin("a", PowerKind::Stop, "VM a").await.is_err());
    }
}
