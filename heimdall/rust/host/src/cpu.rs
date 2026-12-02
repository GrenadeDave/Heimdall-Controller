//! Core and priority planner: where each Keen server runs, and at what priority.
//!
//! Off by default (`[cpu] planner = "off"`). Windows then schedules every
//! server anywhere, as Keen's default leaves it. With the planner on:
//!
//! - **Topology** comes from `GetLogicalProcessorInformationEx`: physical
//!   cores and their SMT siblings, L3 (CCD) groups and NUMA nodes. CPU Set IDs
//!   come from `GetSystemCpuSetInformation`.
//! - **Reserve:** the first `reserve_cores` physical cores (both siblings) are
//!   left to Windows, the Controller and the supervisor.
//! - **Placement:** each server gets its own physical cores, both siblings, so
//!   no two servers' game threads share a core. A server's cores come from one
//!   L3 group when the topology has several. The plan is a pure function of
//!   the topology, the server list (in config order) and the settings, so
//!   every restart gets the same cores.
//! - **Overcommit:** with more servers than free physical cores, the first
//!   servers get one core each and the rest are marked **shared**: they may
//!   run on any free core, and a warning says so.
//! - **Apply:** `cpu-sets` (default) sets the process's default CPU Sets
//!   (`SetProcessDefaultCpuSets`): a strong preference Windows can still
//!   override in an emergency. `affinity` is the opt-in hard
//!   `SetProcessAffinityMask` fallback (one processor group only). Priority
//!   class by role: home and sector servers Above Normal, lobby and
//!   standalone Normal; an instance may override with `priority`, never High
//!   or Realtime. Applied after every launch and adoption, and logged.
//! - **Reversible:** turning the planner off and restarting a server leaves it
//!   with no CPU Sets and Normal priority, which is Windows' default.

use serde::Serialize;

/// One logical processor: its processor group and index within that group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Logical {
    pub group: u16,
    pub index: u8,
}

/// One physical core and its SMT siblings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Core {
    pub logical: Vec<Logical>,
    /// 0 is the most efficient class; higher is faster (hybrid CPUs).
    pub efficiency: u8,
    /// Index into the L3 (last-level cache) groups, 0 when none were reported.
    pub l3: usize,
    pub numa: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    /// Sorted by (NUMA node, L3 group, first logical processor).
    pub cores: Vec<Core>,
    pub l3_groups: usize,
    pub numa_nodes: usize,
}

impl Topology {
    pub fn logical_count(&self) -> usize {
        self.cores.iter().map(|core| core.logical.len()).sum()
    }

    /// e.g. "8 cores, 16 threads, 1 L3 group, 1 NUMA node".
    pub fn describe(&self) -> String {
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        format!(
            "{}, {}, {}, {}",
            plural(self.cores.len(), "core", "cores"),
            plural(self.logical_count(), "thread", "threads"),
            plural(self.l3_groups, "L3 group", "L3 groups"),
            plural(self.numa_nodes, "NUMA node", "NUMA nodes"),
        )
    }
}

// --- Parsing `GetLogicalProcessorInformationEx(RelationAll)` -------------

const RELATION_CORE: u32 = 0;
const RELATION_NUMA: u32 = 1;
const RELATION_CACHE: u32 = 2;
const RELATION_NUMA_EX: u32 = 6;
/// Offset of `GroupCount` and the first `GROUP_AFFINITY` in each record.
const CORE_GROUPS: usize = 30;
const NUMA_GROUPS: usize = 30;
const CACHE_GROUPS: usize = 38;
const GROUP_AFFINITY: usize = 16;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// The logical processors named by a record's `GROUP_AFFINITY` array.
fn masks(record: &[u8], count_at: usize) -> Option<Vec<Logical>> {
    // Before Windows 10 1809 the NUMA and cache counts were reserved (0)
    // and exactly one GROUP_AFFINITY followed.
    let count = usize::from(u16_at(record, count_at)?).max(1);
    let mut logical = Vec::new();
    for slot in 0..count {
        let at = count_at + 2 + slot * GROUP_AFFINITY;
        let mask = u64_at(record, at)?;
        let group = u16_at(record, at + 8)?;
        for bit in 0..64u8 {
            if mask & (1u64 << bit) != 0 {
                logical.push(Logical { group, index: bit });
            }
        }
    }
    Some(logical)
}

