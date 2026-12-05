//! The agent panel's quick switch (0.31.1): the provider the agent uses, the models the panel
//! offers and the state of the active provider's model list.
//!
//! Before 0.31.1 the list came from `ai.active_provider` alone: with no active provider (one
//! removed while another stayed, or settings from an older version) it was empty and the panel
//! said "No models yet. Set up a provider" although a working provider was set up. Now the agent's
//! provider is [`Ai::agent_provider`] (the first one when none is active), the other providers'
//! models follow in their own groups, and a list that is still loading or could not be fetched
//! says so instead of looking empty.

use crate::agent::{ModelChoice, ModelInfo};
use crate::settings::{Ai, AiProvider};
use std::collections::HashMap;

/// The most models offered per provider (the active model is always one of them).
pub const QUICK_MODELS: usize = 50;

/// Where a provider's model list is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModelsState {
    /// Not asked for (AI off, or a key is missing).
    #[default]
    Idle,
    Loading,
    Ready,
    /// The fetch failed: the message for the panel (the provider's text or why it can't be reached).
    Failed(String),
}

/// What the panel's quick switch shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Quick {
    /// The agent's provider (empty when none is set up).
    pub provider: String,
    pub provider_name: String,
    pub models: Vec<ModelChoice>,
    /// The agent's provider's list: "idle", "loading", "ready" or "error".
    pub models_state: &'static str,
    pub models_error: Option<String>,
}

/// A provider's name for the panel: its own, or its kind's.
pub fn display_name(p: &AiProvider) -> String {
    if p.name.trim().is_empty() {
        p.kind.label().to_string()
    } else {
        p.name.clone()
    }
}

