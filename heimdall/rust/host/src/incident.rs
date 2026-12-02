//! Plain-language incident reports for the owner, written when a server
//! faults (Heimdall stops retrying and waits for a person).

use std::path::Path;

pub struct Facts<'a> {
    pub node: &'a str,
    /// The supervisor's own fault reason.
    pub reason: &'a str,
    pub when_unix: u64,
    pub crashes_total: u64,
    pub crash_window_seconds: u64,
    /// The world may not have been saved.
    pub unclean: bool,
    pub world: &'a str,
    pub instance: &'a Path,
    /// Run folder of the last boot (holds stdout.txt and stderr.txt).
    pub run: Option<&'a Path>,
    /// Keen's newest `SpaceEngineersDedicated_*.log`.
    pub engine_log: Option<&'a Path>,
}

/// UTC civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn parts(unix: u64) -> (i64, u32, u32, u64, u64, u64) {
    let (year, month, day) = civil((unix / 86_400) as i64);
    let seconds = unix % 86_400;
    (
        year,
        month,
        day,
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
    )
}

/// `20261128-194152` (UTC), for file names.
pub fn file_stamp(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = parts(unix);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// `2026-11-28 19:41:52 UTC`.
pub fn readable(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = parts(unix);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC")
}

fn what_happened(facts: &Facts) -> String {
    let reason = facts.reason;
    let minutes = facts.crash_window_seconds.div_ceil(60);
    if reason.starts_with("crash loop") {
        format!(
            "The server kept crashing: it stopped unexpectedly several times within {minutes} minutes \
             ({} crashes since Heimdall started). Heimdall restarts a crashed server by itself, but after \
             this many crashes in a row it stops trying, so a broken server doesn't restart forever.",
            facts.crashes_total
        )
    } else if reason.starts_with("interrupted run") {
        "Heimdall was stopped while this server was running (for example the PC restarted, or Heimdall \
         itself was closed without Stop-Heimdall), and the server is gone now. Its world may not have \
         been saved since its last autosave."
            .into()
    } else if reason.starts_with("cannot adopt") {
        "When Heimdall started, it found this server still running from before, but it could not take \
         it over safely (it was not answering, or not on the expected world). Heimdall left it alone."
            .into()
    } else if reason.contains("reservation held") || reason.contains("lock") {
        "Heimdall could not take charge of this server's folder: another Heimdall, or something left over \
         from an earlier run, still holds it."
            .into()
    } else if reason.contains("did not become ready") || reason.contains("ready within") {
        "The server started but never finished loading its world in time.".into()
    } else {
        "The server could not be started or kept running, and retrying would not help, so Heimdall \
         stopped and is waiting for you."
            .into()
    }
}

fn block(title: &str, path: &Path, lines: &[String]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n## {title}\n\nFrom `{}`:\n\n```text\n{}\n```\n",
        path.display(),
        lines.join("\n")
    )
}

pub fn render(facts: &Facts) -> String {
    let node = facts.node;
    let mut text = format!(
        "# Server `{node}` stopped and needs you\n\n\
         **When:** {}  \n\
         **World:** {}  \n\
         **World may be unsaved:** {}\n\n\
         ## What happened\n\n{}\n\n\
         Heimdall's own words:\n\n```text\n{}\n```\n",
        readable(facts.when_unix),
        facts.world,
        if facts.unclean { "yes" } else { "no" },
        what_happened(facts),
        facts.reason,
    );
    if let Some(log) = facts.engine_log {
        let lines = crate::logs::tail(log, 25);
        text.push_str(&block("Last lines of the game's log", log, &lines));
        if lines.iter().any(|line| line.contains("Exception")) {
            text.push_str(
                "\nThere is an **Exception** above. That is usually where the problem is: often a mod, \
                 a plugin, or a damaged save.\n",
            );
        }
    }
    if let Some(run) = facts.run {
        for (name, title) in [
            ("stderr.txt", "Server error output"),
            ("stdout.txt", "Server console output"),
        ] {
            let path = run.join(name);
            text.push_str(&block(title, &path, &crate::logs::tail(&path, 15)));
        }
    }
    text.push_str(&format!(
        "\n## What to do\n\n\
         1. Read the lines above. Common causes are a mod or plugin that fails to load, a damaged \
            world save, or the PC running out of memory or disk space.\n\
         2. If the world may be damaged, grid backups are in `{}`.\n\
         3. When you've fixed the cause (or just want to try again), press **Start** on `{node}`'s card \
            on the Servers page. In PowerShell, from the Heimdall folder: \
            `.\\bin\\heimdall-host.exe ctl data\\supervisor.toml start {node}`. Starting the server \
            also clears this incident.\n\
         4. If it keeps happening, send this file{}. Don't send the whole run folder: its \
            other files name your players.\n",
        facts.instance.join("heimdall").join("backups").display(),
        facts
            .run
            .map(|run| format!(" and `stdout.txt` and `stderr.txt` from `{}`", run.display()))
            .unwrap_or_default(),
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_times() {
        assert_eq!(file_stamp(0), "19700101-000000");
        // 2026-11-28 19:41:52 UTC
        assert_eq!(file_stamp(1_795_894_912), "20261128-194152");
        assert_eq!(readable(1_795_894_912), "2026-11-28 19:41:52 UTC");
        assert_eq!(readable(951_782_400), "2000-02-29 00:00:00 UTC");
    }

    #[test]
    fn explains_a_crash_loop_in_plain_words() {
        let facts = Facts {
            node: "alpha",
            reason: "crash loop: 3 crashes within 900 s; last: exit code 3",
            when_unix: 1_795_894_912,
            crashes_total: 3,
            crash_window_seconds: 900,
            unclean: true,
            world: "Green Station",
            instance: Path::new(r"C:\h\data\servers\alpha\instance"),
            run: None,
            engine_log: None,
        };
        let text = render(&facts);
        assert!(text.starts_with("# Server `alpha` stopped and needs you"));
        assert!(text.contains("within 15 minutes"));
        assert!(text.contains("**World may be unsaved:** yes"));
        assert!(text.contains("ctl data\\supervisor.toml start alpha"));
        assert!(text.contains(r"C:\h\data\servers\alpha\instance\heimdall\backups"));
    }
}