/// Parse a `RelationAll` buffer into a topology.
pub fn parse_topology(buffer: &[u8]) -> Result<Topology, String> {
    let bad = |what: &str| format!("unreadable processor information: {what}");
    let mut cores: Vec<(Vec<Logical>, u8)> = Vec::new();
    let mut l3: Vec<Vec<Logical>> = Vec::new();
    let mut numa: Vec<(u32, Vec<Logical>)> = Vec::new();
    let mut at = 0;
    while at < buffer.len() {
        let kind = u32_at(buffer, at).ok_or_else(|| bad("truncated header"))?;
        let size = u32_at(buffer, at + 4).ok_or_else(|| bad("truncated header"))? as usize;
        if size < 8 || at + size > buffer.len() {
            return Err(bad("record size"));
        }
        let record = &buffer[at..at + size];
        match kind {
            RELATION_CORE => {
                let efficiency = *record.get(9).ok_or_else(|| bad("core"))?;
                cores.push((
                    masks(record, CORE_GROUPS).ok_or_else(|| bad("core"))?,
                    efficiency,
                ));
            }
            RELATION_NUMA | RELATION_NUMA_EX => {
                let node = u32_at(record, 8).ok_or_else(|| bad("NUMA node"))?;
                numa.push((
                    node,
                    masks(record, NUMA_GROUPS).ok_or_else(|| bad("NUMA node"))?,
                ));
            }
            RELATION_CACHE if record.get(8) == Some(&3) => {
                l3.push(masks(record, CACHE_GROUPS).ok_or_else(|| bad("cache"))?);
            }
            _ => {}
        }
        at += size;
    }
    if cores.is_empty() {
        return Err(bad("no processor cores"));
    }
    l3.sort();
    l3.dedup();
    numa.sort();
    numa.dedup_by(|a, b| a.0 == b.0);
    let mut built: Vec<Core> = cores
        .into_iter()
        .filter(|(logical, _)| !logical.is_empty())
        .map(|(mut logical, efficiency)| {
            logical.sort();
            let first = logical[0];
            let l3 = l3
                .iter()
                .position(|group| group.contains(&first))
                .unwrap_or(0);
            let numa = numa
                .iter()
                .find(|(_, group)| group.contains(&first))
                .map(|(node, _)| *node)
                .unwrap_or(0);
            Core {
                logical,
                efficiency,
                l3,
                numa,
            }
        })
        .collect();
    built.sort_by(|a, b| (a.numa, a.l3, a.logical[0]).cmp(&(b.numa, b.l3, b.logical[0])));
    Ok(Topology {
        cores: built,
        l3_groups: l3.len().max(1),
        numa_nodes: numa.len().max(1),
    })
}

/// Parse a `GetSystemCpuSetInformation` buffer: (CPU Set ID, logical processor).
pub fn parse_cpu_sets(buffer: &[u8]) -> Result<Vec<(u32, Logical)>, String> {
    let mut sets = Vec::new();
    let mut at = 0;
    while at < buffer.len() {
        let size = u32_at(buffer, at).ok_or("truncated CPU Set record")? as usize;
        if size < 20 || at + size > buffer.len() {
            return Err("bad CPU Set record size".into());
        }
        let record = &buffer[at..at + size];
        // Type 0 is CpuSetInformation.
        if u32_at(record, 4) == Some(0) {
            let id = u32_at(record, 8).ok_or("truncated CPU Set")?;
            let group = u16_at(record, 12).ok_or("truncated CPU Set")?;
            sets.push((
                id,
                Logical {
                    group,
                    index: record[14],
                },
            ));
        }
        at += size;
    }
    Ok(sets)
}

