#![forbid(unsafe_code)]

use std::{borrow::Cow, future::Future, time::SystemTime};

use thiserror::Error;

/// Identifies a record in its source system.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SourceKey {
    /// Stable name of the source provider.
    pub provider: Cow<'static, str>,
    /// Identifier assigned by the source provider.
    pub external_id: String,
}

impl SourceKey {
    /// Creates a source key from a provider name and external identifier.
    pub fn new(provider: impl Into<Cow<'static, str>>, external_id: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            external_id: external_id.into(),
        }
    }
}

/// A provider record and the source identifiers it already knows about.
#[derive(Clone, Debug)]
pub struct SourceRecord<T> {
    /// Source identity of this record.
    pub key: SourceKey,
    /// Provider-specific payload.
    pub payload: T,
    /// Time at which the payload was fetched.
    pub fetched_at: SystemTime,
    /// Other source identities already associated with this record.
    pub known_links: Vec<SourceKey>,
}

/// Describes how a source record relates to its canonical entity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkRelation {
    /// The source record and canonical entity refer to the same entity.
    Exact,
    /// The source record represents one season of the canonical entity.
    PartOf { season: u16 },
}

/// Stable identifier for a reconciled entity.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CanonicalId(pub u64);

/// Score and named component scores for a candidate comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchScore {
    /// Overall score, conventionally between `0.0` and `1.0`.
    pub total: f32,
    /// Named score components used to explain the total.
    pub breakdown: Vec<(String, f32)>,
}

/// A candidate entity and the score that led to its consideration.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchCandidate {
    /// Candidate's canonical identity.
    pub canonical_id: CanonicalId,
    /// Score for the best matching source record in that entity.
    pub score: MatchScore,
}

/// Outcome of applying the configured matching thresholds.
#[derive(Clone, Debug, PartialEq)]
pub enum MatchDecision {
    /// A candidate passed the automatic-match threshold.
    AutoMatch(MatchCandidate),
    /// Multiple plausible candidates require a human decision.
    NeedsReview(Vec<MatchCandidate>),
    /// No candidate passed the review threshold.
    Reject(Option<MatchCandidate>),
}

/// Stored source record along with its relation to the canonical entity.
#[derive(Clone, Debug)]
pub struct LinkedRecord<T> {
    /// Canonical entity containing this record.
    pub canonical_id: CanonicalId,
    /// Provider record stored in the identity graph.
    pub record: SourceRecord<T>,
    /// Relation of this source record to its canonical entity.
    pub relation: LinkRelation,
}

/// A source record waiting for a human to select a candidate.
#[derive(Clone, Debug)]
pub struct ReviewItem<T> {
    /// Record that could not be assigned automatically.
    pub incoming: SourceRecord<T>,
    /// Plausible canonical entities in descending score order.
    pub candidates: Vec<MatchCandidate>,
}

/// Detailed result of reconciling one incoming record.
#[derive(Clone, Debug)]
pub struct ReconcileResult<C, T> {
    /// Match classification and candidate evidence.
    pub decision: MatchDecision,
    /// Canonical identifier when the record was linked or created.
    pub canonical_id: Option<CanonicalId>,
    /// Merged entity when the record was linked or created.
    pub canonical: Option<C>,
    /// Review payload when a human decision is required.
    pub review: Option<ReviewItem<T>>,
}

/// Selects stable keys used to narrow the candidate set and scores record pairs.
///
/// # Example
///
/// ```
/// use reconcile_core::{CandidateMatcher, MatchScore};
///
/// struct Titles;
/// impl CandidateMatcher<String> for Titles {
///     fn blocking_keys(&self, title: &String) -> Vec<String> { vec![title.to_lowercase()] }
///     fn score(&self, left: &String, right: &String) -> MatchScore {
///         let score = f32::from(left.eq_ignore_ascii_case(right));
///         MatchScore { total: score, breakdown: vec![("title".into(), score)] }
///     }
/// }
/// let score = Titles.score(&"Cat".to_owned(), &"cat".to_owned());
/// assert_eq!(score.total, 1.0);
/// ```
pub trait CandidateMatcher<T> {
    /// Returns blocking keys for a record; shared keys indicate candidates.
    fn blocking_keys(&self, record: &T) -> Vec<String>;

