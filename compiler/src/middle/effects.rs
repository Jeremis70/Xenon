use std::collections::BTreeSet;

/// Effects a function may have. `Unknown` is the top value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectSet {
    Known(BTreeSet<String>),
    Unknown,
}

impl Default for EffectSet {
    fn default() -> Self {
        Self::Known(BTreeSet::new())
    }
}

impl EffectSet {
    /// The top effect set, used for declarations whose effects are unknown.
    pub fn unknown() -> Self {
        Self::Unknown
    }
}