// --- The plan --------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Windows schedules everything (the default until measured).
    Off,
    /// Preferred cores via the process's default CPU Sets.
    CpuSets,
    /// Hard affinity mask: an opt-in fallback.
    Affinity,
    /// Priority by role only; Windows still picks the cores. For measuring
    /// which half of the planner does the work.
    PriorityOnly,
}

/// An instance's role, which sets its default priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Home,
    Sector,
    Lobby,
    #[default]
    Standalone,
}

/// The only priority classes Heimdall sets: never High or Realtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Priority {
    BelowNormal,
    Normal,
    AboveNormal,
}

impl Role {
    pub fn priority(self) -> Priority {
        match self {
            Role::Home | Role::Sector => Priority::AboveNormal,
            Role::Lobby | Role::Standalone => Priority::Normal,
        }
    }
}

/// A server's placement and this PC's CPU Set IDs, shared by its worker.
pub type Slot = Option<(Placement, std::sync::Arc<Vec<(u32, Logical)>>)>;

/// One server's place in the plan.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Placement {
    pub node: String,
    pub mode: Mode,
    pub role: Role,
    pub priority: Priority,
    /// Physical core numbers (positions in the sorted topology).
    pub cores: Vec<usize>,
    pub logical: Vec<Logical>,
    /// The L3 group, when all of the server's cores share one.
    pub l3: Option<usize>,
    /// Overcommitted: runs on any free core alongside other servers.
    pub shared: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    pub topology: String,
    pub reserved_cores: Vec<usize>,
    pub placements: Vec<Placement>,
    pub warnings: Vec<String>,
}

pub struct Request<'a> {
    pub mode: Mode,
    pub reserve_cores: usize,
    /// (node, role, priority override) in config order.
    pub nodes: &'a [(String, Role, Option<Priority>)],
}

