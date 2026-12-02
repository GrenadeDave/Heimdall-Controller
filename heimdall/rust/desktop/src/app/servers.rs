//! The Servers page: supervisor instances joined with Atlas hosts (L3-05).
//!
//! Each supervised instance is matched to its Atlas host by `atlas_host`
//! (supervisor.toml). An instance without `atlas_host` is matched to a host
//! with the same ID, and the row says so. Atlas hosts with no supervised
//! instance and instances with no host are listed too, so nothing is hidden.
//! Toolkit-free; `slint_main` turns rows into `ServerItem`s.

use crate::app::atlas::{Atlas, UNAVAILABLE};
use crate::app::nodes::{self, Instance};
use crate::app::supervisor::Op;

#[derive(Clone, Debug, PartialEq)]
pub enum Match {
    /// `atlas_host` names this host.
    Mapped,
    /// No `atlas_host`; the node ID equals the host ID.
    SameName,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostView {
    pub id: String,
    pub index: Option<u64>,
    pub sectors: usize,
    pub sim: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub instance: Option<Instance>,
    pub host: Option<(HostView, Match)>,
    /// `atlas_host` names a host the Atlas does not list.
    pub missing_host: Option<String>,
}

pub fn join(instances: &[Instance], atlas: Option<&Atlas>) -> Vec<Server> {
    let hosts: Vec<HostView> = atlas
        .map(|a| {
            a.hosts
                .iter()
                .map(|h| HostView {
                    id: h.id.clone(),
                    index: h.node_index,
                    sectors: a.sectors_owned(&h.id),
                    sim: a.sim_text(&h.id),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut used = vec![false; hosts.len()];
    let mut rows = Vec::new();
    // Explicit mappings first, so a same-name guess never steals a mapped host.
    let mut picks: Vec<Option<(usize, Match)>> = instances
        .iter()
        .map(|i| {
            let id = i.atlas_host.as_deref()?;
            let at = hosts.iter().position(|h| h.id == id)?;
            Some((at, Match::Mapped))
        })
        .collect();
    for (pick, _) in picks.iter().zip(instances) {
        if let Some((at, _)) = pick {
            used[*at] = true;
        }
    }
    for (pick, instance) in picks.iter_mut().zip(instances) {
        if pick.is_none()
            && instance.atlas_host.is_none()
            && let Some(at) = hosts
                .iter()
                .enumerate()
                .position(|(n, h)| !used[n] && h.id == instance.node)
        {
            used[at] = true;
            *pick = Some((at, Match::SameName));
        }
    }
    for (pick, instance) in picks.into_iter().zip(instances) {
        let missing_host = match (&pick, &instance.atlas_host) {
            (None, Some(id)) if atlas.is_some() => Some(id.clone()),
            _ => None,
        };
        rows.push(Server {
            instance: Some(instance.clone()),
            host: pick.map(|(at, how)| (hosts[at].clone(), how)),
            missing_host,
        });
    }
    for (n, host) in hosts.into_iter().enumerate() {
        if !used[n] {
            rows.push(Server {
                instance: None,
                host: Some((host, Match::Mapped)),
                missing_host: None,
            });
        }
    }
    rows
}

/// Which actions make sense in a state. Kill is offered whenever a process exists.
pub fn allowed(instance: &Instance, op: Op) -> bool {
    match op {
        Op::Start => matches!(instance.state.as_str(), "idle" | "exited" | "faulted"),
        Op::Stop | Op::Restart => matches!(
            instance.state.as_str(),
            "started" | "loading" | "ready" | "saving"
        ),
        Op::Kill => instance.running(),
        Op::Status => true,
    }
}

/// In-page confirmation for actions that disconnect players or lose progress.
/// `None` means the action runs straight away.
pub fn confirmation(op: Op, node: &str) -> Option<(String, String)> {
    match op {
        Op::Stop => Some((
            format!(
                "Stop {node}? Heimdall saves the world first and waits until the save is on disk, then stops the server. Players on it are disconnected. It stays stopped until you start it."
            ),
            format!("Stop {node}"),
        )),
        Op::Kill => Some((
            format!(
                "Kill {node}? The server is terminated immediately WITHOUT saving. Everything since the last save is lost. Use this only when Stop does not work."
            ),
            format!("Kill {node} without saving"),
        )),
        _ => None,
    }
}

impl Server {
    pub fn key(&self) -> String {
        match (&self.instance, &self.host) {
            (Some(i), _) => format!("n:{}", i.node),
            (None, Some((h, _))) => format!("h:{}", h.id),
            (None, None) => String::new(),
        }
    }

    pub fn name(&self) -> String {
        match (&self.instance, &self.host) {
            (Some(i), _) => i.node.clone(),
            (None, Some((h, _))) => h.id.clone(),
            (None, None) => String::new(),
        }
    }

    /// The line under the name: where this server sits on the sector map.
    pub fn placement(&self) -> String {
        match (&self.instance, &self.host, &self.missing_host) {
            (_, Some((h, how)), _) => {
                let index = h
                    .index
                    .map(|i| format!(" · node index {i}"))
                    .unwrap_or_default();
                let suffix = match (how, &self.instance) {
                    (_, None) => " · no supervised server on this PC".to_string(),
                    (Match::SameName, Some(_)) => " · matched by name".to_string(),
                    (Match::Mapped, Some(_)) => String::new(),
                };
                format!("Atlas host {}{index}{suffix}", h.id)
            }
            (Some(_), None, Some(id)) => format!("Atlas host {id} is not in the Atlas"),
            (Some(_), None, None) => "Not on the sector map".into(),
            (None, None, _) => String::new(),
        }
    }

    pub fn sectors_text(&self) -> String {
        match &self.host {
            Some((h, _)) if h.sectors == 1 => "1 sector".into(),
            Some((h, _)) => format!("{} sectors", h.sectors),
            None => "—".into(),
        }
    }

    /// The incident report path, while the supervisor reports one.
    pub fn incident(&self) -> Option<&str> {
        self.instance.as_ref()?.incident.as_deref()
    }

    /// Players online on this server, from cluster presence (attributed by
    /// node: the Atlas host this server runs, else its own name). "—" while
    /// it is not running.
    pub fn players_text(&self, presence: &crate::app::atlas::Presence) -> String {
        if self.instance.as_ref().is_some_and(|i| !i.running()) {
            return "—".into();
        }
        let node = match (&self.host, &self.instance) {
            (Some((h, _)), _) => h.id.clone(),
            (None, Some(i)) => i.node.clone(),
            (None, None) => return "—".into(),
        };
        presence.node_text(&node)
    }

    /// Host-scoped sim speed from the Atlas, else the supervisor's sample
    /// while the server runs (a stopped server keeps its last sample).
    pub fn sim_text(&self) -> String {
        match (&self.host, &self.instance) {
            (_, Some(i)) if !i.running() => "—".into(),
            (Some((h, _)), _) if h.sim != UNAVAILABLE => h.sim.clone(),
            (_, Some(i)) if i.sim_speed.is_some() => i.sim_text(),
            _ => UNAVAILABLE.into(),
        }
    }

    pub fn state(&self) -> (String, i32) {
        match &self.instance {
            Some(i) => (i.state_label(), nodes::tone(&i.state)),
            None => ("Not supervised".into(), 0),
        }
    }

    pub fn detail(&self) -> String {
        match &self.instance {
            Some(i) => i.detail(),
            None => "The Controller lists this host, but this PC's supervisor does not run it. Start, stop and restart are not available here.".into(),
        }
    }
}

/// "2 of 3 servers ready · 3 Atlas hosts".
pub fn summary(rows: &[Server]) -> (String, i32) {
    let supervised: Vec<&Instance> = rows.iter().filter_map(|r| r.instance.as_ref()).collect();
    let ready = supervised.iter().filter(|i| i.state == "ready").count();
    let hosts = rows.iter().filter(|r| r.host.is_some()).count();
    let mut text = if supervised.is_empty() {
        "No supervised servers".to_string()
    } else {
        format!("{ready} of {} servers ready", supervised.len())
    };
    if hosts > 0 {
        text.push_str(&format!(
            " · {hosts} Atlas host{}",
            if hosts == 1 { "" } else { "s" }
        ));
    }
    let tone = if supervised.iter().any(|i| i.state == "faulted") {
        3
    } else if !supervised.is_empty() && ready == supervised.len() {
        1
    } else if supervised.is_empty() {
        0
    } else {
        2
    };
    (text, tone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn atlas() -> Atlas {
        crate::app::atlas::parse(&json!({
            "schemaVersion": 1,
            "hosts": [
                {"id": "host-a", "nodeIndex": 0},
                {"id": "beta", "nodeIndex": 1},
                {"id": "host-c", "nodeIndex": 2}
            ],
            "topology": {
                "revision": 3,
                "world": {"id": "w", "name": "Demo"},
                "sectors": [
                    {"id": "s1", "owner": "host-a", "geometry": {"kind": "sphere", "center": [0,0,0], "radius": 10}},
                    {"id": "s2", "owner": "host-a", "geometry": {"kind": "sphere", "center": [50,0,0], "radius": 10}}
                ]
            }
        }))
        .expect("atlas fixture parses")
    }

    fn instances() -> Vec<Instance> {
        nodes::parse(
            r#"[{"node":"alpha","state":"ready","atlas_host":"host-a","started_unix":10},
                {"node":"beta","state":"exited"},
                {"node":"gamma","state":"faulted","atlas_host":"host-z"},
                {"node":"delta","state":"stopping"}]"#,
        )
        .unwrap()
    }

    #[test]
    fn joins_by_atlas_host_then_by_name_and_lists_the_rest() {
        let a = atlas();
        let rows = join(&instances(), Some(&a));
        let names: Vec<String> = rows.iter().map(Server::name).collect();
        assert_eq!(names, ["alpha", "beta", "gamma", "delta", "host-c"]);
        assert_eq!(rows[0].placement(), "Atlas host host-a · node index 0");
        assert_eq!(rows[0].sectors_text(), "2 sectors");
        assert_eq!(
            rows[1].placement(),
            "Atlas host beta · node index 1 · matched by name"
        );
        // A stopped server shows no sim speed, even with a leftover sample.
        assert_eq!(rows[1].sim_text(), "—");
        assert_eq!(rows[2].placement(), "Atlas host host-z is not in the Atlas");
        assert_eq!(rows[3].placement(), "Not on the sector map");
        assert!(
            rows[4]
                .placement()
                .ends_with("no supervised server on this PC")
        );
        assert_eq!(rows[4].state(), ("Not supervised".into(), 0));
        assert_eq!(rows[4].key(), "h:host-c");
        assert_eq!(rows[0].key(), "n:alpha");
        assert_eq!(
            summary(&rows),
            ("1 of 4 servers ready · 3 Atlas hosts".into(), 3)
        );
        // Without an Atlas, every instance is listed and nothing claims a host.
        let rows = join(&instances(), None);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2].placement(), "Not on the sector map");
    }

    #[test]
    fn actions_follow_the_state_and_risky_ones_confirm() {
        let list = instances();
        let (ready, exited, faulted, stopping) = (&list[0], &list[1], &list[2], &list[3]);
        assert!(!allowed(ready, Op::Start));
        assert!(
            allowed(ready, Op::Stop) && allowed(ready, Op::Restart) && allowed(ready, Op::Kill)
        );
        assert!(
            allowed(exited, Op::Start) && !allowed(exited, Op::Stop) && !allowed(exited, Op::Kill)
        );
        assert!(allowed(faulted, Op::Start));
        assert!(!allowed(stopping, Op::Stop) && allowed(stopping, Op::Kill));
        assert!(
            confirmation(Op::Stop, "alpha")
                .unwrap()
                .0
                .contains("saves the world first")
        );
        assert!(
            confirmation(Op::Kill, "alpha")
                .unwrap()
                .0
                .contains("WITHOUT saving")
        );
        assert!(confirmation(Op::Restart, "alpha").is_none());
        assert!(confirmation(Op::Start, "alpha").is_none());
    }
}
