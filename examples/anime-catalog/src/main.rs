#![forbid(unsafe_code)]

use std::{collections::BTreeMap, time::SystemTime};

use anyhow::{Context, Result};
use reconcile_core::{
    CanonicalId, ConflictResolver, IdentityStore, LinkRelation, MatchDecision, MatchScore,
    ReconcileResult, Reconciler, SourceKey, SourceRecord, Thresholds, first_non_null,
    longest_string, prefer_provider, union_dedup,
};
use reconcile_matchers::{
    WeightedMatcher, jaro_winkler_similarity, numeric_similarity, title_similarity,
};
use reconcile_store::InMemoryStore;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
struct RawSourceKey {
    provider: String,
    id: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Fixture {
    provider: String,
    id: String,
    title: String,
    year: Option<i32>,
    studio: Option<String>,
    franchise: String,
    genres: Vec<String>,
    known_links: Vec<RawSourceKey>,
    relation: String,
    season: Option<u16>,
}

#[derive(Clone, Debug)]
struct AnimeRecord {
    title: String,
    year: Option<i32>,
    studio: Option<String>,
    franchise: String,
    genres: Vec<String>,
}

#[derive(Clone, Debug)]
struct CanonicalAnime {
    title: String,
    title_source: String,
    year: Option<i32>,
    year_source: Option<String>,
    studio: Option<String>,
    studio_source: Option<String>,
    genres: Vec<String>,
}

struct AnimeMerge;

impl ConflictResolver<AnimeRecord> for AnimeMerge {
    type Canonical = CanonicalAnime;

