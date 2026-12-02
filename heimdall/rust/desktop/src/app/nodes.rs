//! Parses the L4 supervisor snapshot (one object per instance) and formats it
//! for the Servers page. The same objects come from `<state_dir>/status.json`,
//! `ctl status` and `GET /v1/status`. The desktop never writes supervisor
//! state; actions go through `app::supervisor`.

use crate::app::atlas::{UNAVAILABLE, age};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub node: String,
    pub state: String,
    pub since_unix: Option<u64>,
    pub pid: Option<u64>,
    pub crashes_total: u64,
    pub crashes_in_window: u64,
    pub launches: u64,
    pub restart_in_seconds: Option<u64>,
    pub last_exit: Option<String>,
    pub last_error: Option<String>,
    pub sim_speed: Option<f64>,
    pub watchdog: Option<String>,
    /// When the current Keen process started (UNIX seconds).
    pub started_unix: Option<u64>,
    /// The Atlas host this instance corresponds to (`atlas_host` in supervisor.toml).
    pub atlas_host: Option<String>,
    pub build: Option<String>,
    pub install: Option<String>,
    pub bridge: Option<String>,
    pub adopted: bool,
    pub plugins: Vec<String>,
    pub next_restart_unix: Option<u64>,
    pub last_announcement: Option<String>,
    /// Path of the plain-language incident report (Markdown) written when
    /// the instance faulted (L4 slice F); `None` once a start acknowledges it.
    pub incident: Option<String>,
    /// The CPU planner's placement (L4-10); `None` when the planner is off
    /// or the supervisor predates it.
    pub cpu: Option<Cpu>,
    /// Keen's CPU use, percent of the whole PC (as Task Manager shows it).
    pub cpu_percent: Option<f64>,
    /// The last 10 s of game-update times (Backup plugin), if reported.
    pub frames: Option<Frames>,
}

/// One server's CPU placement (`instances[].cpu`, L4-10).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cpu {
    pub priority: String,
    pub shared: bool,
    /// Ready to show, e.g. `cores 1-4 (threads 2-9), above-normal`.
    pub summary: String,
    pub applied: bool,
    pub error: Option<String>,
}

/// Frame-time percentiles in ms (`instances[].frames`, L4-10).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frames {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Supervisor {
    /// No `--supervisor-state` given.
    NotConfigured,
    /// Configured, but the snapshot could not be read or parsed.
    Unavailable { path: PathBuf, reason: String },
    Ready {
        source: Source,
        instances: Vec<Instance>,
        /// Plan-wide CPU warnings (`cpu_plan.warnings`, e.g. overcommit);
        /// empty when there are none or the supervisor does not report them.
        cpu_warnings: Vec<String>,
        /// The status has `cpu_plan`, so a `null` `cpu` means the planner is
        /// off (not an older supervisor that doesn't report it).
        cpu_plan_reported: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Answered live by the supervisor (operator API or `ctl status`).
    Live(&'static str),
    /// Read from `status.json`; age by file modification time.
    File { age_ms: Option<u64> },
}

pub fn read(state_dir: Option<&Path>) -> Supervisor {
    let Some(dir) = state_dir else {
        return Supervisor::NotConfigured;
    };
    let path = dir.join("status.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            return Supervisor::Unavailable {
                path,
                reason: match error.kind() {
                    std::io::ErrorKind::NotFound => "status.json not found".into(),
                    _ => format!("could not read status.json ({})", error.kind()),
                },
            };
        }
    };
    let file_age_ms = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|d| d.as_millis() as u64);
    match parse(&text) {
        Some(instances) => Supervisor::Ready {
            source: Source::File {
                age_ms: file_age_ms,
            },
            instances,
            cpu_warnings: Vec::new(),
            cpu_plan_reported: false,
        },
        None => Supervisor::Unavailable {
            path,
            reason: "status.json is not a supervisor snapshot".into(),
        },
    }
}

pub fn parse(text: &str) -> Option<Vec<Instance>> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    parse_value(&value)
}

