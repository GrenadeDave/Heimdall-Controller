//! Heimdall operator console (Slint, software renderer). Since L3-07 this is
//! the only operator app; the GDI app it replaced was retired.
//!
//! Usage: heimdall-desktop [PORT] [--ui-scale F] [--operator-token-file PATH]
//!        [--supervisor-state DIR] [--supervisor-api PORT] [--poll-ms N]
//!        [--view map|sectors|details] [--page map|worlds|servers|nodes|players|setup|maintenance|guide] [--setup PLAN.json] [--mod-folder DIR]
//!        [--cache-dir DIR] [--page editor] [--universe PLAN.json] [--content DIR]...
//!        [--settings FILE] [--cleanup-policy POLICY.json]
//!
//! `--cache-dir`: Workshop details and thumbnails. Default: `data\cache\desktop`
//! in the bundle (exe in `bin\` next to `data\`), else `heimdall-cache` next
//! to the exe. `--settings`: per-user choices such as the Mods page view.
//! Default: `%APPDATA%\Heimdall\desktop-settings.json`.
//!
//! The UI thread owns all Slint objects. A worker thread does blocking I/O
//! (Controller HTTP, supervisor status) and posts snapshots back with
//! `slint::invoke_from_event_loop`. A UI-thread timer asks for a refresh and
//! skips it while the window is minimised.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod setup;
#[cfg(windows)]
mod slint_backups;
#[cfg(windows)]
mod slint_community;
#[cfg(windows)]
mod slint_distance;
#[cfg(windows)]
mod slint_editor;
#[cfg(windows)]
mod slint_maint;
#[cfg(windows)]
mod slint_migrate;
mod slint_prizes;
#[cfg(windows)]
mod slint_servers;
#[cfg(windows)]
mod slint_settings;
#[cfg(windows)]
mod slint_setup;
#[cfg(windows)]
mod terrain;
#[cfg(windows)]
mod universe;

#[cfg(not(windows))]
fn main() {
    eprintln!("Heimdall Desktop requires Windows.");
}

#[cfg(windows)]
slint::include_modules!();

#[cfg(windows)]
fn main() -> Result<(), slint::PlatformError> {
    ui::run()
}

#[cfg(windows)]
mod ui {
    use super::*;
    use crate::app::{art, atlas, client, nodes, supervisor};
    use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct Options {
        port: u16,
        scale: Option<String>,
        token_file: Option<PathBuf>,
        supervisor_state: Option<PathBuf>,
        supervisor_api: Option<u16>,
        poll: Duration,
        view: i32,
        page: i32,
        setup_plan: Option<PathBuf>,
        mod_folder: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
        settings: Option<PathBuf>,
        content: Vec<PathBuf>,
        universe: Option<PathBuf>,
        /// L3-17: a cleanup policy file to open in Maintenance at start.
        cleanup_policy: Option<PathBuf>,
    }

    /// The desktop's cache folder for an exe in `exe_dir`: the bundle's
    /// `data\cache\desktop` when the exe sits in `bin\` next to `data\`,
    /// else `heimdall-cache` next to the exe (a development build).
    pub(crate) fn default_cache_dir(exe_dir: &std::path::Path) -> PathBuf {
        let bundle = exe_dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
            .then(|| exe_dir.parent())
            .flatten()
            .map(|root| root.join("data"))
            .filter(|data| data.is_dir());
        match bundle {
            Some(data) => data.join("cache").join("desktop"),
            None => exe_dir.join("heimdall-cache"),
        }
    }

