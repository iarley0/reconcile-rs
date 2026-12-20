#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use reconcile_core::{CandidateMatcher, MatchScore};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Normalizes text for case-insensitive, accent-insensitive comparisons.
#[must_use]
pub fn normalize_text(value: &str) -> String {
    value
        .nfkd()
        .filter(|character| !is_combining_mark(*character))
        .flat_map(char::to_lowercase)
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Normalizes common English and romaji anime title forms.
#[must_use]
pub fn normalize_anime_title(value: &str) -> String {
    let normalized = normalize_text(value);
    // shortcut: only known title aliases are mapped, expand this list when more pairs need it.
    let aliased = normalized
        .replace("shingeki no kyojin", "attack on titan")
        .replace("boku no hero academia", "my hero academia");
    aliased
        .split_whitespace()
        .filter(|token| *token != "the")
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns Jaro-Winkler similarity between two normalized strings.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    reason = "the public score type is f32 and Jaro-Winkler is bounded to 0..=1"
)]
pub fn jaro_winkler_similarity(left: &str, right: &str) -> f32 {
    let left = normalize_text(left);
    let right = normalize_text(right);
    strsim::jaro_winkler(&left, &right) as f32
}

/// Returns token-set Jaccard similarity between two strings.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "token counts are divided as a ratio and the score type is f32"
)]
pub fn jaccard_similarity(left: &str, right: &str) -> f32 {
    let left = normalize_text(left);
    let right = normalize_text(right);
    let left = left.split_whitespace().collect::<BTreeSet<_>>();
    let right = right.split_whitespace().collect::<BTreeSet<_>>();
    let union = left.union(&right).count();
    if union == 0 {
        1.0
    } else {
        left.intersection(&right).count() as f32 / union as f32
    }
}

/// A combined Jaro-Winkler and token Jaccard score for title strings.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    reason = "the public score type is f32 and Jaro-Winkler is bounded to 0..=1"
)]
pub fn title_similarity(left: &str, right: &str) -> f32 {
    let left = normalize_anime_title(left);
    let right = normalize_anime_title(right);
    f32::midpoint(
        strsim::jaro_winkler(&left, &right) as f32,
        jaccard_similarity(&left, &right),
    )
}

/// Compares optional numeric values, treating values within `tolerance` as equal.
#[must_use]
pub fn numeric_similarity(left: Option<i32>, right: Option<i32>, tolerance: u32) -> Option<f32> {
    let (Some(left), Some(right)) = (left, right) else {
        return None;
    };
    let distance = left.abs_diff(right);
    Some(f32::from(distance <= tolerance))
}

type BlockingFn<T> = Box<dyn Fn(&T) -> Vec<String> + Send + Sync>;
type ScoringFn<T> = Box<dyn Fn(&T, &T) -> Option<f32> + Send + Sync>;

struct WeightedComponent<T> {
    name: String,
    weight: f32,
    blocking_keys: BlockingFn<T>,
    score: ScoringFn<T>,
}

/// Composes named comparators into a weighted, explainable [`CandidateMatcher`].
pub struct WeightedMatcher<T> {
    components: Vec<WeightedComponent<T>>,
}

/// Invalid comparator weight passed to [`WeightedMatcher::add_component`].
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
#[error("component weight must be finite and greater than zero")]
pub struct InvalidWeight;

impl<T> Default for WeightedMatcher<T> {
    fn default() -> Self {
        Self {
            components: Vec::new(),
        }
    }
}

impl<T> WeightedMatcher<T> {
    /// Creates an empty weighted matcher.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a named scorer, its blocking-key function, and its aggregation weight.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidWeight`] when `weight` is non-finite or not positive.
    pub fn add_component(
        mut self,
        name: impl Into<String>,
        weight: f32,
        blocking_keys: impl Fn(&T) -> Vec<String> + Send + Sync + 'static,
        score: impl Fn(&T, &T) -> Option<f32> + Send + Sync + 'static,
    ) -> Result<Self, InvalidWeight> {
        if !weight.is_finite() || weight <= 0.0 {
            return Err(InvalidWeight);
        }
        self.components.push(WeightedComponent {
            name: name.into(),
            weight,
            blocking_keys: Box::new(blocking_keys),
            score: Box::new(score),
        });
        Ok(self)
    }
}

impl<T> CandidateMatcher<T> for WeightedMatcher<T> {
    fn blocking_keys(&self, record: &T) -> Vec<String> {
        self.components
            .iter()
            .flat_map(|component| (component.blocking_keys)(record))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn score(&self, incoming: &T, candidate: &T) -> MatchScore {
        let mut weighted_total = 0.0;
        let mut total_weight = 0.0;
        let mut breakdown = Vec::new();
        for component in &self.components {
            if let Some(score) = (component.score)(incoming, candidate)
                .filter(|score| score.is_finite() && (0.0..=1.0).contains(score))
            {
                weighted_total += component.weight * score;
                total_weight += component.weight;
                breakdown.push((component.name.clone(), score));
            }
        }
        MatchScore {
            total: if total_weight == 0.0 {
                0.0
            } else {
                weighted_total / total_weight
            },
            breakdown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        WeightedMatcher, jaccard_similarity, jaro_winkler_similarity, normalize_anime_title,
        normalize_text, numeric_similarity, title_similarity,
    };
    use reconcile_core::CandidateMatcher;

    #[test]
    fn normalizes_accents_punctuation_and_spacing() {
        assert_eq!(normalize_text("  Café—Noir! "), "cafe noir");
    }

    #[test]
    fn recognizes_romaji_and_english_anime_title_alias() {
        let left = normalize_anime_title("Shingeki no Kyojin: The Final Season");
        let right = normalize_anime_title("Attack on Titan Final Season");
        assert_eq!(left, right);
        assert!(
            title_similarity(
                "Shingeki no Kyojin: The Final Season",
                "Attack on Titan Final Season"
            ) > 0.95
        );
    }

    #[test]
    fn provides_reusable_string_and_numeric_scores() {
        assert!(jaro_winkler_similarity("Final Season", "Final Seasons") > 0.9);
        assert!(jaccard_similarity("Attack on Titan", "Attack on Titan Final Season") > 0.5);
        assert_eq!(numeric_similarity(Some(2024), Some(2025), 1), Some(1.0));
        assert_eq!(numeric_similarity(Some(12), Some(14), 1), Some(0.0));
        assert_eq!(numeric_similarity(None, Some(1), 1), None);
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "unwrap is limited to test assertions")]
    fn weighted_matcher_aggregates_and_explains_scores() {
        let matcher = WeightedMatcher::new()
            .add_component(
                "title",
                0.75,
                |value: &String| vec![value.to_lowercase()],
                |left, right| Some(title_similarity(left, right)),
            )
            .and_then(|matcher| {
                matcher.add_component("year", 0.25, |_| Vec::new(), |_, _| Some(0.0))
            })
            .unwrap();
        let score = matcher.score(&"A title".to_owned(), &"A title".to_owned());
        assert_eq!(score.total, 0.75);
        assert_eq!(score.breakdown.len(), 2);
        assert_eq!(
            matcher.blocking_keys(&"A title".to_owned()),
            vec!["a title"]
        );
    }
}
