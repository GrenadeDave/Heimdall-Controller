//! `heimdall-migrate`: offline world-migration tool (read-only on saves).
//!
//! ```text
//! heimdall-migrate inspect <save-folder> [--json <out.json>]
//! heimdall-migrate propose <save-folder> --out <plan.json> [--servers alpha,beta]
//! heimdall-migrate split   <save-folder> <plan.json> [--json <report.json>] [--table <report.txt>]
//! heimdall-migrate recount <original-folder> <node-copy-folder> <plan.json> --node <node-id> [--json <out.json>]
//! heimdall-migrate decide  <save-folder> <plan.json> --group <key> (--assign <sector-id> | --general)
//! heimdall-migrate manifest <folder> --out <manifest.json>
//! heimdall-migrate verify-manifest <folder> <manifest.json>
//! heimdall-migrate lab-commands <original> <plan.json> --node <id> --stage <census|capture|remove|reload|restore|final> --out <commands.json>
//! heimdall-migrate lab-check <original> <plan.json> --node <id> --stage <census|capture|remove|reload|rollback|census-agree> --receipt <r.json> [--census <node>=<receipt>]... [--final <r.json>] [--before <census receipt> (remove, rollback)]
//! heimdall-migrate characters <original> <plan.json> --node <id> --copy <folder> --archive <dir> (--strip | --restore)
//! heimdall-migrate seed-registry <original> (--controller <127.0.0.1:port> --token-file <file> | --plan-only) [--json <out.json>]
//! heimdall-migrate cluster-preview <data-root> <original> <plan.json>
//! heimdall-migrate map-owner <plan.json> --from <plan-node> --to <server>
//! heimdall-migrate create-cluster <data-root> <original> <plan.json>
//! heimdall-migrate undo-cluster <data-root> [--id <migration-id>]
//! heimdall-migrate cluster-probe <data-root> <server> <commands.json>
//! ```
//! Exit codes: 0 ok, 1 usage or read error, 2 the split does not reconcile
//! (or the recount does not match).

use heimdall_migrate::{
    Decision, LoadedPlan, ProposeOptions, group_grids, load_plan, propose, read_save, recount,
    render_table, set_decision, split_with,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage:
  heimdall-migrate inspect <save-folder> [--json <out.json>]
  heimdall-migrate propose <save-folder> --out <plan.json> [--servers alpha,beta]
  heimdall-migrate split <save-folder> <plan.json> [--json <report.json>] [--table <report.txt>]
  heimdall-migrate recount <original-folder> <node-copy-folder> <plan.json> --node <node-id> [--json <out.json>]
  heimdall-migrate decide <save-folder> <plan.json> --group <key> (--assign <sector-id> | --general)
  heimdall-migrate manifest <folder> --out <manifest.json>
  heimdall-migrate verify-manifest <folder> <manifest.json>
  heimdall-migrate lab-commands <original> <plan.json> --node <id> --stage <census|capture|remove|reload|restore|final> --out <commands.json>
  heimdall-migrate lab-check <original> <plan.json> --node <id> --stage <census|capture|remove|reload|rollback|census-agree> --receipt <r.json> [--census <node>=<receipt>]... [--final <r.json>] [--before <census receipt> (remove, rollback)]
  heimdall-migrate characters <original> <plan.json> --node <id> --copy <folder> --archive <dir> (--strip | --restore)
  heimdall-migrate seed-registry <original> (--controller <127.0.0.1:port> --token-file <file> | --plan-only) [--json <out.json>]
  heimdall-migrate cluster-preview <data-root> <original> <plan.json>
  heimdall-migrate map-owner <plan.json> --from <plan-node> --to <server>
  heimdall-migrate create-cluster <data-root> <original> <plan.json>
  heimdall-migrate undo-cluster <data-root> [--id <migration-id>]
  heimdall-migrate cluster-probe <data-root> <server> <commands.json>";

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(1)
}

fn flags(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .collect()
}

fn read_json(path: &str) -> Result<serde_json::Value, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("Could not read {path}: {e}"))?;
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text))
        .map_err(|e| format!("{path} is not JSON: {e}"))
}

/// Prints a check as JSON and maps it to an exit code (2 when not ok).
fn finish_check(check: &heimdall_migrate::lab::Check) -> ExitCode {
    println!("{}", pretty(check));
    if check.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }
}

