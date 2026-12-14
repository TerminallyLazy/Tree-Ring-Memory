//! Reversible working-set pruning. The caller supplies a ranked, visible set.
//! Similarity is evidence of repetition, never authority to edit a source.
use crate::{MemoryEvent, SensitivityGuard};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct PruningPlan<'a> {
    /// Lower-ranked ID, preferred ID. No chains and no stored text or vectors.
    pub pairs: Vec<(&'a str, &'a str)>,
    pub neural_comparisons: usize,
    pub sparse_comparisons: usize,
}

fn eligible(m: &MemoryEvent, now: chrono::DateTime<chrono::Utc>) -> bool {
    m.sensitivity == "normal"
        && m.retention == "normal"
        && m.expires_at.is_none()
        && !m.review.needs_review
        && m.supersedes.is_empty()
        && m.superseded_by.is_none()
        && matches!(m.ring.as_str(), "cambium" | "outer" | "inner")
        && matches!(m.scope.as_str(), "project" | "global" | "agent" | "manual")
        && (m.scope != "agent" || m.scope_owner().is_some())
        && matches!(m.event_type.as_str(), "lesson" | "preference" | "decision")
        && m.source.source_type != "consolidation"
        && m.source.quote.is_empty()
        && m.details.is_empty()
        && m.summary != "[REDACTED]"
        && !m.summary.is_empty()
        && m.summary.len() <= 512
        && !m.summary.chars().any(char::is_control)
        && chrono::DateTime::parse_from_rfc3339(&m.created_at).is_ok_and(|created| created <= now)
}

// Require the same ordered content before comparing embeddings. In particular,
// retain negation, modality, direction, numbers and literal identifiers.
// Unrecognized wording is a reason to keep both statements.
fn anchors(text: &str) -> Vec<&str> {
    let sentence = text.trim().strip_suffix('.').unwrap_or(text.trim());
    // "Before X, do Y" and "Do Y before X" describe the same sequence.
    // Keep the connective and the order of the words within each clause.
    let mut words = Vec::new();
    if let Some((prefix, action)) = sentence.split_once(", ") {
        if let Some((when @ ("Before" | "After"), condition)) = prefix.split_once(' ') {
            words.extend(action.split_whitespace());
            words.push(if when == "Before" { "before" } else { "after" });
            words.extend(condition.split_whitespace());
        }
    }
    if words.is_empty() {
        words.extend(sentence.split_whitespace());
    }
    if words.first() == Some(&"Please") {
        words.remove(0);
    }
    if words.len() < 5
        || words
            .iter()
            .any(|word| !word.chars().all(|c| c.is_ascii_alphanumeric()))
    {
        return vec![text];
    }
    for (i, word) in words.iter_mut().enumerate() {
        *word = match *word {
            "Run" | "Execute" if i == 0 => "run",
            "Use" | "Utilize" if i == 0 => "use",
            "Check" | "Verify" if i == 0 => "check",
            "execute" => "run",
            "utilize" => "use",
            "verify" => "check",
            "complete" if i > 0 => "full",
            _ => word,
        };
    }
    words.retain(|word| *word != "the");
    words
}

// Binary sparse word embedding, computed locally on every platform.
fn sparse_cosine(a: &str, b: &str) -> f64 {
    let words = |s: &str| {
        s.trim_end_matches('.')
            .split_whitespace()
            .map(|word| word.trim_end_matches(',').to_ascii_lowercase())
            .collect::<HashSet<_>>()
    };
    let (x, y) = (words(a), words(b));
    x.intersection(&y).count() as f64 / ((x.len() * y.len()) as f64).sqrt()
}

#[cfg(target_os = "macos")]
fn native_cosine(a: &str, b: &str) -> Option<f64> {
    use std::ffi::{c_char, CString};
    unsafe extern "C" {
        fn tree_ring_cosine(a: *const c_char, b: *const c_char) -> f64;
    }
    let (a, b) = (CString::new(a).ok()?, CString::new(b).ok()?);
    // SAFETY: both buffers are valid UTF-8, NUL-terminated and borrowed only for this call.
    let score = unsafe { tree_ring_cosine(a.as_ptr(), b.as_ptr()) };
    (-1.0..=1.0).contains(&score).then_some(score)
}

