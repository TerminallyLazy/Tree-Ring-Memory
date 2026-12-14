use rusqlite::{types::Value, Result as SqliteResult, Row};

use tree_ring_memory_core::{
    models::{MemoryEvent, TreeRingResult},
    normalize_legacy_private_scope_identity,
};

use crate::sqlite_error_from_rusqlite;

pub(crate) fn event_from_row(row: &Row<'_>) -> SqliteResult<TreeRingResult<MemoryEvent>> {
    let raw_json: String = row.get(0)?;
    Ok((|| {
        let mut event = serde_json::from_str::<MemoryEvent>(&raw_json)?;
        normalize_legacy_private_scope_identity(&mut event)?;
        Ok(event)
    })())
}

pub(crate) fn collect_rows<I>(rows: I) -> TreeRingResult<Vec<MemoryEvent>>
where
    I: IntoIterator<Item = SqliteResult<TreeRingResult<MemoryEvent>>>,
{
    rows.into_iter()
        .map(|row| {
            row.map_err(sqlite_error_from_rusqlite)
                .and_then(|event| event)
        })
        .collect()
}

pub(crate) fn push_in_filter(
    sql: &mut String,
    parameters: &mut Vec<Value>,
    column_name: &str,
    values: &[String],
) {
    sql.push_str(" AND ");
    sql.push_str(column_name);
    sql.push_str(" IN (");
    sql.push_str(
        &std::iter::repeat_n("?", values.len())
            .collect::<Vec<_>>()
            .join(", "),
    );
    sql.push(')');
    parameters.extend(values.iter().cloned().map(Value::Text));
}

/// Only live source records are actionable. Consolidations are indexes over
/// those records and cannot outlive a corrected, expired or forgotten fact.
pub(crate) const CURRENT: &str = "
    AND (memories.expires_at IS NULL OR julianday(memories.expires_at) > julianday('now'))
    AND NOT EXISTS (SELECT 1 FROM redaction_tombstones WHERE memory_id = memories.id)
    AND NOT (memories.event_type = 'summary' AND json_extract(memories.source_json, '$.type') = 'consolidation') ";

pub(crate) enum Selection {
    Startup,
    Task,
    Explicit,
}

/// Coalesce repeated statements inside one visibility partition, retaining
/// original rows and provenance for audit, retry, correction and export.
pub(crate) fn select(results: &mut Vec<crate::RecallResult>, limit: usize, mode: Selection) {
    results.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.memory.created_at.cmp(&a.memory.created_at))
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    let mut seen = std::collections::HashSet::new();
    results.retain(|result| {
        let m = &result.memory;
        seen.insert((
            m.project.clone(),
            m.scope.clone(),
            m.scope_owner().map(str::to_string),
            m.sensitivity.clone(),
            m.ring.clone(),
            m.event_type.clone(),
            m.summary.trim().to_string(),
            m.details.clone(),
        ))
    });
    // Cover fresh writes between daily passes and preserve the best query match.
    if !matches!(mode, Selection::Explicit) {
        let plan = tree_ring_memory_core::pruning::plan_pruning(
            results.iter().take(64).map(|r| &r.memory),
        );
        let omitted: std::collections::HashSet<_> = plan
            .pairs
            .into_iter()
            .map(|(id, _)| id.to_owned())
            .collect();
        results.retain(|r| !omitted.contains(&r.memory.id));
    }
    // An entire page of scars should not starve the latest active decision.
    if matches!(mode, Selection::Startup) && limit >= 2 && results.len() > limit {
        if !results[..limit].iter().any(is_decision) {
            if let Some(i) = (limit..results.len())
                .filter(|&i| is_decision(&results[i]))
                .max_by_key(|&i| &results[i].memory.created_at)
            {
                results.swap(limit - 1, i);
            }
        }
    }
    results.truncate(limit);
}

pub(crate) fn is_decision(r: &crate::RecallResult) -> bool {
    matches!(
        r.memory.event_type.as_str(),
        "decision" | "correction" | "preference"
    )
}