    /// Scores an incoming payload against one stored candidate payload.
    fn score(&self, incoming: &T, candidate: &T) -> MatchScore;
}

/// Combines source records into the application's canonical representation.
pub trait ConflictResolver<T> {
    /// Canonical representation produced by this resolver.
    type Canonical;

    /// Merges records in the order returned by the identity store.
    fn merge(&self, records: &[SourceRecord<T>]) -> Self::Canonical;
}

/// Chooses the first non-empty value produced by an iterator.
#[must_use]
pub fn first_non_null<T>(values: impl IntoIterator<Item = Option<T>>) -> Option<T> {
    values.into_iter().flatten().next()
}

/// Chooses the longest available string, keeping the first value on ties.
#[must_use]
pub fn longest_string<'a>(values: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    values
        .into_iter()
        .flatten()
        .reduce(|best, value| {
            if value.chars().count() > best.chars().count() {
                value
            } else {
                best
            }
        })
        .map(str::to_owned)
}

/// Chooses the field value from the first preferred provider that supplies one.
#[must_use]
pub fn prefer_provider<T, V: Clone>(
    records: &[SourceRecord<T>],
    provider_priority: &[&str],
    field: impl for<'a> Fn(&'a T) -> Option<&'a V>,
) -> Option<V> {
    provider_priority.iter().find_map(|provider| {
        records
            .iter()
            .find(|record| record.key.provider == **provider)
            .and_then(|record| field(&record.payload))
            .cloned()
    })
}

/// Deduplicates values while preserving their first-seen order.
#[must_use]
pub fn union_dedup<T: Clone + Eq + std::hash::Hash>(values: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    for value in values {
        if seen.insert(value.clone()) {
            unique.push(value);
        }
    }
    unique
}

/// Errors returned by identity-store implementations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StoreError {
    /// A source key is already attached to a different canonical entity.
    #[error("source key {key:?} is already linked to canonical entity {existing:?}")]
    SourceAlreadyLinked {
        /// Conflicting source identity.
        key: SourceKey,
        /// Canonical identity already associated with the key.
        existing: CanonicalId,
    },
    /// No further canonical identifiers can be allocated.
    #[error("canonical identifier space is exhausted")]
    IdExhausted,
}

/// Asynchronous storage contract for source records and their identity links.
///
/// Implementations should return candidates matching at least one blocking key.
pub trait IdentityStore<T>: Send + Sync {
    /// Finds the canonical entity associated with a source key.
    ///
    /// # Errors
    ///
    /// Returns a store error if the lookup cannot be completed.
    fn find_by_source(
        &self,
        key: &SourceKey,
    ) -> impl Future<Output = Result<Option<CanonicalId>, StoreError>> + Send;

    /// Finds stored records matching one or more blocking keys.
    ///
    /// # Errors
    ///
    /// Returns a store error if the lookup cannot be completed.
    fn find_candidates(
        &self,
        blocking_keys: &[String],
    ) -> impl Future<Output = Result<Vec<LinkedRecord<T>>, StoreError>> + Send;

    /// Links a record to an entity, or creates an entity when `canonical_id` is `None`.
    ///
    /// # Errors
    ///
    /// Returns a store error if the source key conflicts with an existing link or
    /// if the store cannot allocate a canonical identifier.
    fn upsert_link(
        &self,
        canonical_id: Option<CanonicalId>,
        record: SourceRecord<T>,
        relation: LinkRelation,
        blocking_keys: Vec<String>,
    ) -> impl Future<Output = Result<CanonicalId, StoreError>> + Send;

    /// Returns all records linked to a canonical entity.
    ///
    /// # Errors
    ///
    /// Returns a store error if the lookup cannot be completed.
    fn get_records(
        &self,
        canonical_id: CanonicalId,
    ) -> impl Future<Output = Result<Vec<LinkedRecord<T>>, StoreError>> + Send;
}

/// Validated score thresholds and the minimum separation for automatic matching.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thresholds {
    /// Minimum best score required for automatic matching.
    pub auto_match: f32,
    /// Minimum score required for inclusion in the review queue.
    pub review: f32,
    /// Minimum lead over the second candidate required for automatic matching.
    pub min_gap: f32,
}