    #[cfg(test)]
    #[test]
    fn the_bundle_keeps_its_cache_under_data() {
        let root = std::env::temp_dir().join(format!("heimdall-l3-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        assert_eq!(
            default_cache_dir(&root.join("bin")),
            root.join("bin").join("heimdall-cache")
        );
        std::fs::create_dir_all(root.join("data")).unwrap();
        assert_eq!(
            default_cache_dir(&root.join("bin")),
            root.join("data").join("cache").join("desktop")
        );
        assert_eq!(default_cache_dir(&root), root.join("heimdall-cache"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn options() -> Options {
        let mut o = Options {
            port: 47821,
            scale: None,
            token_file: None,
            supervisor_state: None,
            supervisor_api: None,
            poll: Duration::from_millis(5000),
            view: 0,
            page: 0,
            setup_plan: None,
            mod_folder: None,
            cache_dir: None,
            settings: None,
            content: Vec::new(),
            universe: None,
            cleanup_policy: None,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--ui-scale" => o.scale = args.next(),
                "--setup" => o.setup_plan = args.next().map(PathBuf::from),
                "--mod-folder" => o.mod_folder = args.next().map(PathBuf::from),
                "--cache-dir" => o.cache_dir = args.next().map(PathBuf::from),
                "--settings" => o.settings = args.next().map(PathBuf::from),
                "--content" => o.content.extend(args.next().map(PathBuf::from)),
                "--universe" => o.universe = args.next().map(PathBuf::from),
                "--cleanup-policy" => o.cleanup_policy = args.next().map(PathBuf::from),
                "--operator-token-file" => o.token_file = args.next().map(PathBuf::from),
                "--supervisor-state" => o.supervisor_state = args.next().map(PathBuf::from),
                "--supervisor-api" => {
                    o.supervisor_api = args
                        .next()
                        .and_then(|v| v.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()))
                        .filter(|p| *p > 0)
                }
                "--poll-ms" => {
                    if let Some(ms) = args.next().and_then(|v| v.parse::<u64>().ok()) {
                        o.poll = Duration::from_millis(ms.clamp(500, 60_000));
                    }
                }
                "--view" => {
                    o.view = match args.next().as_deref() {
                        Some("sectors") => 1,
                        Some("details") => 2,
                        _ => 0,
                    }
                }
                "--page" => {
                    o.page = match args.next().as_deref() {
                        Some("worlds") => 1,
                        Some("nodes" | "servers") => 2,
                        Some("setup") => 3,
                        Some("editor") => 4,
                        Some("maintenance") => 5,
                        Some("guide") => 6,
                        Some("players") => 7,
                        Some("settings") => 8,
                        _ => 0,
                    }
                }
                other => {
                    if let Ok(port) = other.parse::<u16>()
                        && port > 0
                    {
                        o.port = port;
                    }
                }
            }
        }
        o
    }

    /// What the worker hands to the UI thread.
    struct Snapshot {
        atlas: Result<atlas::Atlas, String>,
        token: client::TokenState,
        supervisor: nodes::Supervisor,
    }

    #[derive(Clone, PartialEq)]
    enum Selection {
        Sector(String),
        Lobby,
    }

    struct State {
        port: u16,
        supervisor_ready: bool,
        atlas: Option<atlas::Atlas>,
        last_ok: Option<Instant>,
        last_error: Option<String>,
        token: client::TokenState,
        selection: Option<Selection>,
        sectors: Rc<VecModel<SectorItem>>,
        bodies: Rc<VecModel<BodyItem>>,
        rows: Rc<VecModel<InfoRow>>,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    /// Replaces model rows in place so repeaters keep their elements (and
    /// focus/scroll) when a poll returns the same data.
    fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
        let n = rows.len();
        for (i, row) in rows.into_iter().enumerate() {
            if i < model.row_count() {
                if model.row_data(i).as_ref() != Some(&row) {
                    model.set_row_data(i, row);
                }
            } else {
                model.push(row);
            }
        }
        while model.row_count() > n {
            model.remove(model.row_count() - 1);
        }
    }

    fn image(rgba: &[u8], w: u32, h: u32) -> Image {
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            rgba, w, h,
        ))
    }

