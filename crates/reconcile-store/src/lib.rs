#![forbid(unsafe_code)]

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use reconcile_core::{
    CanonicalId, IdentityStore, LinkRelation, LinkedRecord, SourceKey, SourceRecord, StoreError,
};
use tokio::sync::RwLock;

struct StoreData<T> {
    next_id: u64,
    records: HashMap<SourceKey, LinkedRecord<T>>,
    entities: HashMap<CanonicalId, BTreeSet<SourceKey>>,
    blocking_index: HashMap<String, HashSet<SourceKey>>,
    record_blocking_keys: HashMap<SourceKey, Vec<String>>,
}

/// Thread-safe in-memory identity store with a blocking-key inverted index.
pub struct InMemoryStore<T> {
    data: Arc<RwLock<StoreData<T>>>,
}

impl<T> Clone for InMemoryStore<T> {
    fn clone(&self) -> Self {
        Self {
            data: Arc::clone(&self.data),
        }
    }
}

impl<T> Default for InMemoryStore<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> InMemoryStore<T> {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            data: Arc::new(RwLock::new(StoreData {
                next_id: 1,
                records: HashMap::new(),
                entities: HashMap::new(),
                blocking_index: HashMap::new(),
                record_blocking_keys: HashMap::new(),
            })),
        }
    }
}

