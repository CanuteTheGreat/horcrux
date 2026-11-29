//! GPU placement for the cluster (docs/design/gaming-vm.md section 11).
//!
//! A node advertises its GPUs ([`NodeGpus`]); a VM that needs GPUs
//! ([`GpuWant`], the cards it runs with now) is placed only on a node that has
//! a free compatible card for every one of them. The same model is always
//! preferred; another model is accepted only as far as the pool's
//! [`GpuCompat`] policy allows and always with a warning. Pure functions, no
//! I/O.
use horcrux_common::gpu_pool::{GpuAdvert, GpuCompat, GpuWant, NodeGpus};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Reads this host's GPUs (registered by horcrux-api at startup: the PCI
/// scan lives in horcrux-vm, which this crate does not depend on).
pub type GpuProvider = Box<dyn Fn() -> Vec<GpuAdvert> + Send + Sync>;

static PROVIDER: OnceLock<GpuProvider> = OnceLock::new();
/// PCI address -> id of the running VM that holds it.
static HELD: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

pub fn set_local_gpu_provider(f: GpuProvider) {
    let _ = PROVIDER.set(f);
}

/// Record which running VM holds which PCI address (the caller refreshes this
/// every few seconds from the VM list).
pub fn set_held(map: HashMap<String, String>) {
    if let Ok(mut h) = HELD.lock() {
        *h = Some(map);
    }
}

/// This host's GPUs with `used_by` filled in.
pub fn local_gpus() -> Vec<GpuAdvert> {
    let Some(p) = PROVIDER.get() else {
        return Vec::new();
    };
    let held = HELD.lock().ok().and_then(|h| h.clone()).unwrap_or_default();
    mark_held(p(), &held)
}

/// `used_by` for every card whose address or group function is in `held`.
pub fn mark_held(mut gpus: Vec<GpuAdvert>, held: &HashMap<String, String>) -> Vec<GpuAdvert> {
    for g in &mut gpus {
        g.used_by = std::iter::once(&g.address)
            .chain(g.functions.iter())
            .find_map(|a| held.get(&a.to_ascii_lowercase()).cloned());
    }
    gpus
}

/// How close a card is to the one asked for (smaller = better).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Same vendor:device model.
    Exact,
    /// Another model of the same vendor.
    Vendor,
    /// Another vendor.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacePolicy {
    pub compat: GpuCompat,
    /// Hard floor for video memory (MiB); cards with unknown memory pass.
    pub min_vram_mb: u64,
    /// Offer cards that drive their node's only screen even to VMs that
    /// did not allow display loss.
    pub offer_single_gpu: bool,
}

impl Default for PlacePolicy {
    fn default() -> Self {
        Self {
            compat: GpuCompat::SameVendor,
            min_vram_mb: 0,
            offer_single_gpu: false,
        }
    }
}

/// One GPU chosen for one wish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    /// Index into the wishes.
    pub want: usize,
    pub gpu: GpuAdvert,
    pub tier: Tier,
}

/// A node that can host the VM, with the cards it would give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub node: String,
    pub picks: Vec<Pick>,
    /// Shown to the user and logged; empty when every card is the same model.
    pub warnings: Vec<String>,
}

impl Candidate {
    /// The worst tier among the picks (`Exact` when there are none).
    pub fn worst(&self) -> Tier {
        self.picks
            .iter()
            .map(|p| p.tier)
            .max()
            .unwrap_or(Tier::Exact)
    }
}

/// Why a node cannot host the VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub node: String,
    pub reason: String,
}

fn tier_of(g: &GpuAdvert, w: &GpuWant, compat: GpuCompat) -> Option<Tier> {
    if g.same_model(&w.vendor_id, &w.device_id) {
        Some(Tier::Exact)
    } else if g.vendor_id.eq_ignore_ascii_case(&w.vendor_id) {
        compat
            .allows(&w.vendor_id, &g.vendor_id)
            .then_some(Tier::Vendor)
    } else {
        compat
            .allows(&w.vendor_id, &g.vendor_id)
            .then_some(Tier::Other)
    }
}

fn label(g: &GpuAdvert) -> String {
    if g.model.is_empty() {
        format!("{}:{}", g.vendor_id, g.device_id)
    } else {
        g.model.clone()
    }
}

