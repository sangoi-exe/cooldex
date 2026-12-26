//! Only the admission holding the binding's lock can publish a revision.
//! Concurrent executions send a self-contained, unnumbered catalog.

use std::collections::HashMap;
use std::sync::Arc;

use codex_code_mode_protocol::ExecuteRequest;
use codex_code_mode_protocol::ToolDefinition;
use tokio::sync::Mutex;
use tokio::sync::MutexGuard;

#[derive(Default)]
pub(crate) struct Catalog {
    revision: u64,
    snapshot: Option<Snapshot>,
}

// Merge-safety anchor: share immutable definitions only; revision and admission stay binding-local.
struct Snapshot {
    tools: Vec<Arc<ToolDefinition>>,
    namespace_instructions: HashMap<String, String>,
}

pub(crate) struct CatalogAdmission<'a> {
    cache: MutexGuard<'a, Catalog>,
    replacement: Option<Snapshot>,
}

impl<'a> CatalogAdmission<'a> {
    pub(crate) fn prepare(cache: &'a Mutex<Catalog>, request: &ExecuteRequest) -> Option<Self> {
        if request.enabled_tools.is_empty() {
            return None;
        }
        let mut cache = cache.try_lock().ok()?;
        let replacement = if cache.snapshot.as_ref().is_some_and(|cached| {
            cached.namespace_instructions == request.namespace_instructions
                && cached.tools.len() == request.enabled_tools.len()
                && cached
                    .tools
                    .iter()
                    .map(Arc::as_ref)
                    .eq(&request.enabled_tools)
        }) {
            None
        } else {
            cache.revision = cache.revision.checked_add(1)?;
            // A cancelled replacement may already have reached the host.
            cache.snapshot = None;
            Some(Snapshot {
                tools: ToolDefinition::shared_catalog(&request.enabled_tools),
                namespace_instructions: request.namespace_instructions.clone(),
            })
        };
        Some(Self { cache, replacement })
    }

    pub(crate) fn revision(&self) -> u64 {
        self.cache.revision
    }

    pub(crate) fn reuses_catalog(&self) -> bool {
        self.replacement.is_none()
    }

    pub(crate) fn accepted(mut self) {
        if let Some(snapshot) = self.replacement {
            self.cache.snapshot = Some(snapshot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_code_mode_protocol::CodeModeToolKind;
    use codex_protocol::ToolName;
    use pretty_assertions::assert_eq;

    fn request() -> ExecuteRequest {
        ExecuteRequest {
            tool_call_id: "call".to_string(),
            source: String::new(),
            yield_time_ms: None,
            max_output_tokens: None,
            namespace_instructions: HashMap::new(),
            enabled_tools: vec![ToolDefinition {
                name: "echo".to_string(),
                tool_name: ToolName::namespaced("work", "echo"),
                description: String::new(),
                signature: Some("echo(): string".to_string()),
                kind: CodeModeToolKind::Function,
                input_schema: None,
                input_schema_max_bytes: None,
                output_schema: None,
            }],
        }
    }

    #[test]
    fn bindings_share_definitions_but_admit_ordered_catalogs_independently() {
        let first = Mutex::new(Catalog::default());
        let second = Mutex::new(Catalog::default());
        let mut request = request();
        let mut another = request.enabled_tools[0].clone();
        another.name = "other".to_string();
        another.tool_name = ToolName::namespaced("work", "other");
        request.enabled_tools.push(another);
        CatalogAdmission::prepare(&first, &request)
            .unwrap()
            .accepted();
        let independent = CatalogAdmission::prepare(&second, &request).unwrap();
        assert!(!independent.reuses_catalog());
        independent.accepted();
        {
            let first = first.try_lock().unwrap();
            let second = second.try_lock().unwrap();
            assert!(Arc::ptr_eq(
                &first.snapshot.as_ref().unwrap().tools[0],
                &second.snapshot.as_ref().unwrap().tools[0],
            ));
        }
        request.enabled_tools.reverse();
        assert!(
            !CatalogAdmission::prepare(&first, &request)
                .unwrap()
                .reuses_catalog()
        );
        request.enabled_tools.reverse();
        assert!(
            CatalogAdmission::prepare(&second, &request)
                .unwrap()
                .reuses_catalog()
        );
    }

    #[test]
    fn references_require_an_acknowledged_matching_admission() {
        let cache = Mutex::new(Catalog::default());
        let mut request = request();
        let initial = CatalogAdmission::prepare(&cache, &request).unwrap();
        assert!(!initial.reuses_catalog());
        assert!(CatalogAdmission::prepare(&cache, &request).is_none());
        let revision = initial.revision();
        initial.accepted();
        let hit = CatalogAdmission::prepare(&cache, &request).unwrap();
        assert!(hit.reuses_catalog());
        assert_eq!(hit.revision(), revision);
        hit.accepted();

        request
            .namespace_instructions
            .insert("work".into(), "Read only".into());
        let cancelled = CatalogAdmission::prepare(&cache, &request).unwrap();
        assert!(!cancelled.reuses_catalog());
        let abandoned_revision = cancelled.revision();
        drop(cancelled);
        request.namespace_instructions.clear();
        let retry = CatalogAdmission::prepare(&cache, &request).unwrap();
        assert!(!retry.reuses_catalog());
        assert!(retry.revision() > abandoned_revision);
        retry.accepted();
        request.enabled_tools[0].signature = Some("echo(): number".to_string());
        assert!(
            !CatalogAdmission::prepare(&cache, &request)
                .unwrap()
                .reuses_catalog()
        );
    }
}