    fn reduced_motion() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut enabled: i32 = 1;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut enabled as *mut i32).cast(),
                0,
            )
        };
        ok != 0 && enabled == 0
    }

    pub fn run() -> Result<(), slint::PlatformError> {
        let o = options();
        if let Some(scale) = &o.scale {
            // SAFETY: single-threaded, before Slint/winit initialise.
            unsafe { std::env::set_var("SLINT_SCALE_FACTOR", scale) };
        }
        let window = AppWindow::new()?;
        window
            .global::<Theme>()
            .set_reduced_motion(reduced_motion());
        // L3-18: the release bundle's own version (manifest.json), else the
        // crate's, marked as a build from source.
        let manifest = std::env::current_exe()
            .ok()
            .and_then(|exe| crate::app::version::read_manifest(&exe));
        window.set_version(
            crate::app::version::shown(manifest.as_deref(), env!("CARGO_PKG_VERSION")).into(),
        );
        window.set_nav(o.page);
        window.set_compact_view(o.view);
        let (sw, sh) = (1600, 1000);
        window.set_stars(image(&art::starfield_rgba(sw, sh, 0x5eed), sw, sh));
        let ps = 256;
        window.set_planet(image(&art::planet_rgba(ps, 7), ps, ps));
        window.set_empty_body(
            format!(
                "Heimdall looks for the Controller at 127.0.0.1:{}. Start it, or open Server setup to plan a new server.",
                o.port
            )
            .into(),
        );
        window.set_status(format!("Connecting to port {}…", o.port).into());
        window.set_link_text("Connecting…".into());
        window.set_players(atlas::UNAVAILABLE.into());
        window.set_world("Heimdall".into());
        window.set_node_count("—".into());
        window.set_sector_count("—".into());
        window.set_sel_kicker("Getting started".into());
        window.set_sel_title("Waiting for the Controller".into());
        window.set_sel_subtitle(format!("Looking on 127.0.0.1:{}", o.port).into());

        let state = State {
            port: o.port,
            supervisor_ready: false,
            atlas: None,
            last_ok: None,
            last_error: None,
            token: client::TokenState::NotConfigured,
            selection: None,
            sectors: Rc::new(VecModel::default()),
            bodies: Rc::new(VecModel::default()),
            rows: Rc::new(VecModel::default()),
        };
        window.set_sectors(ModelRc::from(state.sectors.clone()));
        window.set_bodies(ModelRc::from(state.bodies.clone()));
        window.set_sel_rows(ModelRc::from(state.rows.clone()));
        STATE.with(|s| *s.borrow_mut() = Some(state));
        // Workshop details and thumbnails: --cache-dir, else the bundle's
        // data\cache\desktop, else heimdall-cache next to the executable.
        let cache_dir = o.cache_dir.clone().unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(default_cache_dir))
                .unwrap_or_else(|| PathBuf::from("heimdall-cache"))
        });
        crate::slint_setup::install(
            &window,
            o.setup_plan.clone(),
            o.mod_folder.clone(),
            cache_dir,
            o.settings.clone().or_else(crate::app::prefs::default_path),
        );
        crate::slint_editor::install(
            &window,
            o.content.clone(),
            window.get_planet(),
            o.universe.clone(),
        );
        crate::slint_migrate::install(&window, o.supervisor_state.clone());

        // The operator API: --supervisor-api, else the address the supervisor
        // publishes in control.json (L4 slice E).
        let supervisor_api = o.supervisor_api.or_else(|| {
            o.supervisor_state
                .as_deref()
                .and_then(supervisor::api_port_from_control)
        });
        // Worker: blocking I/O only. One request at a time; extra ticks coalesce.
        let (tx, rx) = mpsc::channel::<()>();
        let weak = window.as_weak();
        let port = o.port;
        let token_file = o.token_file.clone();
        let mut link = supervisor::Link::new(
            o.supervisor_state.clone(),
            supervisor_api,
            o.token_file.clone(),
        );
        crate::slint_servers::install(
            &window,
            o.supervisor_state.clone(),
            supervisor_api,
            o.token_file.clone(),
            tx.clone(),
        );
        crate::slint_maint::install(
            &window,
            o.port,
            o.token_file.clone(),
            supervisor_api,
            o.supervisor_state.clone(),
        );
        if let Some(path) = &o.cleanup_policy {
            crate::slint_maint::open_policy(&window, path);
        }
        crate::slint_community::install(&window, o.port, o.token_file.clone());
        crate::slint_settings::install(&window, o.port, o.token_file.clone());
        crate::slint_backups::install(&window, o.port, o.token_file.clone());
        crate::slint_prizes::install(&window, o.port, o.token_file.clone());
        crate::slint_distance::install(&window, o.port, o.token_file.clone());
        if o.page == 8 {
            crate::slint_settings::load(&window, window.global::<SettingsData>().get_section());
        }
        if o.page == 7 {
            crate::slint_community::load(&window, 0);
        }
        if o.page == 5 {
            crate::slint_maint::load(&window, window.global::<MaintData>().get_section());
        }
        std::thread::Builder::new()
            .name("heimdall-poll".into())
            .spawn(move || {
                let mut client = client::Client::new(port, token_file);
                while rx.recv().is_ok() {
                    while rx.try_recv().is_ok() {}
                    let atlas = client.get("/v1/atlas").and_then(|value| {
                        atlas::parse(&value).ok_or_else(|| "unknown Atlas schema".to_string())
                    });
                    let snapshot = Snapshot {
                        atlas,
                        token: client.token_state(),
                        supervisor: link.status(),
                    };
                    let weak = weak.clone();
                    if slint::invoke_from_event_loop(move || {
                        if let Some(window) = weak.upgrade() {
                            apply(&window, snapshot);
                        }
                    })
                    .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("spawn poll thread");

        let _ = tx.send(());
        let timer = slint::Timer::default();
        {
            let weak = window.as_weak();
            let tx = tx.clone();
            timer.start(slint::TimerMode::Repeated, o.poll, move || {
                if let Some(window) = weak.upgrade() {
                    if window.window().is_minimized() {
                        return;
                    }
                    let _ = tx.send(());
                }
            });
        }

        {
            let weak = window.as_weak();
            window.on_tool(move |name| {
                let Some(window) = weak.upgrade() else { return };
                let maint = window.global::<MaintData>();
                match name.as_str() {
                    "maintenance" => {}
                    // The Atlas inspector's Transfers button opens held transfers.
                    "transfers" => maint.set_section(2),
                    "guide" => return window.set_nav(6),
                    "settings" => {
                        window.set_nav(8);
                        let section = window.global::<SettingsData>().get_section();
                        return crate::slint_settings::load(&window, section);
                    }
                    _ => return,
                }
                window.set_nav(5);
                crate::slint_maint::load(&window, maint.get_section());
            });
        }
        {
            let weak = window.as_weak();
            window.on_select(move |index| {
                let Some(window) = weak.upgrade() else { return };
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    let Some(state) = s.as_mut() else { return };
                    state.selection = match (index, &state.atlas) {
                        (-2, _) => Some(Selection::Lobby),
                        (i, Some(a)) if i >= 0 => a
                            .sectors
                            .get(i as usize)
                            .map(|s| Selection::Sector(s.id.clone())),
                        _ => state.selection.clone(),
                    };
                    render_selection(&window, state);
                });
            });
        }
        window.run()
    }

    fn apply(window: &AppWindow, snapshot: Snapshot) {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(state) = s.as_mut() else { return };
            state.token = snapshot.token;
            match snapshot.atlas {
                Ok(atlas) => {
                    state.last_ok = Some(Instant::now());
                    state.last_error = None;
                    if state.atlas.as_ref() != Some(&atlas) {
                        state.atlas = Some(atlas);
                        render_atlas(window, state);
                    }
                }
                Err(error) => state.last_error = Some(error),
            }
            render_link(window, state);
            crate::slint_servers::render(window, &snapshot.supervisor, state.atlas.as_ref());
            state.supervisor_ready = matches!(
                &snapshot.supervisor,
                nodes::Supervisor::Ready { instances, .. } if !instances.is_empty()
            );
            render_welcome(window, state, &snapshot.supervisor);
            // Restore and cleanup target an enrolled node: the supervisor's
            // instance names, or the Atlas hosts when there is no supervisor.
            let nodes: Vec<String> = match &snapshot.supervisor {
                nodes::Supervisor::Ready { instances, .. } if !instances.is_empty() => {
                    instances.iter().map(|i| i.node.clone()).collect()
                }
                _ => state
                    .atlas
                    .as_ref()
                    .map(|a| a.hosts.iter().map(|h| h.id.clone()).collect())
                    .unwrap_or_default(),
            };
            crate::slint_settings::set_nodes(window, nodes.clone());
            crate::slint_maint::set_nodes(window, nodes);
        });
    }

    /// First run: the map shows a welcome until a Controller has answered;
    /// Servers does too while there is no supervisor either.
    fn render_welcome(window: &AppWindow, state: &State, supervisor: &nodes::Supervisor) {
        let no_controller = state.last_ok.is_none() && state.last_error.is_some();
        window.set_welcome_map(no_controller);
        window.set_welcome_servers(no_controller && !state.supervisor_ready);
        if no_controller {
            let sup = match supervisor {
                nodes::Supervisor::NotConfigured => {
                    "not configured (start the app with --supervisor-state)"
                }
                nodes::Supervisor::Unavailable { .. } => "not running yet",
                nodes::Supervisor::Ready { .. } if state.supervisor_ready => "running",
                nodes::Supervisor::Ready { .. } => "no servers yet",
            };
            window.set_welcome_detail(
                format!(
                    "Looking for the Controller on 127.0.0.1:{} ({}). Supervisor: {sup}.",
                    state.port,
                    state.last_error.as_deref().unwrap_or("not answering")
                )
                .into(),
            );
        }
    }

    fn render_link(window: &AppWindow, state: &State) {
        let port = state.port;
        let token_note = match &state.token {
            client::TokenState::Unreadable(reason) => format!(" · operator {reason}"),
            _ => String::new(),
        };
        match (&state.last_error, state.last_ok) {
            (None, Some(_)) => {
                window.set_link_tone(1);
                window.set_link_text("Live".into());
                window.set_banner(token_note.trim_start_matches(" · ").to_string().into());
                let revision = state.atlas.as_ref().map(|a| a.revision).unwrap_or(0);
                window.set_status(
                    format!("Controller connected · port {port} · revision {revision}").into(),
                );
            }
            (Some(error), Some(at)) => {
                window.set_link_tone(2);
                window.set_link_text("Offline · retrying".into());
                window.set_banner(
                    format!(
                        "Controller {error} on port {port}. Showing data from {} ago.",
                        atlas::age(at.elapsed().as_millis() as u64)
                    )
                    .into(),
                );
                window.set_status(
                    format!(
                        "Last update {} ago",
                        atlas::age(at.elapsed().as_millis() as u64)
                    )
                    .into(),
                );
            }
            (Some(error), None) => {
                window.set_link_tone(3);
                window.set_link_text("Offline".into());
                window.set_banner("".into());
                window.set_empty_title(format!("Controller {error}").into());
                window.set_status(format!("No Controller on port {port}{token_note}").into());
                window.set_sel_title("No Controller connected".into());
                window.set_sel_subtitle_tone(3);
                window.set_sel_subtitle(format!("Retrying 127.0.0.1:{port}").into());
                sync(
                    &state.rows,
                    vec![
                        InfoRow {
                            label: "1".into(),
                            value: "Start heimdall-controller on this PC.".into(),
                        },
                        InfoRow {
                            label: "2".into(),
                            value: format!("Make sure it listens on port {port}.").into(),
                        },
                        InfoRow {
                            label: "3".into(),
                            value: "This page fills in by itself once it answers.".into(),
                        },
                    ],
                );
            }
            (None, None) => {}
        }
    }

    fn render_atlas(window: &AppWindow, state: &mut State) {
        let Some(a) = &state.atlas else { return };
        let sectors: Vec<SectorItem> = a
            .sectors
            .iter()
            .map(|s| SectorItem {
                id: s.id.as_str().into(),
                name: s.name.as_str().into(),
                // The server, and its players online when presence knows them.
                subtitle: match a.presence.node_text(&s.owner).parse::<u64>() {
                    Ok(n) => format!("{} · {n} online", s.owner),
                    Err(_) => s.owner.clone(),
                }
                .into(),
                description: format!("{}, served by {}", atlas::Atlas::boundary_text(s), s.owner)
                    .into(),
                tip: a.tooltip(s).into(),
                is_box: matches!(s.shape, atlas::Shape::Box { .. }),
                depth: s.depth as i32,
                nx: s.nx,
                ny: s.ny,
                nrx: s.nrx,
                nry: s.nry,
            })
            .collect();
        let bodies: Vec<BodyItem> = a
            .bodies
            .iter()
            .map(|b| BodyItem {
                name: b.name.as_str().into(),
                nx: b.nx,
                ny: b.ny,
                nr: b.nr,
                sector_index: a.index_of(&b.sector_id).map_or(-1, |i| i as i32),
            })
            .collect();
        sync(&state.sectors, sectors);
        sync(&state.bodies, bodies);
        window.set_has_data(true);
        window.set_world(a.world.as_str().into());
        window.set_map_caption(
            format!(
                "{} sectors · X/Z projection · hover or focus a region for details",
                a.sectors.len()
            )
            .into(),
        );
        window.set_node_count(a.hosts.len().to_string().into());
        window.set_sector_count(a.sectors.len().to_string().into());
        window.set_players(a.players_text().into());
        window.set_lobby_name(
            a.lobby
                .as_ref()
                .map(|l| l.name.as_str())
                .unwrap_or("")
                .into(),
        );
        window.set_world_detail(
            format!(
                "{} sectors on {} nodes · plan revision {}",
                a.sectors.len(),
                a.hosts.len(),
                a.revision
            )
            .into(),
        );
        window.set_general(
            match (&a.general_name, &a.general_owner) {
                (Some(n), Some(o)) => format!("{n} · {o}"),
                (Some(n), None) => n.clone(),
                _ => "None".into(),
            }
            .into(),
        );
        if let Some(l) = &a.lobby {
            window.set_lobby_host(l.host.as_str().into());
            window.set_lobby_setting(atlas::title_case(&l.setting).into());
            window.set_lobby_description(l.description.as_str().into());
        }
        // Keep the selection by ID across polls; fall back only if it vanished.
        let still_there = match &state.selection {
            Some(Selection::Sector(id)) => a.index_of(id).is_some(),
            Some(Selection::Lobby) => a.lobby.is_some(),
            None => false,
        };
        if !still_there {
            state.selection = a.default_selection().map(Selection::Sector);
        }
        render_selection(window, state);
    }

    fn render_selection(window: &AppWindow, state: &State) {
        let Some(a) = &state.atlas else { return };
        match &state.selection {
            Some(Selection::Lobby) if a.lobby.is_some() => {
                let l = a.lobby.as_ref().expect("checked");
                window.set_selected(-2);
                window.set_sel_kicker("Standalone world".into());
                window.set_sel_title(l.name.as_str().into());
                window.set_sel_subtitle("Isolated · not part of the sector map".into());
                window.set_sel_subtitle_tone(0);
                window.set_sel_has_planet(false);
                sync(
                    &state.rows,
                    vec![
                        InfoRow {
                            label: "World ID".into(),
                            value: l.world_id.as_str().into(),
                        },
                        InfoRow {
                            label: "Host".into(),
                            value: l.host.as_str().into(),
                        },
                        InfoRow {
                            label: "Setting".into(),
                            value: atlas::title_case(&l.setting).into(),
                        },
                        InfoRow {
                            label: "About".into(),
                            value: l.description.as_str().into(),
                        },
                    ],
                );
            }
            Some(Selection::Sector(id)) => {
                let Some(index) = a.index_of(id) else { return };
                let sector = &a.sectors[index];
                window.set_selected(index as i32);
                window.set_sel_kicker(a.kicker(sector).into());
                window.set_sel_title(sector.name.as_str().into());
                window.set_sel_subtitle(format!("Served by {}", sector.owner).into());
                window.set_sel_subtitle_tone(0);
                window.set_sel_has_planet(a.body_in(&sector.id).is_some());
                let rows = a
                    .inspector_rows(sector)
                    .into_iter()
                    .map(|(label, value)| InfoRow {
                        label: label.into(),
                        value: value.into(),
                    })
                    .collect();
                sync(&state.rows, rows);
            }
            _ => {}
        }
    }
}