/// Invalid match threshold configuration.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error(
    "thresholds must be finite and satisfy 0 <= review <= auto_match <= 1 and 0 <= min_gap <= 1"
)]
pub struct InvalidThresholds;

impl Thresholds {
    /// Creates thresholds after validating their score ranges and ordering.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidThresholds`] when a value is non-finite, outside `0..=1`,
    /// or the review threshold exceeds the automatic-match threshold.
    pub fn new(auto_match: f32, review: f32, min_gap: f32) -> Result<Self, InvalidThresholds> {
        let valid = auto_match.is_finite()
            && review.is_finite()
            && min_gap.is_finite()
            && (0.0..=1.0).contains(&review)
            && (review..=1.0).contains(&auto_match)
            && (0.0..=1.0).contains(&min_gap);
        if valid {
            Ok(Self {
                auto_match,
                review,
                min_gap,
            })
        } else {
            Err(InvalidThresholds)
        }
    }
}

/// Errors returned while reconciling an incoming record.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReconcileError {
    /// The identity store rejected an operation.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Coordinates candidate search, scoring, threshold decisions, and record storage.
pub struct Reconciler<T, M, R, S> {
    matcher: M,
    resolver: R,
    store: S,
    thresholds: Thresholds,
    marker: std::marker::PhantomData<fn() -> T>,
}