/// Place every node. Deterministic: same topology and request, same plan.
pub fn plan(topology: &Topology, request: &Request) -> Plan {
    if request.mode == Mode::PriorityOnly {
        // No cores reserved or assigned: only each server's priority changes.
        return Plan {
            topology: topology.describe(),
            reserved_cores: Vec::new(),
            placements: request
                .nodes
                .iter()
                .map(|(node, role, priority)| Placement {
                    node: node.clone(),
                    mode: Mode::PriorityOnly,
                    role: *role,
                    priority: priority.unwrap_or(role.priority()),
                    cores: Vec::new(),
                    logical: Vec::new(),
                    l3: None,
                    shared: false,
                })
                .collect(),
            warnings: Vec::new(),
        };
    }
    let mut warnings = Vec::new();
    let total = topology.cores.len();
    let mut reserve = request.reserve_cores;
    if reserve >= total {
        reserve = total.saturating_sub(1);
        warnings.push(format!(
            "reserve_cores = {} leaves no core for servers on this {total}-core PC; reserving {reserve}",
            request.reserve_cores
        ));
    }
    let reserved: Vec<usize> = (0..reserve).collect();
    let free: Vec<usize> = (reserve..total).collect();
    // Free cores by L3 group, in topology order.
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for &core in &free {
        let l3 = topology.cores[core].l3;
        match groups.iter_mut().find(|(group, _)| *group == l3) {
            Some((_, cores)) => cores.push(core),
            None => groups.push((l3, vec![core])),
        }
    }
    let n = request.nodes.len();
    let mut assigned: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut shared = vec![false; n];
    if n > free.len() {
        warnings.push(format!(
            "{n} servers but {} free physical cores: {} share the free cores. Add cores or run fewer servers on this PC.",
            free.len(),
            n - free.len()
        ));
        for (slot, cores) in assigned.iter_mut().enumerate() {
            if slot < free.len() {
                cores.push(free[slot]);
            } else {
                shared[slot] = true;
            }
        }
    } else if n > 0 {
        // Spread the nodes over the L3 groups in proportion to their cores:
        // each node goes to the group with the most cores per node so far.
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); groups.len()];
        for node in 0..n {
            let best = (0..groups.len())
                .max_by(|&a, &b| {
                    let score = |g: usize| groups[g].1.len() as f64 / (members[g].len() + 1) as f64;
                    score(a)
                        .partial_cmp(&score(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(b.cmp(&a))
                })
                .unwrap_or(0);
            members[best].push(node);
        }
        for (group, nodes) in members.iter().enumerate() {
            if nodes.is_empty() {
                continue;
            }
            let cores = &groups[group].1;
            if cores.len() < nodes.len() {
                // Only when L3 groups are tiny and uneven: borrow below.
                continue;
            }
            let share = cores.len() / nodes.len();
            let extra = cores.len() % nodes.len();
            let mut next = 0;
            for (position, &node) in nodes.iter().enumerate() {
                let take = share + usize::from(position < extra);
                assigned[node] = cores[next..next + take].to_vec();
                next += take;
            }
        }
        // A node left without cores (an L3 group smaller than its nodes):
        // give it any free core nobody holds, across groups.
        let mut spare: Vec<usize> = free
            .iter()
            .copied()
            .filter(|core| !assigned.iter().any(|cores| cores.contains(core)))
            .collect();
        for cores in assigned.iter_mut().filter(|cores| cores.is_empty()) {
            if let Some(core) = spare.first().copied() {
                spare.remove(0);
                cores.push(core);
            }
        }
    }
    let all_free: Vec<Logical> = free
        .iter()
        .flat_map(|&core| topology.cores[core].logical.iter().copied())
        .collect();
    let placements = request
        .nodes
        .iter()
        .enumerate()
        .map(|(slot, (node, role, priority))| {
            let cores = assigned[slot].clone();
            let logical = if shared[slot] {
                all_free.clone()
            } else {
                cores
                    .iter()
                    .flat_map(|&core| topology.cores[core].logical.iter().copied())
                    .collect()
            };
            let groups: std::collections::BTreeSet<usize> =
                cores.iter().map(|&core| topology.cores[core].l3).collect();
            Placement {
                node: node.clone(),
                mode: request.mode,
                role: *role,
                priority: priority.unwrap_or(role.priority()),
                l3: (groups.len() == 1 && !shared[slot])
                    .then(|| groups.into_iter().next().unwrap_or(0)),
                cores,
                logical,
                shared: shared[slot],
            }
        })
        .collect();
    Plan {
        topology: topology.describe(),
        reserved_cores: reserved,
        placements,
        warnings,
    }
}

/// "cores 1-3 (threads 2-7), above-normal", for the log and the status page.
pub fn describe(placement: &Placement) -> String {
    let list = |values: Vec<usize>| -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut index = 0;
        while index < values.len() {
            let start = values[index];
            let mut end = start;
            while index + 1 < values.len() && values[index + 1] == end + 1 {
                index += 1;
                end = values[index];
            }
            parts.push(if start == end {
                start.to_string()
            } else {
                format!("{start}-{end}")
            });
            index += 1;
        }
        parts.join(",")
    };
    let threads = list(
        placement
            .logical
            .iter()
            .map(|logical| usize::from(logical.group) * 64 + usize::from(logical.index))
            .collect(),
    );
    let priority = match placement.priority {
        Priority::BelowNormal => "below-normal",
        Priority::Normal => "normal",
        Priority::AboveNormal => "above-normal",
    };
    if placement.mode == Mode::PriorityOnly {
        format!("any core, {priority}")
    } else if placement.shared {
        format!("shared (threads {threads}), {priority}")
    } else {
        format!(
            "cores {} (threads {threads}), {priority}",
            list(placement.cores.clone())
        )
    }
}

// --- Windows ---------------------------------------------------------------

