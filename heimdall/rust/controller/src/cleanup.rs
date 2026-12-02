//! Read-only cleanup policy evaluation and recurring schedule model.
//!
//! Three independent jobs share one evaluator: floating-item cleanup, grid-group
//! cleanup and grid backup. Evaluation never mutates anything. It returns a
//! preview with a stable reason code for every match, exclusion, hold or
//! deferral, plus the usability of every protection signal the policy requires.
//!
//! Rules carried from `SERVER-OPERATOR-TOOLS.md`:
//!
//! - connected grids are one subject; one protected member protects the group;
//! - occupied and in-transfer grids are never removal candidates;
//! - a required signal that is missing or stale holds the affected subjects;
//! - mod protection arrives through a generic provider; Scrap Beacon is a test
//!   fixture, not a built-in schedule or a hard-coded rule;
//! - grid cleanup defaults to archive-before-removal and needs a verified
//!   archive whose manifest matches the group.
//!
//! The Controller has no live observation source yet, so this module takes a
//! `CleanupSnapshot` and a `CleanupPolicy` as inputs. `CleanupSnapshot` is the
//! exact shape the C# bridge must produce (see `.freebuff/tasks/done/F17.report.md`
//! for the engine observations it needs).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

pub const CLEANUP_SCHEMA_VERSION: u32 = 1;

/// Signal identifiers the bridge must publish with an observation time.
pub const SIGNAL_OWNERSHIP: &str = "ownership";
pub const SIGNAL_POWER: &str = "power";
pub const SIGNAL_ACTIVITY: &str = "activity";
pub const SIGNAL_PRESENCE: &str = "presence";
pub const SIGNAL_AUTHORITY: &str = "authority";

