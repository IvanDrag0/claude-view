use std::collections::HashMap;

use super::types::ModelPricing;

/// Resolve model aliases ("haiku", "sonnet", "opus") to current-gen full model IDs.
///
/// Full model IDs pass through unchanged. Returns `None` for "inherit" or unknown aliases.
/// Note: aliases are also flattened into the pricing HashMap by `load_pricing()`,
/// so this function serves as a secondary fallback.
pub fn resolve_model_alias(alias: &str) -> Option<&'static str> {
    match alias {
        "haiku" => Some("claude-haiku-4-5-20251001"),
        "sonnet" => Some("claude-sonnet-4-6"),
        "opus" => Some("claude-opus-4-6"),
        _ if alias.starts_with("claude-") => None,
        _ => None,
    }
}

/// Drop a trailing `-YYYYMMDD` release date from a model id.
fn without_date(model_id: &str) -> &str {
    match model_id.rsplit_once('-') {
        Some((base, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => model_id,
    }
}

/// Look up pricing for a model ID.
///
/// Resolution order: exact, alias, then the same model under another release date
/// (`claude-sonnet-4-5` and `claude-sonnet-4-5-20250929`). A version the table does
/// not list has no price: point releases do change rates.
pub fn lookup_pricing<'a>(
    model_id: &str,
    pricing: &'a HashMap<String, ModelPricing>,
) -> Option<&'a ModelPricing> {
    // The session index stores some versions with a dot ("claude-3.5-sonnet").
    let dashed = model_id.replace('.', "-");
    let id = resolve_model_alias(&dashed).unwrap_or(&dashed);
    pricing.get(id).or_else(|| {
        pricing
            .iter()
            .filter(|(key, _)| without_date(key) == without_date(id))
            .max_by_key(|(key, _)| *key)
            .map(|(_, p)| p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::load_pricing;

    #[test]
    fn test_resolve_model_alias() {
        assert_eq!(
            resolve_model_alias("haiku"),
            Some("claude-haiku-4-5-20251001")
        );
        assert_eq!(resolve_model_alias("sonnet"), Some("claude-sonnet-4-6"));
        assert_eq!(resolve_model_alias("opus"), Some("claude-opus-4-6"));
        assert_eq!(resolve_model_alias("claude-opus-4-6"), None);
        assert_eq!(resolve_model_alias("inherit"), None);
        assert_eq!(resolve_model_alias("unknown"), None);
    }

    #[test]
    fn test_lookup_pricing_resolves_alias() {
        let pricing = load_pricing();
        let haiku_pricing = lookup_pricing("haiku", &pricing);
        assert!(
            haiku_pricing.is_some(),
            "haiku alias should resolve to pricing"
        );
        let haiku_direct = pricing.get("claude-haiku-4-5-20251001").unwrap();
        assert_eq!(
            haiku_pricing.unwrap().input_cost_per_token,
            haiku_direct.input_cost_per_token,
        );
        assert!(lookup_pricing("sonnet", &pricing).is_some());
        assert!(lookup_pricing("opus", &pricing).is_some());
    }

    #[test]
    fn newer_point_release_is_not_priced_as_the_older_one() {
        let pricing = load_pricing();
        assert!(lookup_pricing("claude-opus-5-9", &pricing).is_none());
    }

    #[test]
    fn test_prefix_lookup_sonnet_46_dated() {
        let pricing = load_pricing();
        assert!(lookup_pricing("claude-sonnet-4-6-20260301", &pricing).is_some());
    }

    #[test]
    fn test_alias_resolves_on_unflattened_table() {
        // A table WITHOUT flattened aliases exercises the resolve_model_alias branch.
        let full = load_pricing();
        let mut table: HashMap<String, ModelPricing> = HashMap::new();
        table.insert(
            "claude-opus-4-6".to_string(),
            full.get("claude-opus-4-6").unwrap().clone(),
        );
        assert!(lookup_pricing("opus", &table).is_some());
    }
}

#[cfg(test)]
mod pricing_regression_89 {
    #[test]
    fn review_mythos_dated_prefix_is_deterministic() {
        let original = crate::pricing::load_pricing();
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..64 {
            let table: std::collections::HashMap<_, _> = original
                .iter()
                .map(|(k, p)| (k.clone(), p.clone()))
                .collect();
            let p = super::lookup_pricing("claude-mythos-5-1-20260901", &table).unwrap();
            seen.insert((p.cache_read_cost_per_token * 1e9).round() as i64);
        }
        assert_eq!(
            seen,
            std::collections::BTreeSet::from([250]),
            "Supported date suffix must preserve the exact base-model price"
        );
    }
}

#[cfg(test)]
mod pricing_regression_95 {
    #[test]
    fn review_longest_pricing_prefix_must_win() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..128 {
            let table = crate::pricing::load_pricing();
            let p = super::lookup_pricing("claude-fable-5-1-20260901", &table).unwrap();
            seen.insert((p.cache_read_cost_per_token * 1e9).round() as i64);
        }
        assert_eq!(
            seen,
            std::collections::BTreeSet::from([250]),
            "Dated Fable 5.1 must always use its exact base-model cache price"
        );
    }
}