#[cfg(not(target_os = "macos"))]
fn native_cosine(_: &str, _: &str) -> Option<f64> {
    None
}

pub fn plan_pruning<'a>(ranked: impl IntoIterator<Item = &'a MemoryEvent>) -> PruningPlan<'a> {
    let mut plan = PruningPlan::default();
    let mut best = HashMap::new();
    let guard = SensitivityGuard::default();
    let safe = |m| {
        matches!(
            guard.detect_memory_event_sensitivity(m).as_deref(),
            Ok("normal")
        )
    };
    let mut attempts = 0;
    let now = chrono::Utc::now();
    for m in ranked {
        if !eligible(m, now) {
            continue;
        }
        let key = (
            m.project.as_deref(),
            m.scope.as_str(),
            m.scope_owner(),
            m.event_type.as_str(),
            m.source.source_type.as_str(),
            &m.tags,
            anchors(&m.summary),
        );
        let leader = *best.entry(key).or_insert(m);
        if m.id == leader.id || !safe(m) || !safe(leader) {
            continue;
        }
        let duplicate = if m.summary == leader.summary {
            true
        } else {
            // Bound model work even in a store full of repetitive imports.
            let score = if attempts < 32 {
                attempts += 1;
                native_cosine(&leader.summary, &m.summary)
            } else {
                None
            };
            if let Some(score) = score {
                plan.neural_comparisons += 1;
                score >= 0.85
            } else {
                plan.sparse_comparisons += 1;
                sparse_cosine(&leader.summary, &m.summary) >= 0.85
            }
        };
        if duplicate {
            plan.pairs.push((&m.id, &leader.id));
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = "Always run the full test suite before deploying to production.";
    const REPEAT: &str = "Always run the complete test suite before deploying to production.";

    fn note(text: &str) -> MemoryEvent {
        let mut m = MemoryEvent::new(text, "lesson").unwrap();
        m.scope = "agent".into();
        m.agent_profile = Some("worker".into());
        m.project = Some("orchard".into());
        m
    }

    #[test]
    fn compare_paraphrases_but_keep_changed_instructions() {
        let best = note(ORIGINAL);
        let repeated = note(REPEAT);
        assert!(sparse_cosine(ORIGINAL, REPEAT) >= 0.85);
        let changes = [
            ("before", "after"),
            ("production", "staging"),
            ("Always", "Never"),
            ("full", "partial"),
            ("run", "skip"),
            ("before", "only before"),
            ("test", "test 2"),
        ];
        let distinct = changes.map(|(from, to)| note(&ORIGINAL.replace(from, to)));
        let plan = plan_pruning([&best, &repeated].into_iter().chain(&distinct));
        assert_eq!(plan.pairs, [(repeated.id.as_str(), best.id.as_str())]);
        assert_eq!(plan.neural_comparisons + plan.sparse_comparisons, 1);
        let action = "Run the full test suite before deploying to production.";
        let first = "Before deploying to production, run the full test suite.";
        let reversed = "After deploying to production, run the full test suite.";
        assert_eq!(anchors(action), anchors(first));
        assert_ne!(anchors(action), anchors(reversed));
        assert!(sparse_cosine(action, first) >= 0.85);
    }

    #[test]
    fn never_group_other_partitions_or_protected_evidence() {
        let leader = note(ORIGINAL);
        let mut excluded = vec![note(REPEAT); 12];
        for (i, m) in excluded.iter_mut().enumerate() {
            m.id = format!("keep_{i}");
        }
        excluded[0].agent_profile = Some("another".into());
        excluded[1].project = Some("elsewhere".into());
        excluded[2].review.needs_review = true;
        excluded[3].retention = "user_pinned".into();
        excluded[4].sensitivity = "private".into();
        excluded[5].event_type = "correction".into();
        excluded[6].ring = "scar".into();
        excluded[7].details = "Specific evidence".into();
        excluded[8].scope = "session".into();
        excluded[9].superseded_by = Some("new".into());
        excluded[10].expires_at = Some("invalid".into());
        excluded[11].supersedes.push("older".into());
        let plan = plan_pruning([&leader].into_iter().chain(&excluded));
        assert!(plan.pairs.is_empty());
        assert_eq!(plan.neural_comparisons + plan.sparse_comparisons, 0);
    }
}