#[cfg(windows)]
pub mod windows {
    use super::*;
    use windows_sys::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, FILETIME, GetLastError, HANDLE,
    };
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, GetSystemCpuSetInformation, RelationAll,
    };
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass,
        GetProcessDefaultCpuSets, GetProcessTimes, NORMAL_PRIORITY_CLASS, SetPriorityClass,
        SetProcessAffinityMask, SetProcessDefaultCpuSets,
    };

    fn query(mut fill: impl FnMut(*mut u8, &mut u32) -> bool) -> Result<Vec<u8>, String> {
        let mut length = 0u32;
        let mut buffer: Vec<u8> = Vec::new();
        for _ in 0..4 {
            buffer.resize(length as usize, 0);
            if fill(buffer.as_mut_ptr(), &mut length) {
                buffer.truncate(length as usize);
                return Ok(buffer);
            }
            // SAFETY: reads this thread's last-error value.
            if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        Err("the processor information kept growing".into())
    }

    /// This PC's topology and CPU Set IDs.
    pub fn detect() -> Result<(Topology, Vec<(u32, Logical)>), String> {
        let info = query(|buffer, length| {
            // SAFETY: buffer holds `length` bytes (or is empty with length 0).
            unsafe { GetLogicalProcessorInformationEx(RelationAll, buffer.cast(), length) != 0 }
        })?;
        let sets = query(|buffer, length| {
            let capacity = *length;
            // SAFETY: buffer holds `capacity` bytes; no process filter.
            unsafe {
                GetSystemCpuSetInformation(buffer.cast(), capacity, length, std::ptr::null_mut(), 0)
                    != 0
            }
        })?;
        Ok((parse_topology(&info)?, parse_cpu_sets(&sets)?))
    }

    fn class(priority: Priority) -> u32 {
        match priority {
            Priority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            Priority::Normal => NORMAL_PRIORITY_CLASS,
            Priority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        }
    }

    /// Apply a placement to a process (needs PROCESS_SET_INFORMATION and
    /// PROCESS_SET_LIMITED_INFORMATION). Returns what was applied.
    pub fn apply(
        process: HANDLE,
        placement: &Placement,
        sets: &[(u32, Logical)],
    ) -> Result<String, String> {
        let os = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        match placement.mode {
            Mode::Off => return Ok("off".into()),
            Mode::PriorityOnly => {}
            Mode::CpuSets => {
                let ids: Vec<u32> = placement
                    .logical
                    .iter()
                    .filter_map(|logical| {
                        sets.iter()
                            .find(|(_, set)| set == logical)
                            .map(|(id, _)| *id)
                    })
                    .collect();
                if ids.len() != placement.logical.len() || ids.is_empty() {
                    return Err("some planned threads have no CPU Set on this PC".into());
                }
                // SAFETY: ids is a live slice; process is a live handle.
                if unsafe { SetProcessDefaultCpuSets(process, ids.as_ptr(), ids.len() as u32) } == 0
                {
                    return Err(os("SetProcessDefaultCpuSets"));
                }
            }
            Mode::Affinity => {
                let group = placement.logical.first().map(|logical| logical.group);
                if placement
                    .logical
                    .iter()
                    .any(|logical| Some(logical.group) != group)
                {
                    return Err("hard affinity covers one processor group; use cpu-sets".into());
                }
                let mask = placement
                    .logical
                    .iter()
                    .fold(0usize, |mask, logical| mask | (1usize << logical.index));
                // SAFETY: process is a live handle.
                if unsafe { SetProcessAffinityMask(process, mask) } == 0 {
                    return Err(os("SetProcessAffinityMask"));
                }
            }
        }
        // SAFETY: process is a live handle.
        if unsafe { SetPriorityClass(process, class(placement.priority)) } == 0 {
            return Err(os("SetPriorityClass"));
        }
        Ok(describe(placement))
    }

    /// The CPU Set IDs and priority class a process has now (for checks).
    pub fn read_back(process: HANDLE) -> Result<(Vec<u32>, u32), String> {
        let mut ids = vec![0u32; 256];
        let mut needed = 0u32;
        // SAFETY: ids holds 256 entries.
        if unsafe { GetProcessDefaultCpuSets(process, ids.as_mut_ptr(), 256, &mut needed) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        ids.truncate(needed as usize);
        // SAFETY: process is a live handle.
        let priority = unsafe { GetPriorityClass(process) };
        Ok((ids, priority))
    }

    /// Kernel plus user CPU time of a process, in 100 ns units.
    pub fn cpu_time(process: HANDLE) -> Option<u64> {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: four valid out-pointers; process is a live handle.
        let ok =
            unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        (ok != 0).then(|| ticks(kernel) + ticks(user))
    }

    /// `heimdall-host cpu-check <pid>`: the CPU Sets and priority a process
    /// has now, as the planner would read them.
    pub fn check(pid: u32) -> Result<String, String> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: OpenProcess takes a numeric PID; the handle is closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(format!(
                "cannot open pid {pid}: {}",
                std::io::Error::last_os_error()
            ));
        }
        let read = read_back(process);
        // SAFETY: process is the live handle opened above.
        unsafe { CloseHandle(process) };
        let (ids, class) = read?;
        let (_, sets) = detect()?;
        let threads: Vec<String> = ids
            .iter()
            .map(|id| {
                sets.iter()
                    .find(|(set, _)| set == id)
                    .map(|(_, logical)| {
                        (usize::from(logical.group) * 64 + usize::from(logical.index)).to_string()
                    })
                    .unwrap_or_else(|| format!("?{id}"))
            })
            .collect();
        let priority = match class {
            BELOW_NORMAL_PRIORITY_CLASS => "below-normal",
            NORMAL_PRIORITY_CLASS => "normal",
            ABOVE_NORMAL_PRIORITY_CLASS => "above-normal",
            _ => "other",
        };
        Ok(format!(
            "pid={pid} cpu_sets={} threads={} priority={priority}",
            ids.len(),
            if threads.is_empty() {
                "any".to_string()
            } else {
                threads.join(",")
            }
        ))
    }

    /// This process (the supervisor) as a handle, for tests.
    #[cfg(test)]
    pub fn current() -> HANDLE {
        // SAFETY: a pseudo-handle; never closed.
        unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a synthetic `RelationAll` buffer.
    struct Layout(Vec<u8>);

    impl Layout {
        fn record(&mut self, kind: u32, body: &[u8], count_at: usize, groups: &[(u16, u64)]) {
            let size = (count_at + 2 + groups.len() * GROUP_AFFINITY).max(8 + body.len());
            let mut record = vec![0u8; size];
            record[0..4].copy_from_slice(&kind.to_le_bytes());
            record[4..8].copy_from_slice(&(size as u32).to_le_bytes());
            record[8..8 + body.len()].copy_from_slice(body);
            record[count_at..count_at + 2].copy_from_slice(&(groups.len() as u16).to_le_bytes());
            for (slot, (group, mask)) in groups.iter().enumerate() {
                let at = count_at + 2 + slot * GROUP_AFFINITY;
                record[at..at + 8].copy_from_slice(&mask.to_le_bytes());
                record[at + 8..at + 10].copy_from_slice(&group.to_le_bytes());
            }
            self.0.extend(record);
        }
        fn core(&mut self, group: u16, mask: u64) {
            let flags = u8::from(mask.count_ones() > 1);
            self.record(RELATION_CORE, &[flags, 0], CORE_GROUPS, &[(group, mask)]);
        }
        fn l3(&mut self, group: u16, mask: u64) {
            self.record(RELATION_CACHE, &[3], CACHE_GROUPS, &[(group, mask)]);
        }
        fn numa(&mut self, node: u32, group: u16, mask: u64) {
            self.record(
                RELATION_NUMA,
                &node.to_le_bytes(),
                NUMA_GROUPS,
                &[(group, mask)],
            );
        }
    }

    /// `cores` physical cores, SMT pairs (2k, 2k+1), split evenly into `ccds` L3s.
    fn smt(cores: u32, ccds: u32) -> Topology {
        let mut layout = Layout(Vec::new());
        for core in 0..cores {
            layout.core(0, 0b11 << (2 * core));
        }
        let per = cores / ccds;
        for ccd in 0..ccds {
            let mask = ((1u64 << (2 * per)) - 1) << (2 * per * ccd);
            layout.l3(0, mask);
        }
        layout.numa(0, 0, (1u64 << (2 * cores)) - 1);
        parse_topology(&layout.0).unwrap()
    }

    fn nodes(names: &[(&str, Role)]) -> Vec<(String, Role, Option<Priority>)> {
        names
            .iter()
            .map(|(name, role)| (name.to_string(), *role, None))
            .collect()
    }

    #[test]
    fn parses_smt_cores_l3_groups_and_numa_nodes() {
        // The owner's i9-9900K: 8 cores, 16 threads, one L3.
        let desktop = smt(8, 1);
        assert_eq!(
            desktop.describe(),
            "8 cores, 16 threads, 1 L3 group, 1 NUMA node"
        );
        assert_eq!(
            desktop.cores[3].logical,
            [
                Logical { group: 0, index: 6 },
                Logical { group: 0, index: 7 }
            ]
        );
        // Two CCDs: cores 0-3 on L3 0, 4-7 on L3 1.
        let ryzen = smt(8, 2);
        assert_eq!(ryzen.l3_groups, 2);
        assert_eq!(
            ryzen.cores.iter().map(|core| core.l3).collect::<Vec<_>>(),
            [0, 0, 0, 0, 1, 1, 1, 1]
        );
        // Two NUMA nodes across two processor groups, no SMT.
        let mut layout = Layout(Vec::new());
        for group in 0..2u16 {
            for core in 0..4 {
                layout.core(group, 1 << core);
            }
            layout.l3(group, 0b1111);
            layout.numa(u32::from(group), group, 0b1111);
        }
        let server = parse_topology(&layout.0).unwrap();
        assert_eq!(
            server.describe(),
            "8 cores, 8 threads, 2 L3 groups, 2 NUMA nodes"
        );
        assert_eq!(server.cores[4].numa, 1);
        assert_eq!(server.cores[4].logical[0], Logical { group: 1, index: 0 });
        // Garbage is refused, not half-read.
        assert!(parse_topology(&[1, 2, 3]).is_err());
        assert!(parse_topology(&[]).is_err());
    }

    #[test]
    fn parses_cpu_set_ids() {
        let mut buffer = Vec::new();
        for (id, index) in [(256u32, 0u8), (257, 1)] {
            let mut record = vec![0u8; 32];
            record[0..4].copy_from_slice(&32u32.to_le_bytes());
            record[8..12].copy_from_slice(&id.to_le_bytes());
            record[14] = index;
            buffer.extend(record);
        }
        assert_eq!(
            parse_cpu_sets(&buffer).unwrap(),
            [
                (256, Logical { group: 0, index: 0 }),
                (257, Logical { group: 0, index: 1 })
            ]
        );
    }

    #[test]
    fn gives_each_server_its_own_physical_cores_and_reserves_one() {
        let topology = smt(8, 1);
        let request = Request {
            mode: Mode::CpuSets,
            reserve_cores: 1,
            nodes: &nodes(&[("alpha", Role::Home), ("beta", Role::Lobby)]),
        };
        let plan = plan(&topology, &request);
        assert_eq!(plan.reserved_cores, [0]);
        assert_eq!(plan.placements[0].cores, [1, 2, 3, 4]);
        assert_eq!(plan.placements[1].cores, [5, 6, 7]);
        assert_eq!(plan.placements[0].logical.len(), 8, "both siblings");
        assert_eq!(plan.placements[0].priority, Priority::AboveNormal);
        assert_eq!(plan.placements[1].priority, Priority::Normal);
        assert!(plan.warnings.is_empty());
        assert_eq!(
            describe(&plan.placements[1]),
            "cores 5-7 (threads 10-15), normal"
        );
        // Deterministic: the same inputs give the same plan, so a restarted
        // server gets the same cores.
        assert_eq!(super::plan(&topology, &request), plan);
    }

    #[test]
    fn keeps_each_server_inside_one_l3_group() {
        let topology = smt(8, 2);
        let names = nodes(&[
            ("a", Role::Sector),
            ("b", Role::Sector),
            ("c", Role::Sector),
        ]);
        let plan = plan(
            &topology,
            &Request {
                mode: Mode::CpuSets,
                reserve_cores: 1,
                nodes: &names,
            },
        );
        for placement in &plan.placements {
            assert!(placement.l3.is_some(), "{placement:?}");
        }
        let all: Vec<usize> = plan
            .placements
            .iter()
            .flat_map(|p| p.cores.clone())
            .collect();
        let mut unique = all.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(all.len(), unique.len(), "no core in two servers");
        assert!(!all.contains(&0));
    }

    #[test]
    fn overcommit_places_what_fits_and_warns() {
        let topology = smt(4, 1);
        let names = nodes(&[
            ("a", Role::Home),
            ("b", Role::Home),
            ("c", Role::Home),
            ("d", Role::Home),
            ("e", Role::Lobby),
        ]);
        let plan = plan(
            &topology,
            &Request {
                mode: Mode::CpuSets,
                reserve_cores: 1,
                nodes: &names,
            },
        );
        assert_eq!(plan.placements[0].cores, [1]);
        assert_eq!(plan.placements[2].cores, [3]);
        assert!(plan.placements[3].shared && plan.placements[4].shared);
        assert_eq!(plan.placements[3].logical.len(), 6, "any free thread");
        assert!(
            plan.warnings[0].contains("5 servers but 3 free physical cores: 2 share"),
            "{:?}",
            plan.warnings
        );
        assert!(describe(&plan.placements[4]).starts_with("shared"));
        // Reserving everything still leaves one core.
        let tiny = super::plan(
            &smt(1, 1),
            &Request {
                mode: Mode::CpuSets,
                reserve_cores: 1,
                nodes: &names[..1],
            },
        );
        assert_eq!(tiny.reserved_cores, Vec::<usize>::new());
        assert_eq!(tiny.placements[0].cores, [0]);
        assert!(!tiny.warnings.is_empty());
    }

    #[test]
    fn priority_only_changes_priority_and_nothing_else() {
        let names = nodes(&[("a", Role::Sector), ("b", Role::Lobby)]);
        let plan = plan(
            &smt(8, 1),
            &Request {
                mode: Mode::PriorityOnly,
                reserve_cores: 1,
                nodes: &names,
            },
        );
        assert!(plan.reserved_cores.is_empty() && plan.warnings.is_empty());
        assert!(
            plan.placements
                .iter()
                .all(|p| p.cores.is_empty() && p.logical.is_empty() && !p.shared)
        );
        assert_eq!(plan.placements[0].priority, Priority::AboveNormal);
        assert_eq!(plan.placements[1].priority, Priority::Normal);
        assert_eq!(describe(&plan.placements[0]), "any core, above-normal");
        assert_eq!(
            serde_json::from_str::<Mode>("\"priority-only\"").unwrap(),
            Mode::PriorityOnly
        );
    }

    #[test]
    fn an_override_never_reaches_high() {
        // Priority has no High or Realtime variant; the config parser refuses them.
        assert!(serde_json::from_str::<Priority>("\"high\"").is_err());
        assert!(serde_json::from_str::<Priority>("\"realtime\"").is_err());
        let names = vec![("a".to_string(), Role::Home, Some(Priority::Normal))];
        let plan = plan(
            &smt(8, 1),
            &Request {
                mode: Mode::CpuSets,
                reserve_cores: 1,
                nodes: &names,
            },
        );
        assert_eq!(plan.placements[0].priority, Priority::Normal);
    }

    #[cfg(windows)]
    #[test]
    fn detects_this_pc_and_maps_every_thread_to_a_cpu_set() {
        let (topology, sets) = windows::detect().unwrap();
        assert!(!topology.cores.is_empty());
        for core in &topology.cores {
            for logical in &core.logical {
                assert!(
                    sets.iter().any(|(_, set)| set == logical),
                    "{logical:?} has no CPU Set"
                );
            }
        }
        // Read-only check of this process: no default CPU Sets, normal-ish priority.
        let (ids, _) = windows::read_back(windows::current()).unwrap();
        assert!(ids.is_empty());
        assert!(windows::cpu_time(windows::current()).is_some());
    }
}