impl<T, M, R, S> Reconciler<T, M, R, S>
where
    T: Clone + Send + Sync,
    M: CandidateMatcher<T> + Send + Sync,
    R: ConflictResolver<T> + Send + Sync,
    S: IdentityStore<T>,
{
    /// Creates a reconciler with its matcher, merge policy, store, and thresholds.
    pub fn new(matcher: M, resolver: R, store: S, thresholds: Thresholds) -> Self {
        Self {
            matcher,
            resolver,
            store,
            thresholds,
            marker: std::marker::PhantomData,
        }
    }

    /// Reconciles a record, honoring known links before blocking-key scoring.
    ///
    /// # Errors
    ///
    /// Returns [`ReconcileError`] if the identity store rejects an operation.
    pub async fn ingest(
        &self,
        incoming: SourceRecord<T>,
        relation: LinkRelation,
    ) -> Result<ReconcileResult<R::Canonical, T>, ReconcileError> {
        let linked_id = self.find_known_link(&incoming.known_links).await?;
        let blocking_keys = self.matcher.blocking_keys(&incoming.payload);
        if let Some(canonical_id) = linked_id {
            return self
                .store_record(
                    canonical_id,
                    incoming,
                    relation,
                    blocking_keys,
                    MatchDecision::AutoMatch(MatchCandidate {
                        canonical_id,
                        score: MatchScore {
                            total: 1.0,
                            breakdown: vec![("known_link".to_owned(), 1.0)],
                        },
                    }),
                )
                .await;
        }

        let linked_candidates = self.store.find_candidates(&blocking_keys).await?;
        let candidates = self.rank_candidates(&incoming.payload, linked_candidates);
        let decision = self.decide(candidates);

        match decision {
            MatchDecision::AutoMatch(candidate) => {
                self.store_record(
                    candidate.canonical_id,
                    incoming,
                    relation,
                    blocking_keys,
                    MatchDecision::AutoMatch(candidate),
                )
                .await
            }
            MatchDecision::NeedsReview(candidates) => Ok(ReconcileResult {
                decision: MatchDecision::NeedsReview(candidates.clone()),
                canonical_id: None,
                canonical: None,
                review: Some(ReviewItem {
                    incoming,
                    candidates,
                }),
            }),
            MatchDecision::Reject(best_candidate) => {
                let canonical_id = self
                    .store
                    .upsert_link(None, incoming, LinkRelation::Exact, blocking_keys)
                    .await?;
                let records = self.store.get_records(canonical_id).await?;
                let canonical = self.resolver.merge(
                    &records
                        .iter()
                        .map(|item| item.record.clone())
                        .collect::<Vec<_>>(),
                );
                Ok(ReconcileResult {
                    decision: MatchDecision::Reject(best_candidate),
                    canonical_id: Some(canonical_id),
                    canonical: Some(canonical),
                    review: None,
                })
            }
        }
    }

    async fn find_known_link(
        &self,
        known_links: &[SourceKey],
    ) -> Result<Option<CanonicalId>, ReconcileError> {
        for key in known_links {
            if let Some(id) = self.store.find_by_source(key).await? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    fn rank_candidates(&self, incoming: &T, records: Vec<LinkedRecord<T>>) -> Vec<MatchCandidate> {
        let mut best_by_entity = std::collections::BTreeMap::<CanonicalId, MatchScore>::new();
        for item in records {
            let score = self.matcher.score(incoming, &item.record.payload);
            best_by_entity
                .entry(item.canonical_id)
                .and_modify(|best| {
                    if score.total > best.total {
                        *best = score.clone();
                    }
                })
                .or_insert(score);
        }
        let mut candidates = best_by_entity
            .into_iter()
            .map(|(canonical_id, score)| MatchCandidate {
                canonical_id,
                score,
            })
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| right.score.total.total_cmp(&left.score.total));
        candidates
    }

    fn decide(&self, mut candidates: Vec<MatchCandidate>) -> MatchDecision {
        candidates.retain(|candidate| (0.0..=1.0).contains(&candidate.score.total));
        let Some(best) = candidates.first().cloned() else {
            return MatchDecision::Reject(None);
        };
        if best.score.total < self.thresholds.review {
            return MatchDecision::Reject(Some(best));
        }
        let ambiguous = candidates.get(1).is_some_and(|second| {
            second.score.total >= self.thresholds.review
                && best.score.total - second.score.total < self.thresholds.min_gap
        });
        if ambiguous {
            return MatchDecision::NeedsReview(candidates);
        }
        if best.score.total >= self.thresholds.auto_match {
            MatchDecision::AutoMatch(best)
        } else {
            MatchDecision::NeedsReview(candidates)
        }
    }

    async fn store_record(
        &self,
        canonical_id: CanonicalId,
        incoming: SourceRecord<T>,
        relation: LinkRelation,
        blocking_keys: Vec<String>,
        decision: MatchDecision,
    ) -> Result<ReconcileResult<R::Canonical, T>, ReconcileError> {
        let id = self
            .store
            .upsert_link(Some(canonical_id), incoming, relation, blocking_keys)
            .await?;
        let records = self.store.get_records(id).await?;
        let source_records = records
            .into_iter()
            .map(|item| item.record)
            .collect::<Vec<_>>();
        Ok(ReconcileResult {
            decision,
            canonical_id: Some(id),
            canonical: Some(self.resolver.merge(&source_records)),
            review: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ensures threshold validation rejects NaN and inverted ranges.
    #[test]
    fn thresholds_reject_invalid_values() {
        assert!(Thresholds::new(0.8, 0.9, 0.1).is_err());
        assert!(Thresholds::new(f32::NAN, 0.5, 0.1).is_err());
    }

    #[test]
    fn merge_helpers_apply_provider_length_first_and_union_policies() {
        let records = vec![
            SourceRecord {
                key: SourceKey::new("tmdb", "1"),
                payload: ("short".to_owned(), None),
                fetched_at: SystemTime::UNIX_EPOCH,
                known_links: Vec::new(),
            },
            SourceRecord {
                key: SourceKey::new("mal", "2"),
                payload: ("longer title".to_owned(), Some(2020)),
                fetched_at: SystemTime::UNIX_EPOCH,
                known_links: Vec::new(),
            },
        ];
        assert_eq!(
            prefer_provider(&records, &["mal", "tmdb"], |payload| Some(&payload.0)),
            Some("longer title".to_owned())
        );
        assert_eq!(
            longest_string(records.iter().map(|record| Some(record.payload.0.as_str()))),
            Some("longer title".to_owned())
        );
        assert_eq!(
            first_non_null(records.iter().map(|record| record.payload.1)),
            Some(2020)
        );
        assert_eq!(union_dedup(["a", "b", "a"]), ["a", "b"]);
    }
}
