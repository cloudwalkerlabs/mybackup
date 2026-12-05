//! Retention planning for one repository (PLAN.md §11): which snapshots each destination's
//! policy keeps or forgets. Used by the maintenance preview and by forget operations, so
//! both apply exactly the same rules.
//!
//! Rules:
//! - A policy applies only to snapshots carrying its source's tag, grouped by that tag
//!   alone (never by host, paths or run).
//! - Only enabled destinations of enabled sources are applied. Snapshots of disabled
//!   destinations, removed sources and external programs are *unmanaged*: never forgotten.
//! - The newest complete snapshot (no unreadable items) of every source is always kept,
//!   whatever the policy says: the last known good copy survives (PLAN.md §11).
//! - A policy that would remove every snapshot of a source is an error (engine guard).

use std::collections::HashMap;

use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::config::ConfigFile;
use crate::domain;
use crate::engine::{self, EngineResult, OpenRepo};

/// Retention of one source in one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub source_id: Uuid,
    pub source_name: String,
    pub retention: domain::Retention,
    /// The source and its destination are enabled: the policy is applied.
    pub applied: bool,
}

/// Every source with a destination in `repository_id`, in configuration order.
pub fn scopes(file: &ConfigFile, repository_id: Uuid) -> Vec<Scope> {
    file.sources
        .iter()
        .filter_map(|s| {
            let d = s
                .destinations
                .iter()
                .find(|d| d.repository_id == repository_id)?;
            Some(Scope {
                source_id: s.id,
                source_name: s.name.clone(),
                retention: d.retention.clone(),
                applied: s.enabled && d.enabled,
            })
        })
        .collect()
}

/// Reason given to the newest complete snapshot kept regardless of the policy.
pub const LAST_COMPLETE: &str = "last complete snapshot";

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, Eq)]
pub struct SnapshotDecision {
    pub snapshot_id: String,
    pub time: String,
    pub keep: bool,
    /// Why it is kept, e.g. `last`, `daily`, `last complete snapshot`; empty when forgotten.
    pub reasons: Vec<String>,
    /// The snapshot skipped unreadable source items.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, Eq)]
pub struct SourcePlan {
    pub source_id: Uuid,
    pub source_name: String,
    pub retention: domain::Retention,
    /// False when the source or destination is disabled: its snapshots are left alone.
    pub applied: bool,
    pub snapshot_count: u64,
    /// Decisions, newest first (empty when not applied).
    pub snapshots: Vec<SnapshotDecision>,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq, Eq)]
pub struct RetentionPlan {
    pub sources: Vec<SourcePlan>,
    /// Snapshot ids the policies select for removal, oldest first.
    pub forget: Vec<String>,
    /// Snapshots kept by an applied policy.
    pub kept: u64,
    /// Snapshots no applied policy covers; never forgotten.
    pub unmanaged: u64,
}

/// Plans retention for `scopes` against the repository's current snapshots.
pub fn plan(repo: &OpenRepo, scopes: &[Scope], now: Timestamp) -> EngineResult<RetentionPlan> {
    let snapshots = repo.snapshots()?;
    let mut decisions = HashMap::new();
    for s in scopes.iter().filter(|s| s.applied) {
        let d = repo.forget_preview(&s.source_id.to_string(), &to_engine(&s.retention), now)?;
        decisions.insert(s.source_id, d);
    }
    Ok(assemble(&snapshots, scopes, decisions))
}

fn to_engine(r: &domain::Retention) -> engine::Retention {
    engine::Retention {
        last: r.last,
        hourly: r.hourly,
        daily: r.daily,
        weekly: r.weekly,
        monthly: r.monthly,
        yearly: r.yearly,
    }
}