    fn merge(&self, records: &[SourceRecord<AnimeRecord>]) -> Self::Canonical {
        let title = prefer_provider(records, &["mal", "anilist", "tmdb"], |record| {
            Some(&record.title)
        })
        .unwrap_or_default();
        let title_source = ["mal", "anilist", "tmdb"]
            .iter()
            .find_map(|provider| {
                records
                    .iter()
                    .find(|source| {
                        source.key.provider == **provider && source.payload.title == title
                    })
                    .map(|source| format!("{}:{}", source.key.provider, source.key.external_id))
            })
            .unwrap_or_default();
        let year = first_non_null(records.iter().map(|record| record.payload.year));
        let year_source = year.and_then(|value| {
            records
                .iter()
                .find(|record| record.payload.year == Some(value))
                .map(|record| format!("{}:{}", record.key.provider, record.key.external_id))
        });
        let studio = longest_string(
            records
                .iter()
                .map(|record| record.payload.studio.as_deref()),
        );
        let studio_source = studio.as_ref().and_then(|value| {
            records
                .iter()
                .find(|record| record.payload.studio.as_ref() == Some(value))
                .map(|record| format!("{}:{}", record.key.provider, record.key.external_id))
        });
        let genres = union_dedup(
            records
                .iter()
                .flat_map(|record| record.payload.genres.iter().cloned()),
        );
        CanonicalAnime {
            title,
            title_source,
            year,
            year_source,
            studio,
            studio_source,
            genres,
        }
    }
}

fn relation(fixture: &Fixture) -> LinkRelation {
    if fixture.relation == "part_of" {
        LinkRelation::PartOf {
            season: fixture.season.unwrap_or(1),
        }
    } else {
        LinkRelation::Exact
    }
}

fn source_record(fixture: Fixture) -> SourceRecord<AnimeRecord> {
    let known_links = fixture
        .known_links
        .into_iter()
        .map(|link| SourceKey::new(link.provider, link.id))
        .collect();
    SourceRecord {
        key: SourceKey::new(fixture.provider, fixture.id),
        payload: AnimeRecord {
            title: fixture.title,
            year: fixture.year,
            studio: fixture.studio,
            franchise: fixture.franchise,
            genres: fixture.genres,
        },
        fetched_at: SystemTime::UNIX_EPOCH,
        known_links,
    }
}

fn matcher() -> Result<WeightedMatcher<AnimeRecord>, reconcile_matchers::InvalidWeight> {
    WeightedMatcher::new()
        .add_component(
            "title",
            0.65,
            |record: &AnimeRecord| vec![record.franchise.clone()],
            |left, right| Some(title_similarity(&left.title, &right.title)),
        )?
        .add_component(
            "year",
            0.15,
            |_| Vec::new(),
            |left, right| numeric_similarity(left.year, right.year, 1),
        )?
        .add_component(
            "studio",
            0.20,
            |_| Vec::new(),
            |left, right| {
                left.studio
                    .as_deref()
                    .zip(right.studio.as_deref())
                    .map(|(left, right)| jaro_winkler_similarity(left, right))
            },
        )
}

fn format_score(score: &MatchScore) -> String {
    score
        .breakdown
        .iter()
        .map(|(name, value)| format!("{name}={value:.2}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_result(result: &ReconcileResult<CanonicalAnime, AnimeRecord>) {
    match &result.decision {
        MatchDecision::AutoMatch(candidate) => println!(
            "matched #{} ({:.2}; {})",
            candidate.canonical_id.0,
            candidate.score.total,
            format_score(&candidate.score)
        ),
        MatchDecision::Reject(_) => {
            println!("created #{}", result.canonical_id.map_or(0, |id| id.0));
        }
        MatchDecision::NeedsReview(candidates) => {
            let scores = candidates
                .iter()
                .map(|candidate| {
                    format!(
                        "#{} {:.2} [{}]",
                        candidate.canonical_id.0,
                        candidate.score.total,
                        format_score(&candidate.score)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            println!("queued for review: {scores}");
        }
    }
}

fn print_entity(id: CanonicalId, entity: &CanonicalAnime) {
    println!(
        "#{} {} ({}) | year={} ({}) | studio={} ({}) | genres={}",
        id.0,
        entity.title,
        entity.title_source,
        entity
            .year
            .map_or_else(|| "unknown".to_owned(), |year| year.to_string()),
        entity.year_source.as_deref().unwrap_or("none"),
        entity.studio.as_deref().unwrap_or("unknown"),
        entity.studio_source.as_deref().unwrap_or("none"),
        entity.genres.join(", ")
    );
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let fixtures: Vec<Fixture> = serde_json::from_str(include_str!("../fixtures/catalog.json"))
        .context("parse anime catalog fixtures")?;
    let store = InMemoryStore::new();
    let thresholds = Thresholds::new(0.82, 0.60, 0.35)?;
    let reconciler = Reconciler::new(matcher()?, AnimeMerge, store.clone(), thresholds);
    let mut entities = BTreeMap::<CanonicalId, CanonicalAnime>::new();
    let mut reviews = Vec::new();

    for fixture in fixtures {
        let source = source_record(fixture.clone());
        if fixture.relation == "seed" {
            let id = store
                .upsert_link(
                    None,
                    source.clone(),
                    LinkRelation::Exact,
                    vec![source.payload.franchise.clone()],
                )
                .await?;
            let linked = store.get_records(id).await?;
            entities.insert(
                id,
                AnimeMerge.merge(
                    &linked
                        .into_iter()
                        .map(|item| item.record)
                        .collect::<Vec<_>>(),
                ),
            );
            continue;
        }

        let result = reconciler.ingest(source, relation(&fixture)).await?;
        if let (Some(id), Some(canonical)) = (result.canonical_id, result.canonical.clone()) {
            entities.insert(id, canonical);
        }
        if result.review.is_some() {
            reviews.push(result.clone());
        }
        print!(
            "{}:{} [{:?}] ",
            fixture.provider,
            fixture.id,
            relation(&fixture)
        );
        print_result(&result);
    }

    println!("\n=== Reconciled entities ===");
    for (id, entity) in &entities {
        print_entity(*id, entity);
    }

    println!("\n=== Review queue ===");
    for item in reviews {
        if let Some(review) = item.review {
            println!(
                "{}: {}",
                review.incoming.key.provider, review.incoming.payload.title
            );
            for candidate in review.candidates {
                println!(
                    "  candidate #{} score {:.2}: {}",
                    candidate.canonical_id.0,
                    candidate.score.total,
                    format_score(&candidate.score)
                );
            }
        }
    }
    Ok(())
}