fn want_label(w: &GpuWant) -> String {
    if w.model.is_empty() {
        format!("{}:{}", w.vendor_id, w.device_id)
    } else {
        w.model.clone()
    }
}

/// Choose a card of `node` for every wish, or say why not.
pub fn pick_on_node(
    node: &NodeGpus,
    wants: &[GpuWant],
    policy: &PlacePolicy,
) -> Result<Vec<Pick>, String> {
    if !node.online {
        return Err("the node is offline".into());
    }
    let mut used = vec![false; node.gpus.len()];
    let mut picks: Vec<Option<Pick>> = vec![None; wants.len()];
    let floor_ok = |g: &GpuAdvert| match g.vram_mb {
        Some(v) => v >= policy.min_vram_mb,
        None => true,
    };
    // Best tier first, so a wish that only fits the same model is never
    // starved by an earlier wish that would also have taken another card.
    for tier in [Tier::Exact, Tier::Vendor, Tier::Other] {
        for (wi, w) in wants.iter().enumerate() {
            if picks[wi].is_some() {
                continue;
            }
            let allow_single = w.allow_single_gpu || policy.offer_single_gpu;
            // Among the right-tier cards take the one whose memory is the
            // closest fit at or above the wish; unknown memory last.
            let best = node
                .gpus
                .iter()
                .enumerate()
                .filter(|(i, g)| {
                    !used[*i]
                        && g.is_free(allow_single)
                        && floor_ok(g)
                        && tier_of(g, w, policy.compat) == Some(tier)
                })
                .min_by_key(|(_, g)| match (g.vram_mb, w.vram_mb) {
                    (Some(have), Some(want)) if have >= want => (0, have - want),
                    (Some(have), Some(want)) => (1, want - have),
                    (Some(_), None) => (0, 0),
                    (None, _) => (2, 0),
                })
                .map(|(i, _)| i);
            if let Some(i) = best {
                used[i] = true;
                picks[wi] = Some(Pick {
                    want: wi,
                    gpu: node.gpus[i].clone(),
                    tier,
                });
            }
        }
    }
    if let Some(wi) = picks.iter().position(|p| p.is_none()) {
        let w = &wants[wi];
        let same_vendor: Vec<&GpuAdvert> = node
            .gpus
            .iter()
            .filter(|g| g.vendor_id.eq_ignore_ascii_case(&w.vendor_id))
            .collect();
        let held: Vec<String> = node
            .gpus
            .iter()
            .filter_map(|g| {
                g.used_by
                    .as_ref()
                    .map(|v| format!("{} used by {v}", label(g)))
            })
            .collect();
        let why = if node.gpus.is_empty() {
            "the node has no GPU".to_string()
        } else if policy.compat == GpuCompat::Exact
            && node
                .gpus
                .iter()
                .all(|g| !g.same_model(&w.vendor_id, &w.device_id))
        {
            format!(
                "no {} and the pool only accepts the same model",
                want_label(w)
            )
        } else if policy.compat != GpuCompat::Any && same_vendor.is_empty() {
            format!(
                "no {} GPU",
                horcrux_common::gpu_pool::vendor_family(&w.vendor_id)
            )
        } else if !held.is_empty() {
            format!("no free compatible GPU ({})", held.join(", "))
        } else {
            "no free compatible GPU (blocked, display-owning or below the memory floor)".into()
        };
        return Err(why);
    }
    Ok(picks.into_iter().flatten().collect())
}

/// The warnings for a set of picks.
pub fn warnings_for(picks: &[Pick], wants: &[GpuWant]) -> Vec<String> {
    let mut out = Vec::new();
    for p in picks {
        let w = &wants[p.want];
        match p.tier {
            Tier::Exact => {}
            Tier::Vendor => out.push(format!(
                "{} stands in for {}: a different model of the same vendor. Windows loads that card's driver when the VM starts; the first start can take a moment longer and a game may ask for a restart",
                label(&p.gpu),
                want_label(w)
            )),
            Tier::Other => out.push(format!(
                "{} stands in for {}: a different vendor. The guest needs that vendor's driver (install it once, then it stays); expect a reboot of the guest and a re-setup of GPU settings",
                label(&p.gpu),
                want_label(w)
            )),
        }
        if let (Some(have), Some(want)) = (p.gpu.vram_mb, w.vram_mb) {
            if have < want {
                out.push(format!(
                    "{} has {} MiB of video memory, {} MiB less than {}: settings that fitted before may no longer",
                    label(&p.gpu),
                    have,
                    want - have,
                    want_label(w)
                ));
            }
        }
    }
    out
}