/// Combines engine decisions with the snapshot list (pure; unit tested).
fn assemble(
    snapshots: &[engine::SnapshotInfo],
    scopes: &[Scope],
    mut decisions: HashMap<Uuid, Vec<engine::ForgetDecision>>,
) -> RetentionPlan {
    let info: HashMap<&str, &engine::SnapshotInfo> =
        snapshots.iter().map(|s| (s.id.as_str(), s)).collect();
    let incomplete = |id: &str| {
        info.get(id)
            .and_then(|s| s.item_errors)
            .is_some_and(|n| n > 0)
    };
    let mut sources = vec![];
    let mut forget: Vec<(Timestamp, String)> = vec![];
    let mut kept = 0u64;
    let mut managed = 0u64;
    for scope in scopes {
        let tag = scope.source_id.to_string();
        let snapshot_count = snapshots
            .iter()
            .filter(|s| s.source_id.as_deref() == Some(tag.as_str()))
            .count() as u64;
        let mut out = vec![];
        if let Some(mut ds) = decisions.remove(&scope.source_id) {
            managed += ds.len() as u64;
            ds.sort_by(|a, b| {
                b.time
                    .cmp(&a.time)
                    .then_with(|| b.snapshot_id.cmp(&a.snapshot_id))
            });
            // The newest complete snapshot survives whatever the policy says.
            if let Some(d) = ds.iter_mut().find(|d| !incomplete(&d.snapshot_id))
                && !d.keep
            {
                d.keep = true;
                d.reasons.push(LAST_COMPLETE.into());
            }
            for d in ds {
                if d.keep {
                    kept += 1;
                } else {
                    forget.push((d.time, d.snapshot_id.clone()));
                }
                out.push(SnapshotDecision {
                    incomplete: incomplete(&d.snapshot_id),
                    snapshot_id: d.snapshot_id,
                    time: crate::store::ts(d.time),
                    keep: d.keep,
                    reasons: if d.keep { d.reasons } else { vec![] },
                });
            }
        }
        sources.push(SourcePlan {
            source_id: scope.source_id,
            source_name: scope.source_name.clone(),
            retention: scope.retention.clone(),
            applied: scope.applied,
            snapshot_count,
            snapshots: out,
        });
    }
    forget.sort();
    RetentionPlan {
        sources,
        forget: forget.into_iter().map(|(_, id)| id).collect(),
        kept,
        unmanaged: snapshots.len() as u64 - managed,
    }
}

/// What a forget removes: the planned ids, limited to `approved` when given. Returns
/// (remove, selected but not approved, approved but no longer selected).
pub fn approve(
    planned: &[String],
    approved: Option<&[String]>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let Some(approved) = approved else {
        return (planned.to_vec(), vec![], vec![]);
    };
    let (remove, not_approved) = planned
        .iter()
        .cloned()
        .partition(|id| approved.contains(id));
    let no_longer = approved
        .iter()
        .filter(|id| !planned.contains(id))
        .cloned()
        .collect();
    (remove, not_approved, no_longer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(n: u8, source: Option<Uuid>, item_errors: u64) -> engine::SnapshotInfo {
        engine::SnapshotInfo {
            id: format!("{n:02x}").repeat(32),
            time: Timestamp::from_second(1_700_000_000 + i64::from(n) * 3600).unwrap(),
            hostname: "h".into(),
            paths: vec![],
            tags: vec![],
            source_id: source.map(|s| s.to_string()),
            run_id: None,
            item_errors: Some(item_errors),
            summary: None,
        }
    }

    fn decide(s: &engine::SnapshotInfo, keep: bool) -> engine::ForgetDecision {
        engine::ForgetDecision {
            snapshot_id: s.id.clone(),
            time: s.time,
            keep,
            reasons: if keep { vec!["last".into()] } else { vec![] },
        }
    }

    fn scope(id: Uuid, applied: bool) -> Scope {
        Scope {
            source_id: id,
            source_name: "s".into(),
            retention: domain::Retention {
                last: Some(1),
                ..Default::default()
            },
            applied,
        }
    }

    #[test]
    fn newest_complete_snapshot_is_always_kept_and_unmanaged_are_counted() {
        let (a, b, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let snaps = vec![
            snap(1, Some(a), 0),
            snap(2, Some(a), 0),
            snap(3, Some(a), 4), // newest, incomplete: the policy keeps only this one
            snap(4, Some(b), 0),
            snap(5, None, 0),       // external
            snap(6, Some(gone), 0), // removed source
        ];
        let decisions = HashMap::from([(
            a,
            vec![
                decide(&snaps[0], false),
                decide(&snaps[1], false),
                decide(&snaps[2], true),
            ],
        )]);
        let p = assemble(&snaps, &[scope(a, true), scope(b, false)], decisions);
        assert_eq!(p.forget, vec![snaps[0].id.clone()]);
        assert_eq!(p.kept, 2);
        assert_eq!(
            p.unmanaged, 3,
            "disabled destination, external, removed source"
        );
        let sa = &p.sources[0];
        assert_eq!(sa.snapshots[0].snapshot_id, snaps[2].id, "newest first");
        assert!(sa.snapshots[0].incomplete);
        assert_eq!(sa.snapshots[1].reasons, vec![LAST_COMPLETE.to_string()]);
        assert!(!p.sources[1].applied);
        assert_eq!(p.sources[1].snapshot_count, 1);
        assert!(p.sources[1].snapshots.is_empty());
    }

    #[test]
    fn approval_limits_and_revalidates() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let planned = ids(&["a", "b", "c"]);
        assert_eq!(approve(&planned, None).0, planned);
        let (remove, not_approved, no_longer) = approve(&planned, Some(&ids(&["a", "b", "x"])));
        assert_eq!(remove, ids(&["a", "b"]));
        assert_eq!(not_approved, ids(&["c"]));
        assert_eq!(no_longer, ids(&["x"]));
    }
}
