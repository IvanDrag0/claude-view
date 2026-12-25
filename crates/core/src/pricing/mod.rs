//! Pricing engine for Claude model cost calculations.
//!
//! Single source of truth: `data/anthropic-pricing.json` (embedded at compile time).
//! No network dependency, no SQLite cache, no runtime merge.

mod audit;
mod calculate;
mod extract;
mod foreign;
mod loader;
mod lookup;
mod types;

pub use audit::scan_unpriced_models;
pub use calculate::{
    calculate_cost, calculate_cost_of_sum, calculate_cost_usd, finalize_cost_breakdown,
};
pub use extract::extract_usage_tokens;
pub use foreign::{cost_for_totals, lookup_foreign_pricing};
pub use loader::load_pricing;
pub use lookup::{lookup_pricing, resolve_model_alias};
pub use types::{
    CacheStatus, CostBreakdown, LongPromptPricing, ModelPricing, PricingTable, TokenBreakdown,
    TokenUsage,
};

/// Version of the pricing computation pipeline.
///
/// Bump this when pricing logic changes in a way that affects historical
/// `total_cost_usd` aggregates stored in the database — new cache tiers,
/// extraction bugfixes, new token breakdown fields, or rate changes that
/// would produce different values for the same JSONL input.
///
/// On next server startup, the combined registry+pricing fingerprint will
/// mismatch the stored hash, triggering `mark_all_sessions_for_reindex()`
/// so stored aggregates catch up to the latest computation.
///
/// ## History
///
/// - **v1**: Initial pricing pipeline.
/// - **v2**: 2026-04-05 — `TurnBoundaryAccumulator::add_usage()` switched
///   from untyped `serde_json::Value` to typed `&TokenUsage`, extracting
///   nested `cache_creation.ephemeral_{5m,1h}_input_tokens`. Pre-v2 turns
///   with 1-hour cache usage were under-priced ~37.5% (5m rate applied to
///   1h tokens).
/// - **v3**: 2026-06-02 — `lookup_pricing` gained a family-nearest-version
///   fallback (`lookup::family_nearest_pricing`): a brand-new point release
///   (e.g. `claude-opus-4-8`) now inherits the newest known same-family rate
///   instead of being left unpriced. Added the exact `claude-opus-4-8` row.
///   Pre-v3, sessions whose model post-dated the pricing table were stored with
///   NULL/zero `total_cost_usd` (UI showed "Unavailable"); reindex recomputes
///   them with real costs.
/// - **v5**: 2026-12-25 - added Fable 5.2, Mythos 5.2, Opus 5.6, Sonnet 5.6 and
///   Haiku 5.5, and removed the family fallback: it priced those models at an
///   older release's rates. A version the table does not list has no price.
/// - **v6**: 2026-12-25 - a Haiku 5.5 request with a prompt over 100,000 tokens is
///   priced at its long-prompt rates, and a 1-hour cache write of Sonnet 4 and 4.5
///   at its normal rate.
pub const PRICING_VERSION: u32 = 6;