/// Rank every node that can host the VM: the best tier first, then
/// `prefer` (the VM's preferred node), then the node with the most free
/// cards left (spread), then name. `exclude` nodes are skipped (the node
/// that just failed). Returns the ranked candidates and the reason for every
/// node that was left out.
pub fn rank(
    nodes: &[NodeGpus],
    wants: &[GpuWant],
    policy: &PlacePolicy,
    prefer: Option<&str>,
    exclude: &[&str],
) -> (Vec<Candidate>, Vec<Rejection>) {
    let mut ok = Vec::new();
    let mut no = Vec::new();
    for n in nodes {
        if exclude.contains(&n.node.as_str()) {
            continue;
        }
        match pick_on_node(n, wants, policy) {
            Ok(picks) => {
                let warnings = warnings_for(&picks, wants);
                let free_left = n
                    .gpus
                    .iter()
                    .filter(|g| g.is_free(true))
                    .count()
                    .saturating_sub(picks.len());
                ok.push((
                    Candidate {
                        node: n.node.clone(),
                        picks,
                        warnings,
                    },
                    free_left,
                ));
            }
            Err(reason) => no.push(Rejection {
                node: n.node.clone(),
                reason,
            }),
        }
    }
    ok.sort_by(|(a, fa), (b, fb)| {
        a.worst()
            .cmp(&b.worst())
            .then_with(|| (prefer != Some(a.node.as_str())).cmp(&(prefer != Some(b.node.as_str()))))
            .then_with(|| fb.cmp(fa))
            .then_with(|| a.node.cmp(&b.node))
    });
    (ok.into_iter().map(|(c, _)| c).collect(), no)
}

/// The best node, or the reasons there is none.
pub fn place(
    nodes: &[NodeGpus],
    wants: &[GpuWant],
    policy: &PlacePolicy,
    prefer: Option<&str>,
    exclude: &[&str],
) -> Result<Candidate, Vec<Rejection>> {
    let (mut ok, no) = rank(nodes, wants, policy, prefer, exclude);
    if ok.is_empty() {
        return Err(no);
    }
    Ok(ok.remove(0))
}

