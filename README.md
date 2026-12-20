# reconcile-rs

A domain-agnostic Rust workspace for reconciling records from multiple sources into canonical entities. The core has no network, database, or runtime dependency; storage and matching are separate crates.

## Crates

- `reconcile-core`: source identities, exact and part-of links, match decisions, the `IdentityStore` contract, and reconciliation orchestration.
- `reconcile-matchers`: Unicode text normalization, Jaro-Winkler and Jaccard similarity, numeric tolerance, and weighted matchers.
- `reconcile-store`: thread-safe `InMemoryStore` with a blocking-key index.
- `anime-catalog`: offline AniList, MyAnimeList, and TMDB-style fixtures demonstrating exact links, seasonal links, scoring, and review cases.

The workspace targets Rust 2024 and uses `MIT OR Apache-2.0` licensing.

## Run

```sh
cargo test --workspace --all-features
cargo test --workspace --doc
cargo run -p anime-catalog
```

The framework currently includes only the in-memory store. A persistent PostgreSQL adapter and live provider clients are outside this version's scope.
