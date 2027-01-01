//! Web UI, bottom layer: the API client (`api`), shared components and helpers. No page lives here, so every other
//! UI crate depends on this one and this one on none of them. horcrux-ui re-exports these modules under their old paths.
pub mod api;
pub mod components;
pub mod features;
pub mod poll;
pub mod titles;
pub mod utils;
pub mod webauthn;
pub mod websocket;

/// Per-owner sequence for overlapping loads. Only the newest completion may publish.
#[derive(Clone, Copy)]
pub struct LoadSeq(leptos::StoredValue<u64>);

impl Default for LoadSeq {
    fn default() -> Self {
        Self(leptos::store_value(0))
    }
}

#[derive(Clone, Copy)]
pub struct LoadTicket(LoadSeq, Option<u64>);

impl LoadSeq {
    pub fn start(self) -> LoadTicket {
        LoadTicket(
            self,
            self.0.try_update_value(|n| {
                *n = n.wrapping_add(1);
                *n
            }),
        )
    }
}

impl LoadTicket {
    pub fn is_current(self) -> bool {
        let Self(seq, generation) = self;
        generation.is_some() && seq.0.try_get_value() == generation
    }
}

/// Stop a unit-returning callback when its reactive owner has gone away.
#[macro_export]
macro_rules! while_mounted {
    ($read:expr) => {
        match $read {
            Some(value) => value,
            None => return,
        }
    };
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn newest_load_only_while_mounted() {
        let runtime = leptos::create_runtime();
        let seq = LoadSeq::default();
        let first = seq.start();
        assert!(first.is_current());
        let second = seq.start();
        assert!(!first.is_current());
        assert!(second.is_current());
        seq.0.dispose();
        assert!(!second.is_current());
        assert!(!seq.start().is_current());
        runtime.dispose();
    }
}
