//! Automatic sector-boundary travel policy.
//!
//! The caller supplies one world point per simulation tick. A crossing is
//! authorized only when the previous point was armed — at least `margin`
//! inside its sector — and the current point resolves to another sector.
//! Hovering on a boundary therefore does not oscillate between nodes, and a
//! high-speed step that skips an intermediate sector produces at most one
//! crossing for that observation. This module does not move a grid or grant
//! write authority.

use crate::CompiledMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Crossing {
    pub from_sector: String,
    pub to_sector: String,
    pub owner: String,
    pub node_index: u8,
    pub contested: bool,
    /// True when the destination is the configured General Sector catch-all.
    pub general: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoundaryTracker {
    last_sector: Option<String>,
    armed: bool,
    crossings: u64,
}

impl Default for BoundaryTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl BoundaryTracker {
    pub fn new() -> Self {
        Self {
            last_sector: None,
            armed: false,
            crossings: 0,
        }
    }

    pub fn last_sector(&self) -> Option<&str> {
        self.last_sector.as_deref()
    }

    pub fn crossings(&self) -> u64 {
        self.crossings
    }

    /// Observe one point for this tick. `margin` is in metres and must be
    /// non-negative. An uncovered or invalid point is ignored: the previous
    /// sector remains the reference and no crossing is authorized.
    pub fn observe(&mut self, map: &CompiledMap, point: [f64; 3], margin: f64) -> Option<Crossing> {
        if !point.iter().all(|value| value.is_finite()) || !margin.is_finite() || margin < 0.0 {
            return None;
        }
        let route = map.route(point)?;
        let armed_now = match map.sector(&route.sector_id) {
            Some(sector) => sector.inside_margin(point) >= margin,
            // The catch-all has no boundary of its own. Once it is the current
            // route it is always armed; the bounded-to-General crossing still
            // requires the previous bounded point to have been armed.
            None if route.general => true,
            None => return None,
        };

        let Some(previous) = self.last_sector.as_deref() else {
            self.last_sector = Some(route.sector_id);
            self.armed = armed_now;
            return None;
        };
        if previous == route.sector_id {
            self.armed = armed_now;
            return None;
        }

        let crossing = if self.armed {
            self.crossings += 1;
            Some(Crossing {
                from_sector: previous.to_string(),
                to_sector: route.sector_id.clone(),
                owner: route.owner,
                node_index: route.node_index,
                contested: route.contested,
                general: route.general,
            })
        } else {
            None
        };
        self.last_sector = Some(route.sector_id);
        self.armed = armed_now;
        crossing
    }
}

/// Entry hysteresis for continuously sampled movers (slice F3).
///
/// `BoundaryTracker` authorizes a crossing only when the last point in the
/// old sector was at least `margin` inside it, so a mover sampled every few
/// metres never crosses: its last point before a boundary is always within
/// the margin. `EntryTracker` instead confirms a new sector only once a point
/// is at least `margin` inside it (a Schmitt trigger). Hovering on a boundary
/// never produces a crossing, a slow mover produces exactly one when it is
/// `margin` past the boundary, and going back needs the same depth in the
/// old sector. The catch-all General Sector counts as armed (no boundary).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntryTracker {
    confirmed: Option<String>,
    crossings: u64,
}

impl EntryTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn confirmed(&self) -> Option<&str> {
        self.confirmed.as_deref()
    }

    pub fn crossings(&self) -> u64 {
        self.crossings
    }

    pub fn observe(&mut self, map: &CompiledMap, point: [f64; 3], margin: f64) -> Option<Crossing> {
        if !point.iter().all(|value| value.is_finite()) || !margin.is_finite() || margin < 0.0 {
            return None;
        }
        let route = map.route(point)?;
        let deep = match map.sector(&route.sector_id) {
            Some(sector) => sector.inside_margin(point) >= margin,
            None if route.general => true,
            None => return None,
        };
        let Some(previous) = self.confirmed.clone() else {
            // The first point confirms where the mover starts, once deep.
            if deep {
                self.confirmed = Some(route.sector_id);
            }
            return None;
        };
        if previous == route.sector_id || !deep {
            return None;
        }
        self.crossings += 1;
        self.confirmed = Some(route.sector_id.clone());
        Some(Crossing {
            from_sector: previous,
            to_sector: route.sector_id,
            owner: route.owner,
            node_index: route.node_index,
            contested: route.contested,
            general: route.general,
        })
    }
}