/// Zone providers publish a signal named `zones:<provider-id>`.
pub fn zone_signal_id(provider: &str) -> String {
    format!("zones:{provider}")
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupJobKind {
    FloatingItems,
    GridGroups,
    GridBackup,
}

impl CleanupJobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FloatingItems => "floating-items",
            Self::GridGroups => "grid-groups",
            Self::GridBackup => "grid-backup",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "floating-items" => Some(Self::FloatingItems),
            "grid-groups" => Some(Self::GridGroups),
            "grid-backup" => Some(Self::GridBackup),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupAction {
    Remove,
    Archive,
    ArchiveBeforeRemoval,
    Excluded,
    Held,
    Deferred,
}

impl CleanupAction {
    pub fn is_match(self) -> bool {
        matches!(
            self,
            Self::Remove | Self::Archive | Self::ArchiveBeforeRemoval
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreviewState {
    Ready,
    Disabled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalUsability {
    Fresh,
    Stale,
    Missing,
}

impl SignalUsability {
    pub fn reason_code(self) -> &'static str {
        match self {
            Self::Fresh => "protection-signal-fresh",
            Self::Stale => "protection-signal-stale",
            Self::Missing => "protection-signal-missing",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OwnerKind {
    Unowned,
    Player,
    Faction,
    Npc,
    Encounter,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerRef {
    pub kind: OwnerKind,
    pub id: Option<String>,
    pub source: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionSignal {
    pub id: String,
    pub source: String,
    pub observed_at_unix_ms: Option<u64>,
    pub stale_after_ms: Option<u64>,
}

impl ProtectionSignal {
    /// A reading is fresh until its age exceeds `stale_after_ms`; age equal to
    /// the threshold is still fresh. No observation time is `missing`.
    pub fn usability(&self, evaluated_at_unix_ms: u64) -> SignalUsability {
        match (self.observed_at_unix_ms, self.stale_after_ms) {
            (Some(observed), Some(stale_after)) => {
                if evaluated_at_unix_ms.saturating_sub(observed) > stale_after {
                    SignalUsability::Stale
                } else {
                    SignalUsability::Fresh
                }
            }
            (Some(_), None) => SignalUsability::Fresh,
            _ => SignalUsability::Missing,
        }
    }
}

/// A generic protection region. The engine never knows which mod produced it;
/// `provider` selects which versioned adapter observed it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionZone {
    pub id: String,
    pub provider: String,
    pub kind: String,
    pub center: [f64; 3],
    pub radius_m: f64,
    pub owner: Option<String>,
    /// `None` means the provider could not say whether the zone is protecting.
    /// That is a hold, not a silent exclusion or a silent match.
    pub active: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerPosition {
    pub id: String,
    pub position: [f64; 3],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GridMember {
    pub grid_id: String,
    pub position: [f64; 3],
    pub owner: OwnerRef,
    pub powered: Option<bool>,
    pub blocks: Option<u64>,
    pub built_at_unix_ms: Option<u64>,
    pub last_activity_unix_ms: Option<u64>,
    pub occupied: Option<bool>,
    pub in_transfer: Option<bool>,
    /// L2-24: a Keen economy trade station (an NPC faction's station grid). Always held,
    /// whatever the policy says. Absent in older observations (= not known to be one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub economy_station: Option<bool>,
    /// L2-26: the faction tags of the member's big owners (`[]` = none in a faction).
    /// Absent in older observations: a policy with `exemptFactions` then holds the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faction_tags: Option<Vec<String>>,
    /// L2-26: the grid's name (`DisplayName`). Absent in older observations: a policy
    /// with `exemptGridNames` then holds the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GridGroup {
    pub id: String,
    pub manifest_sha256: Option<String>,
    pub members: Vec<GridMember>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatingItem {
    pub id: String,
    pub subtype: String,
    pub position: [f64; 3],
    pub owner: OwnerRef,
    pub dropped_at_unix_ms: Option<u64>,
    pub last_activity_unix_ms: Option<u64>,
}

/// Evidence that a grid group was archived. `verified` is set by the archiver
/// after it re-read the stored bytes and matched `manifest_sha256`. The
/// evaluator refuses removal without one whose manifest equals the group's.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRecord {
    pub subject_id: String,
    pub archive_id: String,
    pub manifest_sha256: String,
    pub verified: bool,
    pub archived_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupSnapshot {
    pub schema_version: u32,
    pub cluster_id: String,
    pub captured_at_unix_ms: u64,
    pub signals: Vec<ProtectionSignal>,
    pub zones: Vec<ProtectionZone>,
    pub grid_groups: Vec<GridGroup>,
    pub floating_items: Vec<FloatingItem>,
    pub players: Vec<PlayerPosition>,
    pub archives: Vec<ArchiveRecord>,
}

impl CleanupSnapshot {
    pub fn signal(&self, id: &str) -> Option<&ProtectionSignal> {
        self.signals.iter().find(|signal| signal.id == id)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OwnershipFilter {
    Any,
    Unowned,
    AnyOwned,
    NpcOwned,
    OwnerIds(Vec<String>),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PowerFilter {
    Any,
    Powered,
    Unpowered,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupFilters {
    pub ownership: OwnershipFilter,
    pub power: PowerFilter,
    pub min_blocks: Option<u64>,
    pub max_blocks: Option<u64>,
    /// The group must be at least this old. Group age uses the newest member so
    /// a freshly attached subgrid keeps the whole group young.
    pub min_age_ms: Option<u64>,
    /// The group must have been idle for at least this long. Group idle time
    /// uses the most recent member activity.
    pub max_idle_ms: Option<u64>,
    /// Exclude when any member is closer than this to any player.
    pub min_player_distance_m: Option<f64>,
    /// `None` accepts every floating-item subtype; `Some(set)` is an allow-list.
    pub item_subtypes: Option<BTreeSet<String>>,
    pub protect_zones: bool,
    /// L2-26 (BACKUP-SCHEDULES.md section 7): a group with any member whose big owner is
    /// in one of these factions (tags, case-insensitive) is held, `exempt-faction`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_factions: Vec<String>,
    /// L2-26: a group with any member whose name matches one of these patterns is
    /// held, `exempt-grid-name`. `*` is any run, `?` one character; case-insensitive,
    /// on the whole name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_grid_names: Vec<String>,
}

/// L2-26: the limits of the two exemption lists (BACKUP-SCHEDULES.md section 7).
pub const MAX_EXEMPTIONS: usize = 100;
pub const MAX_FACTION_TAG_CHARS: usize = 8;
pub const MAX_GRID_NAME_PATTERN_CHARS: usize = 64;

impl CleanupFilters {
    pub fn defaults() -> Self {
        Self {
            ownership: OwnershipFilter::Any,
            power: PowerFilter::Any,
            min_blocks: None,
            max_blocks: None,
            min_age_ms: None,
            max_idle_ms: None,
            min_player_distance_m: None,
            item_subtypes: None,
            protect_zones: true,
            exempt_factions: Vec::new(),
            exempt_grid_names: Vec::new(),
        }
    }

    /// L2-26: check both exemption lists. `Err(field)` names the first bad list:
    /// `filters.exemptFactions` or `filters.exemptGridNames`. Refused: more than 100
    /// entries, an empty or too long entry, a control character, a duplicate
    /// (case-insensitive), and (L2-28, L9-13 #14) an entry with leading or trailing
    /// spaces, and a grid-name pattern with no literal character (`*`, `?*`, `??`):
    /// such a pattern matches every name, or names only by length.
    pub fn validate_exemptions(&self) -> Result<(), &'static str> {
        const FACTIONS: &str = "filters.exemptFactions";
        const NAMES: &str = "filters.exemptGridNames";
        check_list(
            &self.exempt_factions,
            MAX_FACTION_TAG_CHARS,
            FACTIONS,
            |_| true,
        )?;
        check_list(
            &self.exempt_grid_names,
            MAX_GRID_NAME_PATTERN_CHARS,
            NAMES,
            |pattern| pattern.chars().any(|c| c != '*' && c != '?'),
        )
    }

    pub fn has_exemptions(&self) -> bool {
        !self.exempt_factions.is_empty() || !self.exempt_grid_names.is_empty()
    }
}

fn check_list(
    values: &[String],
    max_chars: usize,
    field: &'static str,
    accept: impl Fn(&str) -> bool,
) -> Result<(), &'static str> {
    if values.len() > MAX_EXEMPTIONS {
        return Err(field);
    }
    let mut seen = BTreeSet::new();
    for value in values {
        let chars = value.chars().count();
        if chars == 0
            || chars > max_chars
            || value.trim() != value
            || value.chars().any(char::is_control)
            || !accept(value)
            || !seen.insert(value.to_lowercase())
        {
            return Err(field);
        }
    }
    Ok(())
}

/// L2-26: `*` matches any run of characters (also none), `?` exactly one; nothing else
/// is special. Case-insensitive, on the whole name. The plugin's `Exemptions.Matches`
/// is the same rule.
pub fn grid_name_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || (pattern[p] != '*' && pattern[p] == name[n]))
        {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// L2-26: the first exemption that holds this group, or `None`. Matches come first;
/// then, with a list in force, a member that lacks the observed field holds the group
/// as `exemption-unknown` (when in doubt, do nothing).
///
/// L2-28 (L9-13 #7, #8): only an **NPC-owned** member (`owner.kind == npc`) can be
/// exempt, by its name or its faction. A player names their own grids and can join a
/// player faction with any tag, so a player's grid never shields anything, and a
/// player member's missing field doesn't matter either. The node splits a group at
/// an exempt NPC grid (like a station, L2-24b), so only that grid's part is held.
pub fn exemption_hold(filters: &CleanupFilters, group: &GridGroup) -> Option<CleanupReason> {
    if !filters.has_exemptions() {
        return None;
    }
    let npc = |member: &&GridMember| member.owner.kind == OwnerKind::Npc;
    for member in group.members.iter().filter(npc) {
        if let Some(tags) = &member.faction_tags {
            for tag in tags {
                if let Some(exempt) = filters
                    .exempt_factions
                    .iter()
                    .find(|exempt| exempt.to_lowercase() == tag.to_lowercase())
                {
                    return Some(reason_member(
                        "exempt-faction",
                        &member.grid_id,
                        format!("owner's faction {tag} is exempt ({exempt})"),
                    ));
                }
            }
        }
        if let Some(name) = &member.name
            && let Some(pattern) = filters
                .exempt_grid_names
                .iter()
                .find(|pattern| grid_name_matches(pattern, name))
        {
            return Some(reason_member(
                "exempt-grid-name",
                &member.grid_id,
                format!("name \"{name}\" matches \"{pattern}\""),
            ));
        }
    }
    for member in group.members.iter().filter(npc) {
        let missing = if !filters.exempt_factions.is_empty() && member.faction_tags.is_none() {
            Some("factionTags")
        } else if !filters.exempt_grid_names.is_empty() && member.name.is_none() {
            Some("name")
        } else {
            None
        };
        if let Some(field) = missing {
            return Some(reason_member(
                "exemption-unknown",
                &member.grid_id,
                format!("the observation has no {field}; exemptions can't be checked"),
            ));
        }
    }
    None
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPolicy {
    pub id: String,
    pub revision: u64,
    pub name: String,
    pub job: CleanupJobKind,
    pub enabled: bool,
    /// Deferred matches after this many eligible subjects. `0` defers every
    /// match; an operator-visible bound is still applied.
    pub batch_limit: usize,
    pub archive_before_removal: bool,
    pub required_signals: Vec<String>,
    pub required_zone_providers: Vec<String>,
    pub filters: CleanupFilters,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReason {
    pub code: &'static str,
    pub detail: Option<String>,
    pub member: Option<String>,
}

fn reason(code: &'static str) -> CleanupReason {
    CleanupReason {
        code,
        detail: None,
        member: None,
    }
}

fn reason_with(code: &'static str, detail: impl Into<String>) -> CleanupReason {
    CleanupReason {
        code,
        detail: Some(detail.into()),
        member: None,
    }
}

fn reason_member(code: &'static str, member: &str, detail: impl Into<String>) -> CleanupReason {
    CleanupReason {
        code,
        detail: Some(detail.into()),
        member: Some(member.to_owned()),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupCandidate {
    pub subject_id: String,
    pub subject_kind: &'static str,
    pub members: Vec<String>,
    pub action: CleanupAction,
    pub reasons: Vec<CleanupReason>,
    pub owner: Option<String>,
    pub blocks: Option<u64>,
    pub age_ms: Option<u64>,
    pub idle_ms: Option<u64>,
    pub nearest_player_m: Option<f64>,
    pub zones: Vec<String>,
    pub protected_members: Vec<String>,
    pub archive_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupCounts {
    pub evaluated: usize,
    pub matched: usize,
    pub excluded: usize,
    pub held: usize,
    pub deferred: usize,
}

impl CleanupCounts {
    fn tally(candidates: &[CleanupCandidate]) -> Self {
        let mut counts = Self {
            evaluated: candidates.len(),
            matched: 0,
            excluded: 0,
            held: 0,
            deferred: 0,
        };
        for candidate in candidates {
            match candidate.action {
                CleanupAction::Remove
                | CleanupAction::Archive
                | CleanupAction::ArchiveBeforeRemoval => counts.matched += 1,
                CleanupAction::Excluded => counts.excluded += 1,
                CleanupAction::Held => counts.held += 1,
                CleanupAction::Deferred => counts.deferred += 1,
            }
        }
        counts
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalHold {
    pub signal: String,
    pub state: SignalUsability,
    pub source: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPreview {
    pub schema_version: u32,
    pub policy_id: String,
    pub policy_revision: u64,
    pub policy_name: String,
    pub job: CleanupJobKind,
    pub cluster_id: String,
    pub state: PreviewState,
    /// This slice never writes. Applying a preview is a later, separate step
    /// that must revalidate on the game thread.
    pub dry_run: bool,
    pub evaluated_at_unix_ms: u64,
    pub captured_at_unix_ms: u64,
    pub batch_limit: usize,
    pub signal_holds: Vec<SignalHold>,
    pub counts: CleanupCounts,
    pub candidates: Vec<CleanupCandidate>,
}

impl CleanupPreview {
    /// Subjects one run would process. A later, overlapping job treats these as
    /// claimed and defers them with `deferred-overlapping-run`.
    pub fn claims(&self) -> BTreeMap<String, String> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.action.is_match())
            .map(|candidate| (candidate.subject_id.clone(), self.policy_id.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevalidationChange {
    pub subject_id: String,
    pub previous_action: CleanupAction,
    pub current_action: CleanupAction,
    pub still_eligible: bool,
    pub reasons: Vec<CleanupReason>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupRevalidation {
    pub evaluated_at_unix_ms: u64,
    pub preview: CleanupPreview,
    pub changes: Vec<RevalidationChange>,
}

struct Facts {
    owner: Option<String>,
    blocks: Option<u64>,
    age_ms: Option<u64>,
    idle_ms: Option<u64>,
    nearest_player: Option<(String, f64)>,
    zones: Vec<String>,
    archive_id: Option<String>,
}

enum Outcome {
    Matched,
    Excluded(CleanupReason),
    Held(CleanupReason),
}

impl CleanupPolicy {
    /// Evaluate one policy against one snapshot. Read-only: no entity, signal or
    /// archive in the snapshot is modified.
    pub fn evaluate(
        &self,
        snapshot: &CleanupSnapshot,
        evaluated_at_unix_ms: u64,
        claims: &BTreeMap<String, String>,
    ) -> CleanupPreview {
        let mut preview = CleanupPreview {
            schema_version: CLEANUP_SCHEMA_VERSION,
            policy_id: self.id.clone(),
            policy_revision: self.revision,
            policy_name: self.name.clone(),
            job: self.job,
            cluster_id: snapshot.cluster_id.clone(),
            state: if self.enabled {
                PreviewState::Ready
            } else {
                PreviewState::Disabled
            },
            dry_run: true,
            evaluated_at_unix_ms,
            captured_at_unix_ms: snapshot.captured_at_unix_ms,
            batch_limit: self.batch_limit,
            signal_holds: Vec::new(),
            counts: CleanupCounts::tally(&[]),
            candidates: Vec::new(),
        };
        if !self.enabled {
            return preview;
        }

        preview.signal_holds = self.signal_holds(snapshot, evaluated_at_unix_ms);
        let mut candidates = match self.job {
            CleanupJobKind::FloatingItems => snapshot
                .floating_items
                .iter()
                .map(|item| self.evaluate_item(item, snapshot, evaluated_at_unix_ms, claims))
                .collect::<Vec<_>>(),
            CleanupJobKind::GridGroups | CleanupJobKind::GridBackup => snapshot
                .grid_groups
                .iter()
                .map(|group| self.evaluate_group(group, snapshot, evaluated_at_unix_ms, claims))
                .collect::<Vec<_>>(),
        };
        candidates.sort_by(|left, right| left.subject_id.cmp(&right.subject_id));

        if preview.signal_holds.is_empty() {
            apply_batch_limit(&mut candidates, self.batch_limit);
        } else {
            // A required signal is unusable: every affected subject is held,
            // including subjects that would otherwise be excluded. Nothing can
            // be authorized from a snapshot whose protections are unknown.
            for candidate in &mut candidates {
                candidate.action = CleanupAction::Held;
                candidate.reasons = preview
                    .signal_holds
                    .iter()
                    .map(|hold| CleanupReason {
                        code: hold.state.reason_code(),
                        detail: Some(match &hold.note {
                            Some(note) => format!("{}: {note}", hold.signal),
                            None => hold.signal.clone(),
                        }),
                        member: None,
                    })
                    .collect();
                candidate.protected_members.clear();
            }
        }
        preview.counts = CleanupCounts::tally(&candidates);
        preview.candidates = candidates;
        preview
    }

    /// Re-run a policy and compare the new result with the preview an operator
    /// approved. Subjects that were eligible and no longer are carry the new
    /// reason codes plus a transition code such as `player-entered-range`.
    pub fn revalidate(
        &self,
        previous: &CleanupPreview,
        snapshot: &CleanupSnapshot,
        evaluated_at_unix_ms: u64,
        claims: &BTreeMap<String, String>,
    ) -> CleanupRevalidation {
        let preview = self.evaluate(snapshot, evaluated_at_unix_ms, claims);
        let mut changes = Vec::new();
        for approved in &previous.candidates {
            if !approved.action.is_match() {
                continue;
            }
            let Some(current) = preview
                .candidates
                .iter()
                .find(|candidate| candidate.subject_id == approved.subject_id)
            else {
                changes.push(RevalidationChange {
                    subject_id: approved.subject_id.clone(),
                    previous_action: approved.action,
                    current_action: CleanupAction::Held,
                    still_eligible: false,
                    reasons: vec![reason("subject-missing")],
                });
                continue;
            };
            if current.action.is_match() {
                changes.push(RevalidationChange {
                    subject_id: approved.subject_id.clone(),
                    previous_action: approved.action,
                    current_action: current.action,
                    still_eligible: true,
                    reasons: Vec::new(),
                });
                continue;
            }
            let mut reasons = current.reasons.clone();
            let entered_range = self.filters.min_player_distance_m.is_some_and(|minimum| {
                approved
                    .nearest_player_m
                    .is_some_and(|before| before >= minimum)
                    && current
                        .reasons
                        .iter()
                        .any(|reason| reason.code == "player-in-range")
            });
            if entered_range
                && !reasons
                    .iter()
                    .any(|reason| reason.code == "player-entered-range")
            {
                reasons.push(reason("player-entered-range"));
            }
            changes.push(RevalidationChange {
                subject_id: approved.subject_id.clone(),
                previous_action: approved.action,
                current_action: current.action,
                still_eligible: false,
                reasons,
            });
        }
        CleanupRevalidation {
            evaluated_at_unix_ms,
            preview,
            changes,
        }
    }

    fn signal_holds(
        &self,
        snapshot: &CleanupSnapshot,
        evaluated_at_unix_ms: u64,
    ) -> Vec<SignalHold> {
        let mut holds = Vec::new();
        let mut required: Vec<String> = self.required_signals.clone();
        for provider in &self.required_zone_providers {
            let id = zone_signal_id(provider);
            if !required.contains(&id) {
                required.push(id);
            }
        }
        for id in required {
            let signal = snapshot.signal(&id);
            let state = signal
                .map(|signal| signal.usability(evaluated_at_unix_ms))
                .unwrap_or(SignalUsability::Missing);
            if state == SignalUsability::Fresh {
                continue;
            }
            holds.push(SignalHold {
                note: Some(match state {
                    SignalUsability::Missing => format!("no {id} observation was published"),
                    SignalUsability::Stale => {
                        format!("{id} is older than its allowed age; protections are unknown")
                    }
                    SignalUsability::Fresh => String::new(),
                }),
                source: signal.map(|signal| signal.source.clone()),
                state,
                signal: id,
            });
        }
        holds
    }

    fn evaluate_group(
        &self,
        group: &GridGroup,
        snapshot: &CleanupSnapshot,
        evaluated_at_unix_ms: u64,
        claims: &BTreeMap<String, String>,
    ) -> CleanupCandidate {
        let facts = group_facts(group, snapshot, evaluated_at_unix_ms);
        let mut candidate = CleanupCandidate {
            subject_id: group.id.clone(),
            subject_kind: "grid-group",
            members: group
                .members
                .iter()
                .map(|member| member.grid_id.clone())
                .collect(),
            action: CleanupAction::Excluded,
            reasons: Vec::new(),
            owner: facts.owner.clone(),
            blocks: facts.blocks,
            age_ms: facts.age_ms,
            idle_ms: facts.idle_ms,
            nearest_player_m: facts.nearest_player.as_ref().map(|(_, metres)| *metres),
            zones: facts.zones.clone(),
            protected_members: Vec::new(),
            archive_id: facts.archive_id.clone(),
        };
        match self.decide_group(group, &facts, snapshot, claims) {
            Ok((action, reasons)) => {
                candidate.action = action;
                candidate.reasons = reasons;
            }
            Err((action, reason)) => {
                candidate.action = action;
                if let Some(member) = &reason.member {
                    candidate.protected_members.push(member.clone());
                }
                candidate.reasons = vec![reason];
            }
        }
        candidate
    }

    fn decide_group(
        &self,
        group: &GridGroup,
        facts: &Facts,
        snapshot: &CleanupSnapshot,
        claims: &BTreeMap<String, String>,
    ) -> Result<(CleanupAction, Vec<CleanupReason>), (CleanupAction, CleanupReason)> {
        // 0. L2-24 (owner's rule): an economy trade station is never cleaned up or archived,
        // whatever the policy says. One station member holds the whole group.
        for member in &group.members {
            if member.economy_station == Some(true) {
                return Err((
                    CleanupAction::Held,
                    reason_member(
                        "economy-station",
                        &member.grid_id,
                        "an economy trade station is always left alone",
                    ),
                ));
            }
        }

        // 0b. L2-26: the policy's own exemptions hold the whole group, before every other
        // check. Never a removal and never a backup.
        if let Some(hold) = exemption_hold(&self.filters, group) {
            return Err((CleanupAction::Held, hold));
        }

        // 1. Another scheduled run owns this subject.
        for id in std::iter::once(&group.id).chain(group.members.iter().map(|m| &m.grid_id)) {
            if let Some(owner) = claims.get(id)
                && owner != &self.id
            {
                return Err((
                    CleanupAction::Deferred,
                    reason_with("deferred-overlapping-run", format!("claimed by {owner}")),
                ));
            }
        }

        // 2. Authority state gates every job, including backup: a grid inside a
        // live transfer is not a stable group.
        for member in &group.members {
            match member.in_transfer {
                Some(true) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_member(
                            "in-transfer",
                            &member.grid_id,
                            "member is in a live transfer",
                        ),
                    ));
                }
                None => {
                    return Err((
                        CleanupAction::Held,
                        reason_member(
                            "authority-unknown",
                            &member.grid_id,
                            "no authority reading for this member",
                        ),
                    ));
                }
                Some(false) => {}
            }
        }

        // 3. Occupancy protects removals. A backup may capture an occupied grid;
        // it never removes one.
        if self.job == CleanupJobKind::GridGroups {
            for member in &group.members {
                match member.occupied {
                    Some(true) => {
                        return Err((
                            CleanupAction::Excluded,
                            reason_member("occupied", &member.grid_id, "member is occupied"),
                        ));
                    }
                    None => {
                        return Err((
                            CleanupAction::Held,
                            reason_member(
                                "occupancy-unknown",
                                &member.grid_id,
                                "occupancy was not observed for this member",
                            ),
                        ));
                    }
                    Some(false) => {}
                }
            }
        }

        // 4. Zone protection is evaluated for every member, so a group that
        // intersects a boundary is protected as a whole.
        if self.filters.protect_zones && self.job == CleanupJobKind::GridGroups {
            for member in &group.members {
                for zone in containing_zones(member.position, &snapshot.zones) {
                    match zone.active {
                        Some(true) => {
                            return Err((
                                CleanupAction::Excluded,
                                reason_member(
                                    "protected-zone",
                                    &member.grid_id,
                                    format!("zone {} ({})", zone.id, zone.provider),
                                ),
                            ));
                        }
                        None => {
                            return Err((
                                CleanupAction::Held,
                                reason_member(
                                    "zone-state-unknown",
                                    &member.grid_id,
                                    format!("zone {} did not report whether it protects", zone.id),
                                ),
                            ));
                        }
                        Some(false) => {}
                    }
                }
            }
        }

        // 5. Ownership applies to every member.
        for member in &group.members {
            match self.owner_outcome(&member.owner) {
                Outcome::Matched => {}
                Outcome::Excluded(reason) => {
                    return Err((
                        CleanupAction::Excluded,
                        with_member(reason, &member.grid_id),
                    ));
                }
                Outcome::Held(reason) => {
                    return Err((CleanupAction::Held, with_member(reason, &member.grid_id)));
                }
            }
        }

        // 6. Power applies to every member: a powered control grid keeps the
        // group. A backup ignores power because it does not remove anything.
        if self.job == CleanupJobKind::GridGroups {
            for member in &group.members {
                match power_outcome(self.filters.power, member.powered) {
                    Outcome::Matched => {}
                    Outcome::Excluded(reason) => {
                        return Err((
                            CleanupAction::Excluded,
                            with_member(reason, &member.grid_id),
                        ));
                    }
                    Outcome::Held(reason) => {
                        return Err((CleanupAction::Held, with_member(reason, &member.grid_id)));
                    }
                }
            }
        }

        // 7. Size, age, activity and player distance are group facts.
        if let Some(minimum) = self.filters.min_blocks {
            match facts.blocks {
                Some(blocks) if blocks >= minimum => {}
                Some(blocks) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_with("size-below-minimum", format!("{blocks} < {minimum} blocks")),
                    ));
                }
                None => return Err((CleanupAction::Held, reason("size-unknown"))),
            }
        }
        if let Some(maximum) = self.filters.max_blocks {
            match facts.blocks {
                Some(blocks) if blocks <= maximum => {}
                Some(blocks) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_with("size-above-maximum", format!("{blocks} > {maximum} blocks")),
                    ));
                }
                None => return Err((CleanupAction::Held, reason("size-unknown"))),
            }
        }
        if let Some(minimum) = self.filters.min_age_ms {
            match facts.age_ms {
                Some(age) if age >= minimum => {}
                Some(age) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_with("too-young", format!("age {age} ms < {minimum} ms")),
                    ));
                }
                None => return Err((CleanupAction::Held, reason("age-unknown"))),
            }
        }
        if let Some(max_idle) = self.filters.max_idle_ms {
            match facts.idle_ms {
                Some(idle) if idle >= max_idle => {}
                Some(idle) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_with("recent-activity", format!("idle {idle} ms < {max_idle} ms")),
                    ));
                }
                None => return Err((CleanupAction::Held, reason("activity-unknown"))),
            }
        }
        if let Some(minimum) = self.filters.min_player_distance_m {
            match &facts.nearest_player {
                Some((_, metres)) if *metres >= minimum => {}
                Some((player, metres)) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_with(
                            "player-in-range",
                            format!("{player} is {metres:.1} m away; minimum {minimum:.1} m"),
                        ),
                    ));
                }
                None => {
                    return Err((CleanupAction::Held, reason("presence-unavailable")));
                }
            }
        }

        // 8a. L2-24 (owner's rule): only player grids are backed up. A group with no
        // player-owned member (NPC, encounter or unowned) is removed per policy without
        // an archive, and a backup job skips it.
        if !is_player_group(group) {
            return match self.job {
                CleanupJobKind::GridBackup => {
                    Err((CleanupAction::Excluded, reason("not-a-player-grid")))
                }
                _ => Ok((
                    CleanupAction::Remove,
                    vec![reason("matched-policy"), reason("not-a-player-grid")],
                )),
            };
        }

        // 8. Archive-before-removal needs a verified archive for this exact
        // group. A missing or unverified snapshot is a hold, never a delete.
        if self.job == CleanupJobKind::GridGroups && self.archive_before_removal {
            let Some(archive) = snapshot
                .archives
                .iter()
                .find(|archive| archive.subject_id == group.id)
            else {
                return Err((CleanupAction::Held, reason("archive-required")));
            };
            if !archive.verified {
                return Err((
                    CleanupAction::Held,
                    reason_with(
                        "archive-unverified",
                        format!("archive {}", archive.archive_id),
                    ),
                ));
            }
            if archive.archive_id.trim().is_empty() {
                return Err((CleanupAction::Held, reason("archive-invalid")));
            }
            let Some(manifest) = group.manifest_sha256.as_deref() else {
                return Err((CleanupAction::Held, reason("archive-manifest-unknown")));
            };
            if archive.manifest_sha256 != manifest {
                return Err((
                    CleanupAction::Held,
                    reason_with(
                        "archive-mismatch",
                        format!("archive {} has a different manifest", archive.archive_id),
                    ),
                ));
            }
            return Ok((
                CleanupAction::ArchiveBeforeRemoval,
                vec![
                    reason("matched-policy"),
                    reason_with("archive-verified", archive.archive_id.clone()),
                ],
            ));
        }

        match self.job {
            CleanupJobKind::GridBackup => {
                Ok((CleanupAction::Archive, vec![reason("matched-backup")]))
            }
            _ => Ok((CleanupAction::Remove, vec![reason("matched-policy")])),
        }
    }

    fn evaluate_item(
        &self,
        item: &FloatingItem,
        snapshot: &CleanupSnapshot,
        evaluated_at_unix_ms: u64,
        claims: &BTreeMap<String, String>,
    ) -> CleanupCandidate {
        let nearest = nearest_player(item.position, &snapshot.players);
        let mut candidate = CleanupCandidate {
            subject_id: item.id.clone(),
            subject_kind: "floating-item",
            members: Vec::new(),
            action: CleanupAction::Excluded,
            reasons: Vec::new(),
            owner: item.owner.id.clone(),
            blocks: None,
            age_ms: item
                .dropped_at_unix_ms
                .map(|dropped| evaluated_at_unix_ms.saturating_sub(dropped)),
            idle_ms: item
                .last_activity_unix_ms
                .map(|active| evaluated_at_unix_ms.saturating_sub(active)),
            nearest_player_m: nearest.as_ref().map(|(_, metres)| *metres),
            zones: containing_zones(item.position, &snapshot.zones)
                .into_iter()
                .map(|zone| zone.id.clone())
                .collect(),
            protected_members: Vec::new(),
            archive_id: None,
        };
        match self.decide_item(item, snapshot, evaluated_at_unix_ms, &nearest, claims) {
            Ok((action, reasons)) => {
                candidate.action = action;
                candidate.reasons = reasons;
            }
            Err((action, reason)) => {
                candidate.action = action;
                candidate.reasons = vec![reason];
            }
        }
        candidate
    }

    fn decide_item(
        &self,
        item: &FloatingItem,
        snapshot: &CleanupSnapshot,
        evaluated_at_unix_ms: u64,
        nearest: &Option<(String, f64)>,
        claims: &BTreeMap<String, String>,
    ) -> Result<(CleanupAction, Vec<CleanupReason>), (CleanupAction, CleanupReason)> {
        if let Some(owner) = claims.get(&item.id)
            && owner != &self.id
        {
            return Err((
                CleanupAction::Deferred,
                reason_with("deferred-overlapping-run", format!("claimed by {owner}")),
            ));
        }

        if let Some(allowed) = &self.filters.item_subtypes
            && !allowed.contains(&item.subtype)
        {
            return Err((
                CleanupAction::Excluded,
                reason_with("subtype-not-selected", item.subtype.clone()),
            ));
        }

        match self.owner_outcome(&item.owner) {
            Outcome::Matched => {}
            Outcome::Excluded(reason) => return Err((CleanupAction::Excluded, reason)),
            Outcome::Held(reason) => return Err((CleanupAction::Held, reason)),
        }

        if let Some(minimum) = self.filters.min_player_distance_m {
            match nearest {
                Some((_, metres)) if *metres >= minimum => {}
                Some((player, metres)) => {
                    return Err((
                        CleanupAction::Excluded,
                        reason_with(
                            "player-in-range",
                            format!("{player} is {metres:.1} m away; minimum {minimum:.1} m"),
                        ),
                    ));
                }
                None => return Err((CleanupAction::Held, reason("presence-unavailable"))),
            }
        }

        if let Some(minimum) = self.filters.min_age_ms {
            match item.dropped_at_unix_ms {
                Some(dropped) => {
                    let age = evaluated_at_unix_ms.saturating_sub(dropped);
                    if age < minimum {
                        return Err((
                            CleanupAction::Excluded,
                            reason_with("too-young", format!("age {age} ms < {minimum} ms")),
                        ));
                    }
                }
                None => return Err((CleanupAction::Held, reason("age-unknown"))),
            }
        }

        if let Some(max_idle) = self.filters.max_idle_ms {
            match item.last_activity_unix_ms {
                Some(active) => {
                    let idle = evaluated_at_unix_ms.saturating_sub(active);
                    if idle < max_idle {
                        return Err((
                            CleanupAction::Excluded,
                            reason_with(
                                "recent-activity",
                                format!("idle {idle} ms < {max_idle} ms"),
                            ),
                        ));
                    }
                }
                None => return Err((CleanupAction::Held, reason("activity-unknown"))),
            }
        }

        if self.filters.protect_zones {
            for zone in containing_zones(item.position, &snapshot.zones) {
                match zone.active {
                    Some(true) => {
                        return Err((
                            CleanupAction::Excluded,
                            reason_with(
                                "protected-zone",
                                format!("zone {} ({})", zone.id, zone.provider),
                            ),
                        ));
                    }
                    None => {
                        return Err((
                            CleanupAction::Held,
                            reason_with(
                                "zone-state-unknown",
                                format!("zone {} did not report whether it protects", zone.id),
                            ),
                        ));
                    }
                    Some(false) => {}
                }
            }
        }

        Ok((CleanupAction::Remove, vec![reason("matched-floating-item")]))
    }

    fn owner_outcome(&self, owner: &OwnerRef) -> Outcome {
        if matches!(self.filters.ownership, OwnershipFilter::Any) {
            return Outcome::Matched;
        }
        if owner.kind == OwnerKind::Unknown {
            return Outcome::Held(reason("ownership-unknown"));
        }
        let matched = match &self.filters.ownership {
            OwnershipFilter::Any => true,
            OwnershipFilter::Unowned => owner.kind == OwnerKind::Unowned,
            OwnershipFilter::AnyOwned => owner.kind != OwnerKind::Unowned,
            OwnershipFilter::NpcOwned => {
                matches!(owner.kind, OwnerKind::Npc | OwnerKind::Encounter)
            }
            OwnershipFilter::OwnerIds(ids) => owner
                .id
                .as_ref()
                .is_some_and(|id| ids.iter().any(|candidate| candidate == id)),
        };
        if matched {
            Outcome::Matched
        } else {
            Outcome::Excluded(reason_with(
                "owner-not-selected",
                owner
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("{:?}", owner.kind).to_lowercase()),
            ))
        }
    }
}

fn with_member(mut reason: CleanupReason, member: &str) -> CleanupReason {
    if reason.member.is_none() {
        reason.member = Some(member.to_owned());
    }
    reason
}

fn power_outcome(filter: PowerFilter, powered: Option<bool>) -> Outcome {
    match filter {
        PowerFilter::Any => Outcome::Matched,
        PowerFilter::Powered => match powered {
            Some(true) => Outcome::Matched,
            Some(false) => Outcome::Excluded(reason("power-not-selected")),
            None => Outcome::Held(reason("power-unknown")),
        },
        PowerFilter::Unpowered => match powered {
            Some(false) => Outcome::Matched,
            Some(true) => Outcome::Excluded(reason("power-not-selected")),
            None => Outcome::Held(reason("power-unknown")),
        },
    }
}

/// L2-24: a player grid has at least one member a player owns (the plugin reports a
/// member "player" when one of its big owners has a Steam account). Unknown or mixed
/// ownership counts as a player grid, so it is archived (the safe side).
pub fn is_player_group(group: &GridGroup) -> bool {
    group.members.iter().any(|member| {
        matches!(
            member.owner.kind,
            OwnerKind::Player | OwnerKind::Faction | OwnerKind::Unknown
        )
    })
}

fn group_facts(group: &GridGroup, snapshot: &CleanupSnapshot, now: u64) -> Facts {
    let mut owner: Option<(OwnerKind, Option<String>)> = None;
    let mut blocks: Option<u64> = Some(0);
    let mut newest_built: Option<u64> = None;
    let mut newest_activity: Option<u64> = None;
    let mut age_unknown = false;
    let mut idle_unknown = false;
    let mut nearest: Option<(String, f64)> = None;
    let mut zones: BTreeSet<String> = BTreeSet::new();

    for member in &group.members {
        let identity = (member.owner.kind, member.owner.id.clone());
        owner = match owner {
            None => Some(identity),
            Some(existing) if existing == identity => Some(existing),
            Some(_) => Some((OwnerKind::Unknown, None)),
        };
        blocks = match (blocks, member.blocks) {
            (Some(total), Some(count)) => Some(total.saturating_add(count)),
            _ => None,
        };
        match member.built_at_unix_ms {
            Some(built) => {
                newest_built = Some(newest_built.map_or(built, |newest| newest.max(built)))
            }
            None => age_unknown = true,
        }
        match member.last_activity_unix_ms {
            Some(active) => {
                newest_activity = Some(newest_activity.map_or(active, |newest| newest.max(active)));
            }
            None => idle_unknown = true,
        }
        if let Some((player, metres)) = nearest_player(member.position, &snapshot.players) {
            nearest = match nearest {
                Some((existing, best)) if best <= metres => Some((existing, best)),
                _ => Some((player, metres)),
            };
        }
        for zone in containing_zones(member.position, &snapshot.zones) {
            zones.insert(zone.id.clone());
        }
    }

    if age_unknown {
        newest_built = None;
    }
    if idle_unknown {
        newest_activity = None;
    }

    Facts {
        owner: owner.and_then(
            |(kind, id)| {
                if kind == OwnerKind::Unowned { None } else { id }
            },
        ),
        blocks,
        age_ms: newest_built.map(|built| now.saturating_sub(built)),
        idle_ms: newest_activity.map(|active| now.saturating_sub(active)),
        nearest_player: nearest,
        zones: zones.into_iter().collect(),
        archive_id: snapshot
            .archives
            .iter()
            .find(|archive| archive.subject_id == group.id)
            .map(|archive| archive.archive_id.clone()),
    }
}

fn nearest_player(position: [f64; 3], players: &[PlayerPosition]) -> Option<(String, f64)> {
    players
        .iter()
        .map(|player| (player.id.clone(), distance(position, player.position)))
        .min_by(|left, right| left.1.total_cmp(&right.1))
}

fn distance(left: [f64; 3], right: [f64; 3]) -> f64 {
    let dx = left[0] - right[0];
    let dy = left[1] - right[1];
    let dz = left[2] - right[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Zone membership is inclusive at the radius: a group on the boundary is
/// protected. The live adapter must confirm the mod's own boundary rule.
fn containing_zones(position: [f64; 3], zones: &[ProtectionZone]) -> Vec<&ProtectionZone> {
    zones
        .iter()
        .filter(|zone| distance(position, zone.center) <= zone.radius_m)
        .collect()
}

fn apply_batch_limit(candidates: &mut [CleanupCandidate], limit: usize) {
    let mut matched = 0usize;
    for candidate in candidates {
        if !candidate.action.is_match() {
            continue;
        }
        if matched >= limit {
            candidate.action = CleanupAction::Deferred;
            candidate.reasons = vec![reason_with(
                "batch-limit-reached",
                format!("batch limit is {limit}"),
            )];
        } else {
            matched += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Schedule model
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CleanupSchedule {
    pub interval: NonZeroU64,
    pub first_run_at_unix_ms: u64,
}

impl CleanupSchedule {
    /// The most recent scheduled slot at or before `now`, or the first slot when
    /// `now` is before the first run.
    pub fn slot_at(&self, now_unix_ms: u64) -> u64 {
        if now_unix_ms <= self.first_run_at_unix_ms {
            return self.first_run_at_unix_ms;
        }
        let interval = self.interval.get();
        let elapsed = now_unix_ms - self.first_run_at_unix_ms;
        self.first_run_at_unix_ms + (elapsed / interval) * interval
    }

    pub fn next_run_at(&self, now_unix_ms: u64) -> u64 {
        let slot = self.slot_at(now_unix_ms);
        if slot > now_unix_ms {
            slot
        } else {
            slot.saturating_add(self.interval.get())
        }
    }

    pub fn due_at(&self, now_unix_ms: u64) -> Option<u64> {
        (now_unix_ms >= self.first_run_at_unix_ms).then(|| self.slot_at(now_unix_ms))
    }
}

#[derive(Clone, Debug)]
pub struct CleanupJob {
    pub id: String,
    pub policy_id: String,
    pub kind: CleanupJobKind,
    pub schedule: CleanupSchedule,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DueRun {
    pub job_id: String,
    pub policy_id: String,
    pub kind: CleanupJobKind,
    pub scheduled_at_unix_ms: u64,
}

/// Every job whose current slot is due. Jobs are independent: one job's
/// schedule never advances or suppresses another's.
pub fn due_jobs(jobs: &[CleanupJob], now_unix_ms: u64) -> Vec<DueRun> {
    jobs.iter()
        .filter_map(|job| {
            job.schedule
                .due_at(now_unix_ms)
                .map(|scheduled_at_unix_ms| DueRun {
                    job_id: job.id.clone(),
                    policy_id: job.policy_id.clone(),
                    kind: job.kind,
                    scheduled_at_unix_ms,
                })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStart {
    Started {
        run_id: u64,
        job_id: String,
        scheduled_at_unix_ms: u64,
    },
    /// The same job and slot were already started (a duplicate request or a
    /// retried tick).
    Duplicate {
        job_id: String,
        scheduled_at_unix_ms: u64,
    },
    /// A run for this job is still unfinished.
    InProgress { job_id: String, run_id: u64 },
}

#[derive(Default)]
pub struct RunRegistry {
    slots: BTreeSet<(String, u64)>,
    active: BTreeMap<String, u64>,
    next_run_id: u64,
}

impl RunRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(&mut self, job_id: &str, scheduled_at_unix_ms: u64) -> RunStart {
        if self
            .slots
            .contains(&(job_id.to_owned(), scheduled_at_unix_ms))
        {
            return RunStart::Duplicate {
                job_id: job_id.to_owned(),
                scheduled_at_unix_ms,
            };
        }
        if let Some(run_id) = self.active.get(job_id) {
            return RunStart::InProgress {
                job_id: job_id.to_owned(),
                run_id: *run_id,
            };
        }
        self.next_run_id += 1;
        let run_id = self.next_run_id;
        self.slots.insert((job_id.to_owned(), scheduled_at_unix_ms));
        self.active.insert(job_id.to_owned(), run_id);
        RunStart::Started {
            run_id,
            job_id: job_id.to_owned(),
            scheduled_at_unix_ms,
        }
    }

    pub fn finish(&mut self, run_id: u64) {
        self.active.retain(|_, active| *active != run_id);
    }

    pub fn active_run(&self, job_id: &str) -> Option<u64> {
        self.active.get(job_id).copied()
    }
}
