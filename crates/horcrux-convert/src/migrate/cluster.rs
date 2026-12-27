//! Clusters: one node after the other, a mixed cluster works meanwhile, guests that must stay on a server node move away first.
//! This is the plan (pure, read-only, tested on synthetic clusters). The moves themselves use the existing node maintenance
//! (docs/NODE-MAINTENANCE.md). A real multi-node run is NOT covered by any test yet.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    /// `server` or `occlumency` (a migrated node)
    pub role: String,
    pub votes: u32,
    /// Guests on this node that must stay on a server node (containers, two NICs, owner said keep-server).
    #[serde(default)]
    pub server_only_guests: Vec<String>,
    /// Guests with a passed-through device: cannot move to or from a migrated node.
    #[serde(default)]
    pub passthrough_guests: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub node: String,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub refused: Vec<String>,
}

/// Quorum is a strict majority of all votes. Taking one node away must leave one.
pub fn quorum_margin_without(nodes: &[Node], away: &str) -> i64 {
    let total: i64 = nodes.iter().map(|n| n.votes as i64).sum();
    let left: i64 = nodes
        .iter()
        .filter(|n| n.name != away)
        .map(|n| n.votes as i64)
        .sum();
    left - (total / 2 + 1)
}

/// Order: nodes with the fewest server-only guests first; never two nodes at once; refuse a node whose absence breaks quorum
/// or whose server-only guests have no other server node to go to.
pub fn plan(nodes: &[Node]) -> Plan {
    let mut order: Vec<&Node> = nodes.iter().filter(|n| n.role == "server").collect();
    order.sort_by_key(|n| (n.server_only_guests.len(), n.name.clone()));
    let mut steps = vec![];
    let mut refused = vec![];
    let server_nodes = nodes.iter().filter(|n| n.role == "server").count();
    for n in order {
        if quorum_margin_without(nodes, &n.name) < 0 {
            refused.push(format!(
                "{}: without it the cluster would lose quorum",
                n.name
            ));
            continue;
        }
        if !n.server_only_guests.is_empty() && server_nodes < 2 {
            refused.push(format!(
                "{}: {} guest(s) must stay on a server node and no other server node is left",
                n.name,
                n.server_only_guests.len()
            ));
            continue;
        }
        let mut a = vec![];
        if !n.server_only_guests.is_empty() || !n.passthrough_guests.is_empty() {
            a.push(format!(
                "move away first: {}",
                n.server_only_guests
                    .iter()
                    .chain(n.passthrough_guests.iter())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        a.push("check, start, confirm; wait until the node is back and in quorum".into());
        steps.push(Step {
            node: n.name.clone(),
            actions: a,
        });
    }
    Plan { steps, refused }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(name: &str, role: &str, only: &[&str]) -> Node {
        Node {
            name: name.into(),
            role: role.into(),
            votes: 1,
            server_only_guests: only.iter().map(|s| s.to_string()).collect(),
            passthrough_guests: vec![],
        }
    }

    #[test]
    fn one_after_the_other_fewest_server_only_guests_first() {
        let p = plan(&[
            n("a", "server", &["x", "y"]),
            n("b", "server", &[]),
            n("c", "server", &["z"]),
        ]);
        assert_eq!(
            p.steps.iter().map(|s| s.node.as_str()).collect::<Vec<_>>(),
            ["b", "c", "a"]
        );
        assert!(p.steps[1].actions[0].starts_with("move away first: z"));
        assert!(p.refused.is_empty());
    }

    #[test]
    fn quorum_and_lone_server_are_refused_and_migrated_nodes_are_skipped() {
        // two nodes: either one away leaves 1 of 2 votes, which is no majority
        let p = plan(&[n("a", "server", &[]), n("b", "server", &[])]);
        assert!(p.steps.is_empty() && p.refused.len() == 2, "{p:?}");
        let p = plan(&[
            n("a", "occlumency", &[]),
            n("b", "server", &[]),
            n("c", "server", &[]),
        ]);
        assert_eq!(p.steps.len(), 2);
        // single server node with server-only guests: nowhere to go
        let mut solo = n("a", "server", &["g"]);
        solo.votes = 3;
        let p = plan(&[solo, n("b", "occlumency", &[])]);
        assert_eq!(p.refused.len(), 1, "{p:?}");
    }
}