/// The quick switch for `ai` with the cached model `lists` and fetch `states` (by provider id).
/// The agent's provider comes first: its active model (when set), then its listed models. The
/// other providers follow in settings order, each with its cached models only.
pub fn build(ai: &Ai, lists: &HashMap<String, Vec<ModelInfo>>, states: &HashMap<String, ModelsState>) -> Quick {
    let Some(active) = ai.agent_provider() else {
        return Quick { models_state: "idle", ..Quick::default() };
    };
    let model = ai.active_model.trim();
    let mut models = Vec::new();
    let mut add = |p: &AiProvider, first: Option<&str>| {
        let name = display_name(p);
        let choice =
            |m: &str| ModelChoice { provider: p.id.clone(), provider_name: name.clone(), model: m.to_string() };
        let mut n = 0;
        if let Some(m) = first.filter(|m| !m.is_empty()) {
            models.push(choice(m));
            n += 1;
        }
        for m in lists.get(&p.id).into_iter().flatten() {
            if n >= QUICK_MODELS {
                break;
            }
            if Some(m.id.as_str()) != first {
                models.push(choice(&m.id));
                n += 1;
            }
        }
    };
    add(active, Some(model));
    for p in ai.providers.iter().filter(|p| p.id != active.id) {
        add(p, None);
    }
    let (models_state, models_error) = match states.get(&active.id) {
        Some(ModelsState::Loading) => ("loading", None),
        Some(ModelsState::Failed(e)) => ("error", Some(e.clone())),
        Some(ModelsState::Ready) => ("ready", None),
        Some(ModelsState::Idle) | None if lists.contains_key(&active.id) => ("ready", None),
        Some(ModelsState::Idle) | None => ("idle", None),
    };
    Quick { provider: active.id.clone(), provider_name: display_name(active), models, models_state, models_error }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ProviderKind;
    use crate::settings::DEFAULT_MAX_OUTPUT_TOKENS;

    fn provider(id: &str, kind: ProviderKind, name: &str) -> AiProvider {
        AiProvider {
            id: id.into(),
            kind,
            name: name.into(),
            base_url: if kind == ProviderKind::Custom { "http://localhost:1234/v1".into() } else { String::new() },
            vision: None,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
        }
    }
    fn info(id: &str) -> ModelInfo {
        ModelInfo { id: id.into(), name: id.into(), vision: None, tools: None, context: None, max_output: None }
    }
    fn names(q: &Quick) -> Vec<String> {
        q.models.iter().map(|m| format!("{}:{}", m.provider, m.model)).collect()
    }
    fn lists(v: &[(&str, &[&str])]) -> HashMap<String, Vec<ModelInfo>> {
        v.iter().map(|(id, ms)| (id.to_string(), ms.iter().map(|m| info(m)).collect())).collect()
    }
    const LOCAL: &str = "0c0bf6e5";
    const ROUTER: &str = "1a2b3c4d";

    #[test]
    fn nothing_set_up() {
        let q = build(&Ai::default(), &HashMap::new(), &HashMap::new());
        assert!(q.provider.is_empty() && q.models.is_empty());
        assert_eq!(q.models_state, "idle");
    }

    /// The 0.31.0 bug: a model, no active provider, one keyless custom provider.
    #[test]
    fn empty_active_provider_uses_the_only_one() {
        let mut ai = Ai::default();
        ai.providers.push(provider(LOCAL, ProviderKind::Custom, "LM Studio"));
        ai.active_model = "local-llama".into();
        let q = build(&ai, &lists(&[(LOCAL, &["local-llama", "local-qwen"])]), &HashMap::new());
        assert_eq!(q.provider, LOCAL);
        assert_eq!(q.provider_name, "LM Studio");
        assert_eq!(names(&q), [format!("{LOCAL}:local-llama"), format!("{LOCAL}:local-qwen")]);
        assert_eq!(q.models_state, "ready");
        assert!(!ai.agent_provider().unwrap().kind.needs_key());
    }

    #[test]
    fn stale_active_provider_falls_back_to_the_first() {
        let mut ai = Ai::default();
        ai.providers.push(provider(LOCAL, ProviderKind::Custom, ""));
        ai.active_provider = "99999999".into();
        let q = build(&ai, &HashMap::new(), &HashMap::new());
        assert_eq!(q.provider, LOCAL);
        assert_eq!(q.provider_name, "Custom (OpenAI-compatible)", "no name: the kind's");
        assert!(q.models.is_empty());
        assert_eq!(q.models_state, "idle");
    }

    #[test]
    fn active_provider_without_a_model_lists_its_models() {
        let mut ai = Ai::default();
        ai.providers.push(provider(LOCAL, ProviderKind::Custom, "Local"));
        ai.active_provider = LOCAL.into();
        let states = HashMap::from([(LOCAL.to_string(), ModelsState::Loading)]);
        let q = build(&ai, &HashMap::new(), &states);
        assert!(q.models.is_empty());
        assert_eq!(q.models_state, "loading", "loading is not 'no models'");
        let states = HashMap::from([(LOCAL.to_string(), ModelsState::Ready)]);
        let q = build(&ai, &lists(&[(LOCAL, &["a", "b"])]), &states);
        assert_eq!(names(&q), [format!("{LOCAL}:a"), format!("{LOCAL}:b")]);
    }

    #[test]
    fn failed_fetch_is_an_error_state() {
        let mut ai = Ai::default();
        ai.providers.push(provider(LOCAL, ProviderKind::Custom, "Local"));
        ai.active_provider = LOCAL.into();
        ai.active_model = "local-llama".into();
        let err = "Could not reach http://localhost:1234/v1 (connection refused)".to_string();
        let states = HashMap::from([(LOCAL.to_string(), ModelsState::Failed(err.clone()))]);
        let q = build(&ai, &HashMap::new(), &states);
        assert_eq!(q.models_state, "error");
        assert_eq!(q.models_error, Some(err));
        assert_eq!(names(&q), [format!("{LOCAL}:local-llama")], "the chosen model stays offered");
    }

    #[test]
    fn other_providers_follow_grouped_and_capped() {
        let mut ai = Ai::default();
        ai.providers.push(provider(ROUTER, ProviderKind::OpenRouter, "OpenRouter"));
        ai.providers.push(provider(LOCAL, ProviderKind::Custom, "Local"));
        ai.active_provider = LOCAL.into();
        ai.active_model = "m3".into();
        let many: Vec<String> = (0..80).map(|i| format!("r{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let q = build(&ai, &lists(&[(LOCAL, &["m1", "m2", "m3"]), (ROUTER, &many)]), &HashMap::new());
        let n = names(&q);
        assert_eq!(n[..3], [format!("{LOCAL}:m3"), format!("{LOCAL}:m1"), format!("{LOCAL}:m2")]);
        assert_eq!(n.len(), 3 + QUICK_MODELS);
        assert!(n[3..].iter().all(|m| m.starts_with(ROUTER)), "the other provider's models come after, together");
        assert_eq!(q.models[3].provider_name, "OpenRouter");
        // The active provider's own list is capped too (its active model included).
        let q = build(&ai, &lists(&[(LOCAL, &many)]), &HashMap::new());
        assert_eq!(q.models.len(), QUICK_MODELS);
        assert_eq!(q.models[0].model, "m3");
    }
}