fn manifest_commands(args: &[String]) -> Option<ExitCode> {
    let command = args.first()?.as_str();
    if command != "manifest" && command != "verify-manifest" {
        return None;
    }
    let folder = PathBuf::from(args.get(1)?);
    let result = if command == "manifest" {
        let Some(out) = flag(args, "--out") else {
            return Some(usage());
        };
        heimdall_migrate::manifest::manifest(&folder).and_then(|m| {
            println!("{} files recorded", m.files.len());
            write_out(&[&folder], &out, &pretty(&m))
        })
    } else {
        let Some(path) = args.get(2) else {
            return Some(usage());
        };
        read_json(path)
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
            .and_then(|recorded| heimdall_migrate::manifest::verify_manifest(&folder, &recorded))
            .map(|check| {
                println!("{}", pretty(&check));
                if !check.ok {
                    std::process::exit(2);
                }
            })
    };
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    })
}

/// The verbs behind the desktop's "Create cluster from this world"
/// (`heimdall_migrate::cluster`), for the lab proof and for scripting.
fn cluster_commands(args: &[String]) -> Option<ExitCode> {
    use heimdall_migrate::cluster::{self, Progress, Source, Target};
    let command = args.first()?.as_str();
    let fail = |error: String| {
        eprintln!("{error}");
        ExitCode::from(1)
    };
    let mut print = |p: Progress| println!("{}", p.line());
    Some(match command {
        "map-owner" => {
            let (Some(path), Some(from), Some(to)) =
                (args.get(1), flag(args, "--from"), flag(args, "--to"))
            else {
                return Some(usage());
            };
            let mut plan = match read_json(path) {
                Ok(plan) => plan,
                Err(error) => return Some(fail(error)),
            };
            let changed = cluster::map_owner(&mut plan, &from, &to);
            println!("{from} -> {to}: {changed} owner fields changed");
            match fs::write(
                path,
                format!(
                    "{}
",
                    pretty(&plan)
                ),
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(error.to_string()),
            }
        }
        "cluster-preview" | "create-cluster" => {
            let (Some(root), Some(original), Some(plan)) = (args.get(1), args.get(2), args.get(3))
            else {
                return Some(usage());
            };
            let target = match Target::discover(Path::new(root)) {
                Ok(target) => target,
                Err(error) => return Some(fail(error)),
            };
            let source = match Source::read(Path::new(original)) {
                Ok(source) => source,
                Err(error) => return Some(fail(error)),
            };
            let plan = match read_json(plan) {
                Ok(plan) => plan,
                Err(error) => return Some(fail(error)),
            };
            if command == "cluster-preview" {
                let preview = cluster::preview(Some(&target), &source, &plan);
                println!("{}", pretty(&preview));
                if preview.ready {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                }
            } else {
                match cluster::create(&target, &source, &plan, &mut print) {
                    Ok(outcome) => {
                        println!("{}", pretty(&outcome));
                        ExitCode::SUCCESS
                    }
                    Err(failure) => {
                        println!("{}", pretty(&failure));
                        ExitCode::from(2)
                    }
                }
            }
        }
        "undo-cluster" => {
            let Some(root) = args.get(1) else {
                return Some(usage());
            };
            let target = match Target::discover(Path::new(root)) {
                Ok(target) => target,
                Err(error) => return Some(fail(error)),
            };
            let Some(id) =
                flag(args, "--id").or_else(|| cluster::last_migration(&target).map(|m| m.id))
            else {
                return Some(fail("There is no migration to undo.".into()));
            };
            match cluster::undo(&target, &id, &mut print) {
                Ok(outcome) => {
                    println!("{}", pretty(&outcome));
                    ExitCode::SUCCESS
                }
                Err(error) => fail(error),
            }
        }
        "cluster-probe" => {
            let (Some(root), Some(node), Some(commands)) = (args.get(1), args.get(2), args.get(3))
            else {
                return Some(usage());
            };
            let target = match Target::discover(Path::new(root)) {
                Ok(target) => target,
                Err(error) => return Some(fail(error)),
            };
            let list = match read_json(commands) {
                Ok(value) => value
                    .get("commands")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                Err(error) => return Some(fail(error)),
            };
            match cluster::probe(&target, node, list, &mut print) {
                Ok(receipt) => {
                    println!("{}", pretty(&receipt));
                    ExitCode::SUCCESS
                }
                Err(error) => fail(error),
            }
        }
        _ => return None,
    })
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

/// Refuses any output inside a save folder: the tool never writes next to a
/// save, original or copy.
fn write_out(saves: &[&Path], out: &str, text: &str) -> Result<(), String> {
    let out = PathBuf::from(out);
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent =
        fs::canonicalize(parent).map_err(|e| format!("output folder {}: {e}", parent.display()))?;
    for save in saves {
        let save = fs::canonicalize(save).map_err(|e| e.to_string())?;
        if parent.starts_with(&save) {
            return Err(format!(
                "Refusing to write {} inside the save folder {}.",
                out.display(),
                save.display()
            ));
        }
    }
    fs::write(&out, text).map_err(|e| format!("Could not write {}: {e}", out.display()))
}

fn read_plan(path: &str) -> Result<LoadedPlan, ExitCode> {
    load_plan(Path::new(path)).map_err(|errors| {
        for error in errors {
            eprintln!("{error}");
        }
        ExitCode::from(1)
    })
}

fn pretty(value: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = manifest_commands(&args) {
        return code;
    }
    if let Some(code) = cluster_commands(&args) {
        return code;
    }
    let (Some(command), Some(folder)) = (args.first(), args.get(1).map(PathBuf::from)) else {
        return usage();
    };
    let world = match read_save(&folder) {
        Ok(world) => world,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };
    let grouping = group_grids(&world);
    let result = match command.as_str() {
        "inspect" => {
            println!(
                "{}: {} planets/moons, {} voxel maps, {} grids in {} groups, {} blocks, {} characters, {} other entities, {} identities, {} players, {} factions, {} mods",
                world.session_name,
                world.planets.len(),
                world.voxel_maps.len(),
                world.grids.len(),
                grouping.groups.len(),
                world.total_blocks(),
                world.characters.len(),
                world.other_entities.len(),
                world.identities.len(),
                world.players.len(),
                world.factions.len(),
                world.mods.len()
            );
            for planet in &world.planets {
                println!(
                    "  planet {} ({}) centre [{:.0}, {:.0}, {:.0}] radius {:.0} m",
                    planet.name,
                    planet.generator,
                    planet.center[0],
                    planet.center[1],
                    planet.center[2],
                    planet.radius
                );
            }
            match flag(&args, "--json") {
                Some(out) => {
                    let value = serde_json::json!({ "world": world, "grouping": grouping });
                    write_out(&[&folder], &out, &pretty(&value))
                }
                None => Ok(()),
            }
        }
        "propose" => {
            let Some(out) = flag(&args, "--out") else {
                return usage();
            };
            let options = ProposeOptions {
                servers: flag(&args, "--servers")
                    .map(|list| list.split(',').map(|s| s.trim().to_string()).collect())
                    .unwrap_or_default(),
                ..ProposeOptions::default()
            };
            let proposal = propose(&world, &grouping, &options);
            for note in &proposal.notes {
                println!("note: {note}");
            }
            let text = pretty(&proposal.plan);
            match heimdall_sector::compile_json(&text, 1) {
                Ok(compiled) => {
                    for warning in compiled.warnings {
                        println!("plan warning: {} {}", warning.code, warning.message);
                    }
                }
                Err(errors) => {
                    for error in errors {
                        println!(
                            "plan error: {} {} {}",
                            error.code, error.path, error.message
                        );
                    }
                }
            }
            write_out(&[&folder], &out, &format!("{text}\n"))
        }
        "split" => {
            let Some(plan_path) = args.get(2) else {
                return usage();
            };
            let plan = match read_plan(plan_path) {
                Ok(plan) => plan,
                Err(code) => return code,
            };
            let report = split_with(&world, &grouping, &plan.map, &plan.decisions);
            let table = render_table(&report);
            print!("{table}");
            let mut result = Ok(());
            if let Some(out) = flag(&args, "--json") {
                result = write_out(&[&folder], &out, &pretty(&report));
            }
            if result.is_ok()
                && let Some(out) = flag(&args, "--table")
            {
                result = write_out(&[&folder], &out, &table);
            }
            if result.is_ok() && !report.reconciliation.balanced {
                return ExitCode::from(2);
            }
            result
        }
        "recount" => {
            let (Some(copy_folder), Some(plan_path), Some(node)) =
                (args.get(2), args.get(3), flag(&args, "--node"))
            else {
                return usage();
            };
            let copy_folder = Path::new(copy_folder);
            let copy = match read_save(copy_folder) {
                Ok(copy) => copy,
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::from(1);
                }
            };
            let plan = match read_plan(plan_path) {
                Ok(plan) => plan,
                Err(code) => return code,
            };
            let result = recount(&world, &copy, &plan.map, &plan.decisions, &node);
            println!(
                "{}: sectors [{}], grids {}/{} expected, blocks {}/{}, missing {}, unexpected {}, block mismatches {} -> {}",
                result.node,
                result.sectors.join(", "),
                result.present_grids,
                result.expected_grids,
                result.present_blocks,
                result.expected_blocks,
                result.missing.len(),
                result.unexpected.len(),
                result.block_mismatches.len(),
                if result.ok { "MATCH" } else { "MISMATCH" }
            );
            let mut written = Ok(());
            if let Some(out) = flag(&args, "--json") {
                written = write_out(&[&folder, copy_folder], &out, &pretty(&result));
            }
            if written.is_ok() && !result.ok {
                return ExitCode::from(2);
            }
            written
        }
        "decide" => {
            let (Some(plan_path), Some(group)) = (
                args.get(2),
                flag(&args, "--group").and_then(|g| g.parse::<i64>().ok()),
            ) else {
                return usage();
            };
            let decision = match (
                flag(&args, "--assign"),
                args.iter().any(|a| a == "--general"),
            ) {
                (Some(sector), false) => Decision::Assign(sector),
                (None, true) => Decision::General,
                _ => return usage(),
            };
            let mut plan = match read_plan(plan_path) {
                Ok(plan) => plan,
                Err(code) => return code,
            };
            if !grouping.groups.iter().any(|g| g.key == group) {
                eprintln!("Group {group} is not in this world.");
                return ExitCode::from(1);
            }
            plan.decisions.insert(group, decision.clone());
            let report = split_with(&world, &grouping, &plan.map, &plan.decisions);
            if let Some(invalid) = report
                .invalid_decisions
                .iter()
                .find(|line| line.starts_with(&format!("group {group}:")))
            {
                eprintln!("Not saved: {invalid}");
                return ExitCode::from(1);
            }
            set_decision(&mut plan.value, group, &decision);
            println!(
                "group {group}: {}. Undecided straddlers left: {}.",
                decision.label(),
                report.undecided_straddlers.len()
            );
            write_out(&[&folder], plan_path, &format!("{}\n", pretty(&plan.value)))
        }
        "lab-commands" | "lab-check" | "characters" => {
            let (Some(plan_path), Some(node)) = (args.get(2), flag(&args, "--node")) else {
                return usage();
            };
            let plan = match read_plan(plan_path) {
                Ok(plan) => plan,
                Err(code) => return code,
            };
            let report =
                match heimdall_migrate::lab::ready_split(&world, &plan.map, &plan.decisions) {
                    Ok(report) => report,
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::from(2);
                    }
                };
            if !heimdall_migrate::lab::nodes(&report).contains(&node) {
                eprintln!("{node} owns no sector in this plan.");
                return ExitCode::from(1);
            }
            let share = heimdall_migrate::lab::node_share(&report, &node);
            match command.as_str() {
                "lab-commands" => {
                    let (Some(stage), Some(out)) = (
                        flag(&args, "--stage")
                            .and_then(|s| heimdall_migrate::lab::Stage::parse(&s)),
                        flag(&args, "--out"),
                    ) else {
                        return usage();
                    };
                    let commands = heimdall_migrate::lab::commands(&share, stage);
                    println!(
                        "{node}: keeps {} groups, archives and removes {} groups owned by other nodes",
                        share.keep.len(),
                        share.foreign.len()
                    );
                    write_out(&[&folder], &out, &pretty(&commands))
                }
                "lab-check" => {
                    let (Some(stage), Some(receipt_path)) =
                        (flag(&args, "--stage"), flag(&args, "--receipt"))
                    else {
                        return usage();
                    };
                    let receipt = match read_json(&receipt_path) {
                        Ok(receipt) => receipt,
                        Err(error) => {
                            eprintln!("{error}");
                            return ExitCode::from(1);
                        }
                    };
                    let mut censuses = std::collections::BTreeMap::new();
                    for pair in flags(&args, "--census") {
                        let Some((census_node, path)) = pair.split_once('=') else {
                            return usage();
                        };
                        match read_json(path).and_then(|r| heimdall_migrate::lab::census_groups(&r))
                        {
                            Ok(groups) => {
                                censuses.insert(census_node.to_string(), groups);
                            }
                            Err(error) => {
                                eprintln!("{path}: {error}");
                                return ExitCode::from(1);
                            }
                        }
                    }
                    use heimdall_migrate::lab;
                    let check = match stage.as_str() {
                        "census" => lab::check_census(&world, &node, &receipt),
                        "census-agree" => {
                            censuses.insert(
                                node.clone(),
                                match lab::census_groups(&receipt) {
                                    Ok(groups) => groups,
                                    Err(error) => {
                                        eprintln!("{error}");
                                        return ExitCode::from(1);
                                    }
                                },
                            );
                            lab::check_censuses_agree(&censuses)
                        }
                        "capture" => lab::check_capture(&share, &receipt, &censuses),
                        "remove" => {
                            let Some(before_path) = flag(&args, "--before") else {
                                return usage();
                            };
                            match read_json(&before_path).and_then(|b| lab::census_groups(&b)) {
                                Ok(before) => lab::check_remove(&share, &receipt, &before),
                                Err(error) => {
                                    eprintln!("{error}");
                                    return ExitCode::from(1);
                                }
                            }
                        }
                        "reload" => lab::check_reload(&share, &receipt),
                        "rollback" => {
                            let (Some(final_path), Some(before_path)) =
                                (flag(&args, "--final"), flag(&args, "--before"))
                            else {
                                return usage();
                            };
                            let loaded = read_json(&final_path).and_then(|f| {
                                read_json(&before_path)
                                    .and_then(|b| lab::census_groups(&b))
                                    .map(|before| (f, before))
                            });
                            match loaded {
                                Ok((final_receipt, before)) => {
                                    lab::check_rollback(&share, &receipt, &final_receipt, &before)
                                }
                                Err(error) => {
                                    eprintln!("{error}");
                                    return ExitCode::from(1);
                                }
                            }
                        }
                        _ => return usage(),
                    };
                    return finish_check(&check);
                }
                _ => {
                    let (Some(copy), Some(archive)) =
                        (flag(&args, "--copy"), flag(&args, "--archive"))
                    else {
                        return usage();
                    };
                    // Free characters placed on other nodes' sectors.
                    let ids: Vec<i64> = report
                        .sectors
                        .iter()
                        .filter(|share| share.owner != node)
                        .flat_map(|share| share.characters.iter())
                        .filter(|c| c.seated_on_grid.is_none())
                        .map(|c| c.entity_id)
                        .collect();
                    let edit = if args.iter().any(|a| a == "--strip") {
                        heimdall_migrate::characters::strip_characters(
                            Path::new(&copy),
                            &folder,
                            Path::new(&archive),
                            &ids,
                        )
                    } else if args.iter().any(|a| a == "--restore") {
                        heimdall_migrate::characters::restore_characters(
                            Path::new(&copy),
                            &folder,
                            Path::new(&archive),
                            &ids,
                        )
                    } else {
                        return usage();
                    };
                    edit.map(|edit| println!("{}", pretty(&edit)))
                }
            }
        }
        "seed-registry" => {
            let plan = heimdall_migrate::registry::seed_plan(&world);
            let value = if args.iter().any(|a| a == "--plan-only") {
                serde_json::to_value(&plan).unwrap_or_default()
            } else {
                let (Some(addr), Some(token_file)) =
                    (flag(&args, "--controller"), flag(&args, "--token-file"))
                else {
                    return usage();
                };
                let token = match fs::read_to_string(&token_file) {
                    Ok(token) => token.trim().to_string(),
                    Err(error) => {
                        eprintln!("Could not read {token_file}: {error}");
                        return ExitCode::from(1);
                    }
                };
                let outcome = heimdall_migrate::registry::run_seed(&plan, &addr, &token);
                let ok = outcome.ok;
                let value = serde_json::json!({ "plan": plan, "outcome": outcome });
                if !ok {
                    println!("{}", pretty(&value));
                    if let Some(out) = flag(&args, "--json") {
                        let _ = write_out(&[&folder], &out, &pretty(&value));
                    }
                    return ExitCode::from(2);
                }
                value
            };
            println!("{}", pretty(&value));
            match flag(&args, "--json") {
                Some(out) => write_out(&[&folder], &out, &pretty(&value)),
                None => Ok(()),
            }
        }
        _ => return usage(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}
