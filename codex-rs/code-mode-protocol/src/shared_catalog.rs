//! Only equal immutable entries share storage. The catalog order, revision and
//! permission to invoke a tool belong to the session that admitted the catalog.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::hash::RandomState;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::Weak;

use codex_protocol::ToolName;

use crate::EnabledToolMetadata;
use crate::ToolDefinition;

type ToolIndex<T> = LazyLock<Mutex<HashMap<u64, Vec<Weak<T>>>>>;

impl ToolDefinition {
    /// Share matching definitions while preserving the client's catalog order.
    pub fn shared_catalog(tools: &[Self]) -> Vec<Arc<Self>> {
        static INDEX: ToolIndex<ToolDefinition> = LazyLock::new(Mutex::default);
        share(&INDEX, tools.iter().map(Cow::Borrowed), |tool| {
            &tool.tool_name
        })
    }
}

impl EnabledToolMetadata {
    /// Share matching metadata without changing the cell's callback indices.
    pub fn shared_catalog(tools: Vec<Self>) -> Vec<Arc<Self>> {
        static INDEX: ToolIndex<EnabledToolMetadata> = LazyLock::new(Mutex::default);
        share(&INDEX, tools.into_iter().map(Cow::Owned), |tool| {
            &tool.tool_name
        })
    }
}

fn share<'a, T: 'a + Clone + PartialEq>(
    index: &ToolIndex<T>,
    tools: impl Iterator<Item = Cow<'a, T>>,
    name: impl Fn(&T) -> &ToolName,
) -> Vec<Arc<T>> {
    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    let mut index = index.lock().unwrap_or_else(PoisonError::into_inner);
    tools
        .map(|tool| {
            // Names select a bucket, never a version. Full equality includes
            // the signature, schemas and description even across name collisions.
            let hash = HASHER.hash_one(name(&tool));
            if index.len() == index.capacity() && !index.contains_key(&hash) {
                index.retain(|_, versions| versions.iter().any(|tool| tool.strong_count() > 0));
            }
            let versions = index.entry(hash).or_default();
            if let Some(existing) = versions
                .iter()
                .filter_map(Weak::upgrade)
                .find(|existing| existing.as_ref() == tool.as_ref())
            {
                return existing;
            }
            versions.retain(|tool| tool.strong_count() > 0);
            let shared = Arc::new(tool.into_owned());
            versions.push(Arc::downgrade(&shared));
            shared
        })
        .collect()
}