impl<T> IdentityStore<T> for InMemoryStore<T>
where
    T: Clone + Send + Sync,
{
    async fn find_by_source(&self, key: &SourceKey) -> Result<Option<CanonicalId>, StoreError> {
        Ok(self
            .data
            .read()
            .await
            .records
            .get(key)
            .map(|linked| linked.canonical_id))
    }

    async fn find_candidates(
        &self,
        blocking_keys: &[String],
    ) -> Result<Vec<LinkedRecord<T>>, StoreError> {
        let data = self.data.read().await;
        let keys = blocking_keys
            .iter()
            .filter_map(|key| data.blocking_index.get(key))
            .flat_map(|keys| keys.iter())
            .collect::<HashSet<_>>();
        let mut candidates = keys
            .into_iter()
            .filter_map(|key| data.records.get(key).cloned())
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| left.record.key.cmp(&right.record.key));
        Ok(candidates)
    }

    async fn upsert_link(
        &self,
        canonical_id: Option<CanonicalId>,
        record: SourceRecord<T>,
        relation: LinkRelation,
        blocking_keys: Vec<String>,
    ) -> Result<CanonicalId, StoreError> {
        let mut data = self.data.write().await;
        let id = if let Some(id) = canonical_id {
            id
        } else {
            let id = CanonicalId(data.next_id);
            data.next_id = data.next_id.checked_add(1).ok_or(StoreError::IdExhausted)?;
            id
        };
        if let Some(existing) = data.records.get(&record.key) {
            if existing.canonical_id != id {
                return Err(StoreError::SourceAlreadyLinked {
                    key: record.key,
                    existing: existing.canonical_id,
                });
            }
            if let Some(old_keys) = data.record_blocking_keys.remove(&record.key) {
                for old_key in old_keys {
                    if let Some(indexed) = data.blocking_index.get_mut(&old_key) {
                        indexed.remove(&record.key);
                        if indexed.is_empty() {
                            data.blocking_index.remove(&old_key);
                        }
                    }
                }
            }
        }
        let source_key = record.key.clone();
        for key in &blocking_keys {
            data.blocking_index
                .entry(key.clone())
                .or_default()
                .insert(source_key.clone());
        }
        data.record_blocking_keys
            .insert(source_key.clone(), blocking_keys);
        data.entities
            .entry(id)
            .or_default()
            .insert(source_key.clone());
        data.records.insert(
            source_key,
            LinkedRecord {
                canonical_id: id,
                record,
                relation,
            },
        );
        Ok(id)
    }

    async fn get_records(
        &self,
        canonical_id: CanonicalId,
    ) -> Result<Vec<LinkedRecord<T>>, StoreError> {
        let data = self.data.read().await;
        Ok(data
            .entities
            .get(&canonical_id)
            .into_iter()
            .flat_map(|keys| keys.iter())
            .filter_map(|key| data.records.get(key).cloned())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::time::SystemTime;

    use reconcile_core::{
        CandidateMatcher, ConflictResolver, IdentityStore, MatchDecision, MatchScore, Reconciler,
        SourceKey, SourceRecord, StoreError, Thresholds,
    };

    use super::InMemoryStore;

    #[allow(clippy::unwrap_used, reason = "unwrap is limited to test assertions")]
    fn test_value<T: Debug>(result: Result<T, impl Debug>) -> T {
        result.unwrap()
    }

    struct TitleMatcher;

    impl CandidateMatcher<String> for TitleMatcher {
        fn blocking_keys(&self, record: &String) -> Vec<String> {
            vec![record.to_lowercase()]
        }

        fn score(&self, incoming: &String, candidate: &String) -> MatchScore {
            let score = if incoming.eq_ignore_ascii_case(candidate) {
                1.0
            } else {
                0.7
            };
            MatchScore {
                total: score,
                breakdown: vec![("title".to_owned(), score)],
            }
        }
    }

    struct MergeTitles;

    impl ConflictResolver<String> for MergeTitles {
        type Canonical = Vec<String>;

        fn merge(&self, records: &[SourceRecord<String>]) -> Self::Canonical {
            records
                .iter()
                .map(|record| record.payload.clone())
                .collect()
        }
    }

    fn record(provider: &'static str, id: &str, title: &str) -> SourceRecord<String> {
        SourceRecord {
            key: SourceKey::new(provider, id),
            payload: title.to_owned(),
            fetched_at: SystemTime::UNIX_EPOCH,
            known_links: Vec::new(),
        }
    }

    fn reconciler(
        store: InMemoryStore<String>,
        auto_match: f32,
        review: f32,
        min_gap: f32,
    ) -> Reconciler<String, TitleMatcher, MergeTitles, InMemoryStore<String>> {
        let thresholds = test_value(Thresholds::new(auto_match, review, min_gap));
        Reconciler::new(TitleMatcher, MergeTitles, store, thresholds)
    }

    #[tokio::test]
    async fn known_links_take_priority_over_scoring() {
        let store = InMemoryStore::new();
        let original = record("anilist", "1", "Alpha");
        let id = test_value(
            store
                .upsert_link(
                    None,
                    original,
                    reconcile_core::LinkRelation::Exact,
                    vec!["alpha".into()],
                )
                .await,
        );
        let reconciler = reconciler(store.clone(), 0.9, 0.5, 0.1);
        let mut incoming = record("mal", "2", "Completely Different");
        incoming.known_links.push(SourceKey::new("anilist", "1"));
        let result = test_value(
            reconciler
                .ingest(incoming, reconcile_core::LinkRelation::Exact)
                .await,
        );
        assert_eq!(result.canonical_id, Some(id));
        assert!(matches!(result.decision, MatchDecision::AutoMatch(_)));
    }

    #[tokio::test]
    async fn matching_score_links_candidate() {
        let store = InMemoryStore::new();
        test_value(
            store
                .upsert_link(
                    None,
                    record("a", "1", "Alpha"),
                    reconcile_core::LinkRelation::Exact,
                    vec!["alpha".into()],
                )
                .await,
        );
        let reconciler = reconciler(store, 0.8, 0.5, 0.1);
        let result = test_value(
            reconciler
                .ingest(
                    record("b", "2", "Alpha"),
                    reconcile_core::LinkRelation::Exact,
                )
                .await,
        );
        assert!(matches!(result.decision, MatchDecision::AutoMatch(_)));
        assert_eq!(result.canonical.as_ref().map(Vec::len), Some(2));
    }

    #[tokio::test]
    async fn close_candidates_are_sent_to_review() {
        let store = InMemoryStore::new();
        test_value(
            store
                .upsert_link(
                    None,
                    record("a", "1", "Alpha"),
                    reconcile_core::LinkRelation::Exact,
                    vec!["new title".into()],
                )
                .await,
        );
        test_value(
            store
                .upsert_link(
                    None,
                    record("b", "2", "Beta"),
                    reconcile_core::LinkRelation::Exact,
                    vec!["new title".into()],
                )
                .await,
        );
        let reconciler = reconciler(store, 0.8, 0.5, 0.1);
        let result = test_value(
            reconciler
                .ingest(
                    record("c", "3", "New Title"),
                    reconcile_core::LinkRelation::Exact,
                )
                .await,
        );
        assert!(matches!(result.decision, MatchDecision::NeedsReview(_)));
        assert!(result.review.is_some());
    }

    #[tokio::test]
    async fn records_without_candidates_create_entities() {
        let reconciler = reconciler(InMemoryStore::new(), 0.8, 0.5, 0.1);
        let result = test_value(
            reconciler
                .ingest(
                    record("a", "1", "Alpha"),
                    reconcile_core::LinkRelation::Exact,
                )
                .await,
        );
        assert!(matches!(result.decision, MatchDecision::Reject(None)));
        assert!(result.canonical_id.is_some());
    }

    #[tokio::test]
    async fn part_of_relation_is_preserved() {
        let store = InMemoryStore::new();
        let original = record("tmdb", "show", "Alpha");
        let id = test_value(
            store
                .upsert_link(
                    None,
                    original,
                    reconcile_core::LinkRelation::Exact,
                    vec!["alpha".into()],
                )
                .await,
        );
        let reconciler = reconciler(store.clone(), 0.8, 0.5, 0.1);
        let result = test_value(
            reconciler
                .ingest(
                    record("mal", "season-2", "Alpha"),
                    reconcile_core::LinkRelation::PartOf { season: 2 },
                )
                .await,
        );
        assert_eq!(result.canonical_id, Some(id));
        let stored = test_value(store.get_records(id).await);
        assert_eq!(stored.len(), 2);
        assert!(
            stored.iter().any(|item| {
                item.relation == reconcile_core::LinkRelation::PartOf { season: 2 }
            })
        );
    }

    #[tokio::test]
    async fn conflicting_source_link_keeps_the_existing_record() {
        let store = InMemoryStore::new();
        let first_id = test_value(
            store
                .upsert_link(
                    None,
                    record("anilist", "1", "Original"),
                    reconcile_core::LinkRelation::Exact,
                    vec!["original".into()],
                )
                .await,
        );
        let other_id = test_value(
            store
                .upsert_link(
                    None,
                    record("mal", "2", "Other"),
                    reconcile_core::LinkRelation::Exact,
                    vec!["other".into()],
                )
                .await,
        );
        let conflict = store
            .upsert_link(
                Some(other_id),
                record("anilist", "1", "Overwritten"),
                reconcile_core::LinkRelation::Exact,
                vec!["other".into()],
            )
            .await;
        assert!(matches!(
            conflict,
            Err(StoreError::SourceAlreadyLinked { .. })
        ));
        let records = test_value(store.get_records(first_id).await);
        assert_eq!(
            records.first().map(|item| item.record.payload.as_str()),
            Some("Original")
        );
    }
}