/// A one-line explanation of a failed placement for the UI.
pub fn explain(no: &[Rejection]) -> String {
    if no.is_empty() {
        return "no node in the cluster has a GPU".into();
    }
    no.iter()
        .map(|r| format!("{}: {}", r.node, r.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(addr: &str, vendor: &str, device: &str, vram: u64) -> GpuAdvert {
        GpuAdvert {
            address: addr.into(),
            vendor_id: vendor.into(),
            device_id: device.into(),
            model: format!("{vendor}:{device}"),
            vram_mb: Some(vram),
            verdict: "ready".into(),
            ..Default::default()
        }
    }

    fn node(name: &str, gpus: Vec<GpuAdvert>) -> NodeGpus {
        NodeGpus {
            node: name.into(),
            online: true,
            gpus,
        }
    }

    fn want(vendor: &str, device: &str, vram: u64) -> GpuWant {
        GpuWant {
            vendor_id: vendor.into(),
            device_id: device.into(),
            model: format!("{vendor}:{device}"),
            vram_mb: Some(vram),
            allow_single_gpu: false,
            slot: 0,
        }
    }

    #[test]
    fn same_model_beats_everything() {
        let nodes = vec![
            node("a", vec![gpu("0000:01:00.0", "10de", "2786", 12288)]),
            node("b", vec![gpu("0000:01:00.0", "10de", "2204", 24576)]),
        ];
        let c = place(
            &nodes,
            &[want("10de", "2204", 24576)],
            &PlacePolicy::default(),
            None,
            &[],
        )
        .unwrap();
        assert_eq!(c.node, "b");
        assert!(c.warnings.is_empty());
        assert_eq!(c.worst(), Tier::Exact);
    }

    #[test]
    fn another_model_of_the_vendor_is_accepted_with_a_warning() {
        let nodes = vec![node("a", vec![gpu("0000:01:00.0", "10de", "2786", 12288)])];
        let c = place(
            &nodes,
            &[want("10de", "2204", 24576)],
            &PlacePolicy::default(),
            None,
            &[],
        )
        .unwrap();
        assert_eq!(c.worst(), Tier::Vendor);
        assert!(c.warnings.iter().any(|w| w.contains("different model")));
        // less memory than before is its own warning
        assert!(c.warnings.iter().any(|w| w.contains("12288 MiB")));
    }

    #[test]
    fn exact_policy_refuses_another_model() {
        let nodes = vec![node("a", vec![gpu("0000:01:00.0", "10de", "2786", 12288)])];
        let p = PlacePolicy {
            compat: GpuCompat::Exact,
            ..Default::default()
        };
        let no = place(&nodes, &[want("10de", "2204", 0)], &p, None, &[]).unwrap_err();
        assert!(
            no[0].reason.contains("only accepts the same model"),
            "{no:?}"
        );
    }

    #[test]
    fn other_vendor_needs_the_any_policy() {
        let nodes = vec![node("a", vec![gpu("0000:03:00.0", "1002", "73bf", 16384)])];
        let w = [want("10de", "2204", 0)];
        assert!(place(&nodes, &w, &PlacePolicy::default(), None, &[]).is_err());
        let p = PlacePolicy {
            compat: GpuCompat::Any,
            ..Default::default()
        };
        let c = place(&nodes, &w, &p, None, &[]).unwrap();
        assert_eq!(c.worst(), Tier::Other);
        assert!(c.warnings[0].contains("different vendor"));
    }

    #[test]
    fn busy_cards_are_not_offered() {
        let mut g = gpu("0000:01:00.0", "10de", "2204", 24576);
        g.used_by = Some("vm7".into());
        let nodes = vec![node("a", vec![g])];
        let no = place(
            &nodes,
            &[want("10de", "2204", 0)],
            &PlacePolicy::default(),
            None,
            &[],
        )
        .unwrap_err();
        assert!(no[0].reason.contains("used by vm7"), "{no:?}");
    }

    #[test]
    fn display_cards_need_consent() {
        let mut g = gpu("0000:01:00.0", "10de", "2204", 24576);
        g.single_gpu = true;
        let nodes = vec![node("a", vec![g])];
        let mut w = want("10de", "2204", 0);
        assert!(place(&nodes, &[w.clone()], &PlacePolicy::default(), None, &[]).is_err());
        w.allow_single_gpu = true;
        assert!(place(&nodes, &[w.clone()], &PlacePolicy::default(), None, &[]).is_ok());
        w.allow_single_gpu = false;
        let p = PlacePolicy {
            offer_single_gpu: true,
            ..Default::default()
        };
        assert!(place(&nodes, &[w], &p, None, &[]).is_ok());
    }

    #[test]
    fn two_wishes_need_two_cards() {
        let nodes = vec![
            node("a", vec![gpu("0000:01:00.0", "10de", "2204", 24576)]),
            node(
                "b",
                vec![
                    gpu("0000:01:00.0", "10de", "2204", 24576),
                    gpu("0000:02:00.0", "10de", "2204", 24576),
                ],
            ),
        ];
        let w = [want("10de", "2204", 0), want("10de", "2204", 0)];
        let c = place(&nodes, &w, &PlacePolicy::default(), None, &[]).unwrap();
        assert_eq!(c.node, "b");
        assert_eq!(c.picks.len(), 2);
        assert_ne!(c.picks[0].gpu.address, c.picks[1].gpu.address);
    }

    #[test]
    fn exact_wish_is_not_starved_by_an_earlier_flexible_one() {
        // wish 0 wants a 2786, wish 1 wants a 2204; the node has a 2204 and a
        // 2786: each must get its own model, not wish 0 taking the 2204.
        let nodes = vec![node(
            "a",
            vec![
                gpu("0000:01:00.0", "10de", "2204", 24576),
                gpu("0000:02:00.0", "10de", "2786", 12288),
            ],
        )];
        let w = [want("10de", "2786", 0), want("10de", "2204", 0)];
        let c = place(&nodes, &w, &PlacePolicy::default(), None, &[]).unwrap();
        assert_eq!(c.worst(), Tier::Exact);
        assert_eq!(
            c.picks.iter().find(|p| p.want == 0).unwrap().gpu.device_id,
            "2786"
        );
    }

    #[test]
    fn exact_node_beats_preferred_node_with_a_stand_in() {
        let nodes = vec![
            node("a", vec![gpu("0000:01:00.0", "10de", "2786", 12288)]),
            node("z", vec![gpu("0000:01:00.0", "10de", "2204", 24576)]),
        ];
        let c = place(
            &nodes,
            &[want("10de", "2204", 0)],
            &PlacePolicy::default(),
            Some("a"),
            &[],
        )
        .unwrap();
        assert_eq!(c.node, "z");
    }

    #[test]
    fn preferred_node_wins_a_tie_and_the_failed_node_is_skipped() {
        let nodes = vec![
            node("a", vec![gpu("0000:01:00.0", "10de", "2204", 24576)]),
            node("b", vec![gpu("0000:01:00.0", "10de", "2204", 24576)]),
        ];
        let w = [want("10de", "2204", 0)];
        assert_eq!(
            place(&nodes, &w, &PlacePolicy::default(), None, &[])
                .unwrap()
                .node,
            "a"
        );
        assert_eq!(
            place(&nodes, &w, &PlacePolicy::default(), Some("b"), &[])
                .unwrap()
                .node,
            "b"
        );
        assert_eq!(
            place(&nodes, &w, &PlacePolicy::default(), Some("b"), &["b"])
                .unwrap()
                .node,
            "a"
        );
    }

    #[test]
    fn spread_prefers_the_node_with_more_free_cards() {
        let nodes = vec![
            node("a", vec![gpu("0000:01:00.0", "10de", "2204", 24576)]),
            node(
                "b",
                vec![
                    gpu("0000:01:00.0", "10de", "2204", 24576),
                    gpu("0000:02:00.0", "10de", "2204", 24576),
                ],
            ),
        ];
        let c = place(
            &nodes,
            &[want("10de", "2204", 0)],
            &PlacePolicy::default(),
            None,
            &[],
        )
        .unwrap();
        assert_eq!(c.node, "b");
    }

    #[test]
    fn offline_nodes_and_the_memory_floor() {
        let mut n = node("a", vec![gpu("0000:01:00.0", "10de", "2204", 4096)]);
        let p = PlacePolicy {
            min_vram_mb: 8192,
            ..Default::default()
        };
        assert!(place(&[n.clone()], &[want("10de", "2204", 0)], &p, None, &[]).is_err());
        n.gpus[0].vram_mb = None; // unknown memory passes the floor
        assert!(place(&[n.clone()], &[want("10de", "2204", 0)], &p, None, &[]).is_ok());
        n.online = false;
        let no = place(&[n], &[want("10de", "2204", 0)], &p, None, &[]).unwrap_err();
        assert!(no[0].reason.contains("offline"));
    }

    #[test]
    fn closest_memory_fit_is_taken() {
        let nodes = vec![node(
            "a",
            vec![
                gpu("0000:01:00.0", "10de", "2204", 24576),
                gpu("0000:02:00.0", "10de", "2204", 12288),
            ],
        )];
        let c = place(
            &nodes,
            &[want("10de", "2204", 10000)],
            &PlacePolicy::default(),
            None,
            &[],
        )
        .unwrap();
        assert_eq!(c.picks[0].gpu.address, "0000:02:00.0");
    }

    #[test]
    fn explain_names_every_node() {
        let s = explain(&[
            Rejection {
                node: "a".into(),
                reason: "x".into(),
            },
            Rejection {
                node: "b".into(),
                reason: "y".into(),
            },
        ]);
        assert_eq!(s, "a: x; b: y");
        assert!(explain(&[]).contains("has a GPU"));
    }

    #[test]
    fn held_marks_cards_through_any_group_function() {
        let mut g = gpu("0000:01:00.0", "10de", "2204", 24576);
        g.functions = vec!["0000:01:00.0".into(), "0000:01:00.1".into()];
        let h: HashMap<String, String> = [("0000:01:00.1".to_string(), "vm9".to_string())].into();
        let out = mark_held(vec![g.clone(), gpu("0000:02:00.0", "10de", "2204", 1)], &h);
        assert_eq!(out[0].used_by.as_deref(), Some("vm9"));
        assert_eq!(out[1].used_by, None);
        assert!(!out[0].is_free(true));
    }
}
