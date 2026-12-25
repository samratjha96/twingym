use rand::Rng;
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChaosConfig {
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub rate_limit_prob: f64,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default)]
    pub fail_after_commit: HashMap<String, f64>,
    #[serde(default)]
    pub fail_after_commit_once: HashMap<String, u32>,
    #[serde(default)]
    pub webhook_delay_secs: u64,
    #[serde(default)]
    pub duplicate_webhooks: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChaosState {
    pub config: ChaosConfig,
    pub draws: u64,
    pub remaining_once: HashMap<String, u32>,
}

impl Default for ChaosState {
    fn default() -> Self {
        Self::new(ChaosConfig::default())
    }
}

impl ChaosState {
    pub fn new(config: ChaosConfig) -> Self {
        let remaining_once = config.fail_after_commit_once.clone();
        Self {
            config,
            draws: 0,
            remaining_once,
        }
    }

    fn next_f64(&mut self) -> f64 {
        let mut rng = ChaCha8Rng::seed_from_u64(self.config.seed);
        rng.set_word_pos(self.draws as u128 * 2);
        self.draws += 1;
        rng.r#gen::<f64>()
    }

    pub fn should_rate_limit(&mut self) -> bool {
        if self.config.rate_limit_prob <= 0.0 {
            return false;
        }
        self.next_f64() < self.config.rate_limit_prob
    }

    pub fn should_fail_after_commit(&mut self, operation: &str) -> bool {
        if let Some(rem) = self.remaining_once.get_mut(operation) {
            if *rem > 0 {
                *rem -= 1;
                return true;
            }
        }
        if let Some(&prob) = self.config.fail_after_commit.get(operation) {
            if prob > 0.0 {
                return self.next_f64() < prob;
            }
        }
        false
    }
}