pub fn parse_value(value: &Value) -> Option<Vec<Instance>> {
    // `status.json` is an array; `ctl status` wraps the same array as `instances`.
    let list = value.as_array().or_else(|| value["instances"].as_array())?;
    let text = |v: &Value| v.as_str().map(str::to_owned);
    Some(
        list.iter()
            .filter_map(|i| {
                Some(Instance {
                    node: i["node"].as_str()?.to_owned(),
                    state: i["state"].as_str().unwrap_or("unknown").to_owned(),
                    since_unix: i["since_unix"].as_u64(),
                    pid: i["pid"].as_u64(),
                    crashes_total: i["crashes_total"].as_u64().unwrap_or(0),
                    crashes_in_window: i["crashes_in_window"].as_u64().unwrap_or(0),
                    launches: i["launches"].as_u64().unwrap_or(0),
                    restart_in_seconds: i["restart_in_seconds"].as_u64(),
                    last_exit: text(&i["last_exit"]),
                    last_error: text(&i["last_error"]),
                    sim_speed: i["sim_speed"].as_f64(),
                    watchdog: text(&i["watchdog"]),
                    started_unix: i["started_unix"].as_u64(),
                    atlas_host: text(&i["atlas_host"]).filter(|h| !h.is_empty()),
                    build: text(&i["build"]).filter(|b| !b.is_empty()),
                    install: text(&i["install"]).filter(|b| !b.is_empty()),
                    bridge: text(&i["bridge"]).filter(|b| !b.is_empty()),
                    adopted: i["adopted"].as_bool().unwrap_or(false),
                    plugins: i["plugins"]
                        .as_array()
                        .map(|list| {
                            list.iter()
                                .filter_map(|p| p.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                    next_restart_unix: i["next_scheduled_restart_unix"].as_u64(),
                    last_announcement: text(&i["last_announcement"]),
                    incident: text(&i["incident"]),
                    cpu: i["cpu"].as_object().map(|c| {
                        let text = |k: &str| c.get(k).and_then(Value::as_str);
                        Cpu {
                            priority: text("priority").unwrap_or("").to_owned(),
                            shared: c.get("shared").and_then(Value::as_bool).unwrap_or(false),
                            summary: text("summary").unwrap_or("").to_owned(),
                            applied: c.get("applied").and_then(Value::as_bool).unwrap_or(true),
                            error: text("error").filter(|e| !e.is_empty()).map(str::to_owned),
                        }
                    }),
                    cpu_percent: i["cpu_percent"].as_f64(),
                    frames: i["frames"].as_object().and_then(|f| {
                        let ms = |k: &str| f.get(k).and_then(Value::as_f64);
                        Some(Frames {
                            p50_ms: ms("p50_ms")?,
                            p95_ms: ms("p95_ms")?,
                            p99_ms: ms("p99_ms")?,
                        })
                    }),
                })
            })
            .collect(),
    )
}

/// L4-28 (L4-12, L4-13): on a PC running 2 or more servers with the CPU
/// planner off, suggest `priority-only`. A suggestion only: there is no write
/// route; the owner edits supervisor.toml or Start-Heimdall's option.
pub const PRIORITY_TIP: &str = "Running several servers on one PC? Set the CPU planner to priority-only ([cpu] planner = \"priority-only\" in supervisor.toml, or Start-Heimdall's option): in our tests it cut the worst frame spikes by 20 to 47 ms when the PC was busy. See the CPU planner section of rust/README.md.";

pub fn suggest_priority_only(instances: &[Instance], cpu_plan_reported: bool) -> bool {
    cpu_plan_reported && instances.len() >= 2 && instances.iter().all(|i| i.cpu.is_none())
}

/// Plan-wide CPU warnings from a `/v1/status` object (`cpu_plan.warnings`:
/// strings, or objects with `text`). Empty when absent.
pub fn cpu_warnings(value: &Value) -> Vec<String> {
    value["cpu_plan"]["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().or_else(|| w["text"].as_str()))
        .filter(|w| !w.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// Tone for the state chip: 0 neutral, 1 good, 2 busy, 3 bad.
pub fn tone(state: &str) -> i32 {
    match state {
        "ready" => 1,
        "started" | "loading" | "saving" | "stopping" => 2,
        "faulted" => 3,
        _ => 0,
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Instance {
    pub fn state_label(&self) -> String {
        crate::app::atlas::title_case(&self.state)
    }

    /// True while a Keen process exists for this instance.
    pub fn running(&self) -> bool {
        matches!(
            self.state.as_str(),
            "started" | "loading" | "ready" | "saving" | "stopping"
        )
    }

    /// Process uptime from `started_unix`; "—" when not running.
    pub fn uptime(&self, now: u64) -> String {
        match self.started_unix {
            Some(start) if self.running() && now >= start => age((now - start) * 1000),
            _ => "—".into(),
        }
    }

    pub fn build_text(&self) -> String {
        match (&self.build, &self.install) {
            (Some(build), _) => format!("Build {build}"),
            (None, Some(_)) => "Build unknown".into(),
            (None, None) => "—".into(),
        }
    }

    /// Bridge enrollment in plain words.
    pub fn bridge_text(&self) -> String {
        let Some(bridge) = &self.bridge else {
            return "—".into();
        };
        if bridge == "disabled" {
            "Not configured".into()
        } else if bridge.starts_with("enrolled") {
            "Enrolled".into()
        } else if bridge.starts_with("adopted") {
            "Enrolled (adopted boot)".into()
        } else if let Some(reason) = bridge.strip_prefix("unavailable:") {
            format!("Unavailable: {}", reason.trim())
        } else if bridge == "removed" {
            "Removed (not running)".into()
        } else {
            bridge.clone()
        }
    }

    pub fn schedule_text(&self, now: u64) -> String {
        match self.next_restart_unix {
            Some(at) if at > now => format!("Scheduled restart in {}", age((at - now) * 1000)),
            Some(_) => "Scheduled restart due".into(),
            None => "No scheduled restart".into(),
        }
    }

    /// The compact CPU line for the card (L4's suggested text), e.g.
    /// `cores 1-4 · above normal · CPU 12.3 % · sim 1.00 · p95 16.9 ms`.
    /// Empty when the supervisor reports none of it.
    pub fn cpu_text(&self) -> String {
        let mut parts = Vec::new();
        if let Some(cpu) = &self.cpu {
            let place = cpu.summary.split(" (").next().unwrap_or("");
            let place = place.split(',').next().unwrap_or("").trim();
            if !place.is_empty() {
                parts.push(place.to_owned());
            }
            if !cpu.priority.is_empty() {
                parts.push(cpu.priority.replace('-', " "));
            }
        }
        if !self.running() {
            return parts.join(" · ");
        }
        if let Some(p) = self.cpu_percent {
            parts.push(format!("CPU {p:.1} %"));
        }
        if (!parts.is_empty() || self.frames.is_some())
            && let Some(sim) = self.sim_speed
        {
            parts.push(format!("sim {sim:.2}"));
        }
        if let Some(f) = &self.frames {
            parts.push(format!("p95 {:.1} ms", f.p95_ms));
        }
        parts.join(" · ")
    }

    /// A warning about the CPU placement: not applied, or sharing cores.
    pub fn cpu_warning(&self) -> String {
        match &self.cpu {
            Some(c) if !c.applied => format!(
                "CPU placement not applied: {}",
                c.error.as_deref().unwrap_or("reason not given")
            ),
            Some(c) if c.shared => {
                // "shared (threads 10-15), normal" → "(threads 10-15)".
                let threads = c
                    .summary
                    .find('(')
                    .and_then(|a| Some(&c.summary[a..=a + c.summary[a..].find(')')?]));
                match threads {
                    Some(t) => format!("Sharing cores with other servers {t}"),
                    None => "Sharing cores with other servers".into(),
                }
            }
            _ => String::new(),
        }
    }

    pub fn pid_text(&self) -> String {
        self.pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "—".into())
    }

    pub fn crashes_text(&self) -> String {
        format!(
            "{} total · {} recent",
            self.crashes_total, self.crashes_in_window
        )
    }

    /// One plain-language line under the state chip.
    pub fn detail(&self) -> String {
        if let Some(error) = &self.last_error {
            return error.clone();
        }
        match (self.state.as_str(), self.restart_in_seconds) {
            ("faulted", _) => {
                "Restarts stopped after repeated crashes. Start it again once fixed.".into()
            }
            (_, Some(s)) => format!("Restarting in {s} s"),
            ("exited", _) => format!(
                "Stopped · last exit {}",
                self.last_exit.as_deref().unwrap_or("unknown")
            ),
            ("idle", _) => "Not running".into(),
            _ if self.launches == 1 => "Launched once".into(),
            _ => format!("Launched {} times", self.launches),
        }
    }

    pub fn sim_text(&self) -> String {
        self.sim_speed
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| UNAVAILABLE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[
      {"node":"alpha","state":"ready","since_unix":1000,"pid":4242,"launches":2,"crashes_total":1,
       "crashes_in_window":1,"restart_in_seconds":null,"last_exit":"clean","last_error":null,
       "watchdog":"idle","sim_speed":1.02},
      {"node":"beta","state":"faulted","since_unix":900,"pid":null,"launches":5,"crashes_total":3,
       "crashes_in_window":3,"restart_in_seconds":null,"last_exit":"crash","last_error":null,"sim_speed":null}
    ]"#;

    #[test]
    fn parses_status_json_and_ctl_shapes() {
        let list = parse(SAMPLE).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].pid, Some(4242));
        assert_eq!(list[1].pid_text(), "—");
        assert_eq!(tone(&list[1].state), 3);
        assert!(list[1].detail().starts_with("Restarts stopped"));
        assert_eq!(list[1].sim_text(), UNAVAILABLE);
        let wrapped = format!(r#"{{"ok":true,"instances":{SAMPLE}}}"#);
        assert_eq!(parse(&wrapped).unwrap(), list);
    }

    #[test]
    fn uptime_build_bridge_and_atlas_host() {
        let text = r#"[{"node":"alpha","state":"ready","since_unix":1000,"pid":7,"started_unix":400,
          "atlas_host":"host-a","build":"21045123","install":"C:\\i\\298740-21045123","bridge":"enrolled session 3",
          "adopted":false,"plugins":["commands","backup"],"next_scheduled_restart_unix":4000,"last_announcement":null},
          {"node":"beta","state":"exited","since_unix":1000,"started_unix":400,"atlas_host":"","bridge":"unavailable: controller refused"}]"#;
        let list = parse(text).unwrap();
        assert_eq!(list[0].uptime(1_000), "10 min");
        assert_eq!(list[0].atlas_host.as_deref(), Some("host-a"));
        assert_eq!(list[0].build_text(), "Build 21045123");
        assert_eq!(list[0].bridge_text(), "Enrolled");
        assert_eq!(list[0].plugins, ["commands", "backup"]);
        assert!(
            list[0]
                .schedule_text(1_000)
                .starts_with("Scheduled restart in")
        );
        // Not running: no uptime even though started_unix is left over.
        assert_eq!(list[1].uptime(1_000), "—");
        assert_eq!(list[1].atlas_host, None);
        assert_eq!(list[1].bridge_text(), "Unavailable: controller refused");
        assert_eq!(list[1].build_text(), "—");
    }

    #[test]
    fn missing_or_unconfigured_state_is_explicit() {
        assert_eq!(read(None), Supervisor::NotConfigured);
        let dir = std::env::temp_dir().join("heimdall-l3-no-such-state-dir");
        assert!(matches!(read(Some(&dir)), Supervisor::Unavailable { .. }));
        assert!(parse("{\"nope\":1}").is_none());
    }

    #[test]
    fn priority_only_is_suggested_for_two_servers_with_the_planner_off() {
        let off: Value = serde_json::from_str(
            r#"{"instances":[{"node":"a","state":"ready","cpu":null},{"node":"b","state":"ready","cpu":null}],
                "cpu_plan":{"mode":"off","warnings":[]}}"#,
        )
        .unwrap();
        let list = parse_value(&off).unwrap();
        assert!(suggest_priority_only(&list, true));
        // An older supervisor without cpu_plan: null means nothing.
        assert!(!suggest_priority_only(&list, false));
        // One server, or the planner on for any of them: no tip.
        assert!(!suggest_priority_only(&list[..1], true));
        let on: Value = serde_json::from_str(
            r#"{"instances":[{"node":"a","state":"ready","cpu":null},
                {"node":"b","state":"ready","cpu":{"priority":"normal","summary":"normal"}}]}"#,
        )
        .unwrap();
        assert!(!suggest_priority_only(&parse_value(&on).unwrap(), true));
        assert!(PRIORITY_TIP.contains("priority-only") && PRIORITY_TIP.contains("20 to 47 ms"));
    }

    #[test]
    fn cpu_planner_fields_make_one_line_and_are_optional() {
        let v: Value = serde_json::from_str(
            r#"{"instances":[
          {"node":"alpha","state":"ready","sim_speed":1.0,"cpu_percent":12.34,
           "cpu":{"mode":"cpu-sets","role":"home","priority":"above-normal","cores":[1,2,3,4],
                  "threads":[2,3,4,5,6,7,8,9],"shared":false,"applied":true,"error":null,
                  "summary":"cores 1-4 (threads 2-9), above-normal"},
           "frames":{"unix_ms":1,"frames":600,"p50_ms":16.6,"p95_ms":16.94,"p99_ms":18.0,"max_ms":40.0,"over50":0}},
          {"node":"beta","state":"ready","sim_speed":0.8,
           "cpu":{"priority":"normal","shared":true,"applied":true,"summary":"shared (threads 2-15), normal"}},
          {"node":"gamma","state":"ready","cpu":{"priority":"normal","shared":false,"applied":false,
           "error":"access denied","summary":"cores 5-6 (threads 10-13), normal"}},
          {"node":"delta","state":"ready","sim_speed":1.0,"cpu":null,"cpu_percent":null,"frames":null},
          {"node":"eps","state":"idle","cpu_percent":3.0,
           "cpu":{"priority":"below-normal","applied":true,"summary":"cores 7 (threads 14-15), below-normal"}}
        ],"cpu_plan":{"topology":"8 cores","reserved_cores":[0],
          "warnings":["3 servers share 2 free cores", {"text":"core 0 is reserved"}, ""]}}"#,
        )
        .unwrap();
        let list = parse_value(&v).unwrap();
        assert_eq!(
            list[0].cpu_text(),
            "cores 1-4 · above normal · CPU 12.3 % · sim 1.00 · p95 16.9 ms"
        );
        assert_eq!(list[0].cpu_warning(), "");
        assert_eq!(list[1].cpu_text(), "shared · normal · sim 0.80");
        assert_eq!(
            list[1].cpu_warning(),
            "Sharing cores with other servers (threads 2-15)"
        );
        assert_eq!(
            list[2].cpu_warning(),
            "CPU placement not applied: access denied"
        );
        // Planner off (or an older supervisor): nothing to show.
        assert_eq!(list[3].cpu_text(), "");
        assert_eq!(list[3].cpu_warning(), "");
        // Not running: the placement only, no live numbers.
        assert_eq!(list[4].cpu_text(), "cores 7 · below normal");
        assert_eq!(
            cpu_warnings(&v),
            ["3 servers share 2 free cores", "core 0 is reserved"]
        );
        assert!(cpu_warnings(&serde_json::json!([])).is_empty());
    }
}
