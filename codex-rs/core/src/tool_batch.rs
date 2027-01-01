use core::arch::asm;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Range;

use codex_history::ResponseItemEnvelope;
use codex_protocol::ResponseItemId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::models::ResponseItem;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum PairKind {
    Function,
    Custom,
    ToolSearch,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ToolIdentity<'a> {
    kind: PairKind,
    call_id: &'a str,
}

pub(crate) enum ToolItemKind {
    Call,
    Output,
    UnsupportedCall,
    UnsupportedOutput,
    NonTool,
}

pub(crate) struct CompleteToolBatch {
    pub(crate) range: Range<usize>,
}

pub(crate) struct IncompleteToolBatch {
    pub(crate) reason: &'static str,
}

pub(crate) enum ToolBatchMatch {
    Complete(CompleteToolBatch),
    Incomplete(IncompleteToolBatch),
}

// Merge-safety anchor: a provider can reuse call IDs. Native exec results carry the
// specific recorded call; unannotated inputs depend on the preceding call of their kind.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CallKey<'a> {
    Provider(ToolIdentity<'a>),
    Exec(&'a str, &'a ResponseItemId),
}

fn call_keys(item: &ResponseItem) -> impl Iterator<Item = CallKey<'_>> {
    let provider = match classified_identity(item) {
        ClassifiedToolItem::Call(id) => Some(CallKey::Provider(id)),
        _ => None,
    };
    let exec = provider.and_then(|_| native_call_key(item));
    provider.into_iter().chain(exec)
}

fn native_call_key(item: &ResponseItem) -> Option<CallKey<'_>> {
    let call_id = crate::tools::code_mode::exec_call_id(item)?;
    let id = item.id()?;
    (!id.is_empty()).then_some(CallKey::Exec(call_id, id))
}

fn output_key(envelope: &ResponseItemEnvelope) -> Option<CallKey<'_>> {
    let ClassifiedToolItem::Output(id) = classified_identity(&envelope.item) else {
        return None;
    };
    Some(output_source(envelope, id))
}

fn output_source<'a>(envelope: &'a ResponseItemEnvelope, id: ToolIdentity<'a>) -> CallKey<'a> {
    if id.kind == PairKind::Custom
        && let Some(source) = envelope
            .metadata
            .as_ref()
            .and_then(|m| m.exec_source_item_id.as_ref())
    {
        return CallKey::Exec(id.call_id, source);
    }
    CallKey::Provider(id)
}

/// The first retained output of a missing call brings that call back exactly once.
pub(crate) fn missing_suffix_calls(
    prefix: &[ResponseItemEnvelope],
    suffix: &[ResponseItemEnvelope],
    retained: &[ResponseItemEnvelope],
) -> HashMap<usize, usize> {
    let mut calls = HashMap::new();
    let mut missing = HashMap::new();
    if !suffix.iter().any(|entry| output_key(entry).is_some()) {
        return missing;
    }
    for (index, entry) in prefix.iter().enumerate() {
        calls.extend(call_keys(entry).map(|key| (key, index)));
    }
    for entry in retained {
        for key in call_keys(entry) {
            calls.remove(&key);
        }
    }
    for (index, entry) in suffix.iter().enumerate() {
        for key in call_keys(entry) {
            calls.remove(&key);
        }
        if let Some(key) = output_key(entry)
            && let Some(&source) = calls.get(&key)
        {
            missing.insert(index, source);
            for key in call_keys(&prefix[source]) {
                if calls.get(&key) == Some(&source) {
                    calls.remove(&key);
                }
            }
        }
    }
    missing
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct PendingExecOrigin {
    pub(crate) call_id: String,
    pub(crate) source: Option<ResponseItemId>,
}

impl PendingExecOrigin {
    fn key(&self) -> CallKey<'_> {
        match &self.source {
            Some(source) => CallKey::Exec(&self.call_id, source),
            None => CallKey::Provider(ToolIdentity {
                kind: PairKind::Custom,
                call_id: &self.call_id,
            }),
        }
    }
}

pub(crate) fn pending_exec_origins<'a>(
    items: impl Iterator<Item = &'a ResponseItemEnvelope>,
) -> Vec<PendingExecOrigin> {
    let mut pending_calls = HashSet::new();
    let mut needed = Vec::new();
    for entry in items {
        // A raw custom pair can be self-contained in any namespace. Only a native
        // call contributes the additional exact key for a sourced notification.
        if matches!(entry.item, ResponseItem::CustomToolCall { .. }) {
            pending_calls.extend(call_keys(entry));
        }
        if let ResponseItem::CustomToolCallOutput {
            call_id,
            name: Some(name),
            ..
        } = &entry.item
            && name == crate::tools::code_mode::PUBLIC_TOOL_NAME
        {
            let origin = PendingExecOrigin {
                call_id: call_id.clone(),
                source: crate::tools::code_mode::notification_origin(entry)
                    .and_then(ResponseItem::id)
                    .cloned(),
            };
            if !pending_calls.contains(&origin.key()) {
                needed.push(origin);
            }
        }
    }
    needed
}

// A checkpoint can be resumed before a pending notification drains. Copy its
// already-closed source pair in history order, never a bare executing call.
pub(crate) fn pending_exec_pairs(
    retained: &[ResponseItemEnvelope],
    history: &[ResponseItemEnvelope],
    needed: Vec<PendingExecOrigin>,
) -> CodexResult<Vec<ResponseItemEnvelope>> {
    if needed.is_empty() {
        return Ok(Vec::new());
    }
    let mut calls = HashMap::new();
    for (index, entry) in history.iter().enumerate() {
        if crate::tools::code_mode::exec_call_id(&entry.item).is_some() {
            calls.extend(call_keys(entry).map(|key| (key, index)));
        }
    }
    let outputs: HashMap<_, _> = first_result_pairs(history).into_iter().collect();
    let present: HashSet<_> = retained
        .iter()
        .filter(|entry| crate::tools::code_mode::exec_call_id(&entry.item).is_some())
        .flat_map(|entry| call_keys(entry))
        .collect();
    let mut indices = BTreeSet::new();
    for origin in needed {
        let key = origin.key();
        if present.contains(&key) {
            continue;
        }
        match calls.get(&key) {
            Some(call) if outputs.contains_key(call) => indices.extend([*call, outputs[call]]),
            // A late notification can restore an absent origin when recorded. It
            // cannot close an incomplete call in the checkpoint being built now.
            None if origin.source.is_some() => continue,
            _ => {
                return Err(CodexErr::Fatal(
                    "queued exec notification has no complete source pair".into(),
                ));
            }
        }
    }
    Ok(indices
        .into_iter()
        .map(|index| history[index].clone())
        .collect())
}

#[derive(Default)]
struct CallOccurrences {
    open: BTreeSet<usize>,
    latest: usize,
}

#[derive(Clone, Copy)]
enum Dependencies {
    Stored,
    FirstResult,
}

enum Ownership {
    First(usize),
    Repeat(usize),
}

impl CallOccurrences {
    fn owner(
        &self,
        id: ToolIdentity<'_>,
        source: Option<&ResponseItemId>,
        exact: Option<usize>,
        dependencies: Dependencies,
    ) -> Option<Ownership> {
        let oldest = self.open.first().copied();
        let exact_open = exact.is_some_and(|index| self.open.contains(&index));

        // SAFETY: register-only comparisons branch to typed exits without touching memory.
        unsafe {
            asm!(
                "cmp {mode}, {first_result}",
                "jne 2f",
                "test {length}, {length}",
                "jz {absent}",
                "2:",
                "cmp {kind}, {custom}",
                "jne 3f",
                "test {tagged}, {tagged}",
                "jz 3f",
                "test {found}, {found}",
                "jz {absent}",
                "test {open}, {open}",
                "jnz {first_exact}",
                "cmp {mode}, {first_result}",
                "je {absent}",
                "jmp {repeat_exact}",
                "3:",
                "test {pending}, {pending}",
                "jnz {first_provider}",
                "cmp {kind}, {custom}",
                "jne {absent}",
                "cmp {mode}, {first_result}",
                "je {absent}",
                "jmp {repeat_provider}",
                mode = in(reg_byte) dependencies as u8,
                first_result = const Dependencies::FirstResult as u8,
                length = in(reg) id.call_id.len(),
                kind = in(reg_byte) id.kind as u8,
                custom = const PairKind::Custom as u8,
                tagged = in(reg_byte) u8::from(source.is_some()),
                found = in(reg_byte) u8::from(exact.is_some()),
                open = in(reg_byte) u8::from(exact_open),
                pending = in(reg_byte) u8::from(oldest.is_some()),
                absent = label { return None; },
                first_exact = label { return exact.map(Ownership::First); },
                repeat_exact = label { return exact.map(Ownership::Repeat); },
                first_provider = label { return oldest.map(Ownership::First); },
                repeat_provider = label { return Some(Ownership::Repeat(self.latest)); },
                options(nomem, nostack, noreturn),
            )
        }
    }
}

// Merge-safety anchor: a tagged notification still belongs to its closed yield.
// Only first results close intervals, but a private retry removes every owned output.
fn result_occurrences(
    items: &[ResponseItemEnvelope],
    dependencies: Dependencies,
) -> impl Iterator<Item = (usize, usize)> {
    let mut calls: HashMap<ToolIdentity<'_>, CallOccurrences> = HashMap::new();
    let mut native = HashMap::new();
    items
        .iter()
        .enumerate()
        .filter_map(move |(index, entry)| match stored_identity(&entry.item) {
            ClassifiedToolItem::Call(id) => {
                let occurrences = calls.entry(id).or_default();
                occurrences.open.insert(index);
                occurrences.latest = index;
                if let Some(key) = native_call_key(&entry.item) {
                    native.insert(key, index);
                }
                None
            }
            ClassifiedToolItem::Output(id) => {
                let occurrences = calls.get_mut(&id)?;
                let source = entry
                    .metadata
                    .as_ref()
                    .and_then(|m| m.exec_source_item_id.as_ref());
                let exact = source
                    .and_then(|source| native.get(&CallKey::Exec(id.call_id, source)))
                    .copied();
                let call = match occurrences.owner(id, source, exact, dependencies)? {
                    Ownership::First(call) => {
                        occurrences.open.remove(&call);
                        call
                    }
                    Ownership::Repeat(call) => call,
                };
                Some((call, index))
            }
            _ => None,
        })
}

/// Identify original dependents before removal can rematch an output to another call.
pub(crate) fn orphaned_results(
    items: &[ResponseItemEnvelope],
    removed: impl Fn(usize) -> bool,
) -> impl Iterator<Item = usize> {
    result_occurrences(items, Dependencies::Stored).filter_map(move |(call, output)| {
        // SAFETY: only the two removal observations are read, with no memory accesses.
        unsafe {
            asm!(
                "test {call}, {call}",
                "jz {skip}",
                "test {output}, {output}",
                "jnz {skip}",
                "jmp {orphan}",
                call = in(reg_byte) u8::from(removed(call)),
                output = in(reg_byte) u8::from(removed(output)),
                skip = label { return None; },
                orphan = label { return Some(output); },
                options(nomem, nostack, noreturn),
            )
        }
    })
}

fn first_result_pairs(items: &[ResponseItemEnvelope]) -> Vec<(usize, usize)> {
    result_occurrences(items, Dependencies::FirstResult).collect()
}

pub(crate) fn remove_front_custom_call(items: &mut Vec<ResponseItemEnvelope>) {
    let outputs: Vec<_> = orphaned_results(items, |index| index == 0).collect();
    let mut removed = std::iter::once(0).chain(outputs).peekable();
    let mut index = 0;
    items.retain(|_| {
        let keep = removed.next_if_eq(&index).is_none();
        index += 1;
        keep
    });
}

/// A hook can intervene between parallel calls and the first live answer.
/// Expand the cut across every overlapping first-result interval in reverse end order.
pub(crate) fn dependency_safe_cut(items: &[ResponseItemEnvelope], mut cut: usize) -> usize {
    for (start, end) in first_result_pairs(items).into_iter().rev() {
        // SAFETY: unsigned comparisons use only indices; only cut can be overwritten.
        unsafe {
            asm!(
                "cmp {end}, {cut}",
                "jb 2f",
                "cmp {start}, {cut}",
                "cmovb {cut}, {start}",
                "2:",
                start = in(reg) start,
                end = in(reg) end,
                cut = inout(reg) cut,
                options(nomem, nostack, pure),
            );
        }
    }
    cut
}

pub(crate) fn complete_trailing_tool_batch(
    items: &[ResponseItem],
) -> Result<CompleteToolBatch, &'static str> {
    if !matches!(
        items.last().map(classified_identity),
        Some(ClassifiedToolItem::Output(_))
    ) {
        return Err("no_trailing_tool_outputs");
    }

    let mut call_start = None;
    for index in (0..items.len()).rev() {
        match classified_identity(&items[index]) {
            ClassifiedToolItem::Call(_) | ClassifiedToolItem::UnsupportedCall => {
                call_start = Some(index);
            }
            ClassifiedToolItem::Output(_) | ClassifiedToolItem::UnsupportedOutput
                if call_start.is_some() =>
            {
                break;
            }
            ClassifiedToolItem::Output(_)
            | ClassifiedToolItem::UnsupportedOutput
            | ClassifiedToolItem::NonTool => {}
        }
    }
    let Some(call_start) = call_start else {
        return Err("no_matching_tool_calls");
    };

    match tool_batch_at(items, call_start)? {
        Some(ToolBatchMatch::Complete(batch)) if batch.range.end == items.len() => Ok(batch),
        Some(ToolBatchMatch::Complete(_)) => Err("non_trailing_tool_batch"),
        Some(ToolBatchMatch::Incomplete(batch)) => Err(batch.reason),
        None => Err("no_matching_tool_calls"),
    }
}

pub(crate) fn tool_batch_at(
    items: &[ResponseItem],
    start: usize,
) -> Result<Option<ToolBatchMatch>, &'static str> {
    let Some(start_item) = items.get(start).map(classified_identity) else {
        return Ok(None);
    };
    if !matches!(
        start_item,
        ClassifiedToolItem::Call(_) | ClassifiedToolItem::UnsupportedCall
    ) {
        return Ok(None);
    }

    let mut call_identities = HashSet::new();
    let mut call_ids = HashSet::new();
    let mut output_identities = HashSet::new();
    let mut output_call_ids = HashSet::new();
    let mut incomplete_reason = None;
    let mut saw_output = false;
    let mut end = start;
    while end < items.len() {
        match classified_identity(&items[end]) {
            ClassifiedToolItem::Call(identity) => {
                if saw_output {
                    return Err("tool_call_follows_output");
                }
                if !call_ids.insert(identity.call_id) {
                    return Err("duplicate_call_id");
                }
                if !call_identities.insert(identity) {
                    return Err("duplicate_call_identity");
                }
                end += 1;
            }
            ClassifiedToolItem::UnsupportedCall => {
                if saw_output {
                    return Err("tool_call_follows_output");
                }
                incomplete_reason.get_or_insert("unsupported_call_item");
                end += 1;
            }
            ClassifiedToolItem::Output(identity) => {
                saw_output = true;
                if !output_call_ids.insert(identity.call_id) {
                    return Err("duplicate_output_call_id");
                }
                if !output_identities.insert(identity) {
                    return Err("duplicate_output_identity");
                }
                if !output_identities.is_subset(&call_identities) {
                    return Err("output_without_matching_call");
                }
                end += 1;
                if incomplete_reason.is_none() && output_identities == call_identities {
                    return Ok(Some(ToolBatchMatch::Complete(CompleteToolBatch {
                        range: start..end,
                    })));
                }
            }
            ClassifiedToolItem::UnsupportedOutput => {
                return Err("unsupported_output_item");
            }
            ClassifiedToolItem::NonTool => end += 1,
        }
    }

    if !saw_output {
        return Ok(Some(ToolBatchMatch::Incomplete(IncompleteToolBatch {
            reason: "no_matching_tool_outputs",
        })));
    }
    if let Some(reason) = incomplete_reason {
        return Ok(Some(ToolBatchMatch::Incomplete(IncompleteToolBatch {
            reason,
        })));
    }
    Ok(Some(ToolBatchMatch::Incomplete(IncompleteToolBatch {
        reason: "incomplete_or_asymmetric_tool_batch",
    })))
}

pub(crate) fn classify_tool_item(item: &ResponseItem) -> ToolItemKind {
    match classified_identity(item) {
        ClassifiedToolItem::Call(_) => ToolItemKind::Call,
        ClassifiedToolItem::Output(_) => ToolItemKind::Output,
        ClassifiedToolItem::UnsupportedCall => ToolItemKind::UnsupportedCall,
        ClassifiedToolItem::UnsupportedOutput => ToolItemKind::UnsupportedOutput,
        ClassifiedToolItem::NonTool => ToolItemKind::NonTool,
    }
}

enum ClassifiedToolItem<'a> {
    Call(ToolIdentity<'a>),
    Output(ToolIdentity<'a>),
    UnsupportedCall,
    UnsupportedOutput,
    NonTool,
}

fn classified_identity(item: &ResponseItem) -> ClassifiedToolItem<'_> {
    match stored_identity(item) {
        ClassifiedToolItem::Call(id) if id.call_id.is_empty() => {
            ClassifiedToolItem::UnsupportedCall
        }
        ClassifiedToolItem::Output(id) if id.call_id.is_empty() => {
            ClassifiedToolItem::UnsupportedOutput
        }
        other => other,
    }
}

// Merge-safety anchor: normalization pairs every present ID, even an empty one.
// Stored dependencies are not proof that a call is a valid recovery landmark.
fn stored_identity(item: &ResponseItem) -> ClassifiedToolItem<'_> {
    match item {
        ResponseItem::FunctionCall { call_id, .. }
        | ResponseItem::LocalShellCall {
            call_id: Some(call_id),
            ..
        } => ClassifiedToolItem::Call(ToolIdentity {
            kind: PairKind::Function,
            call_id,
        }),
        ResponseItem::LocalShellCall { call_id: None, .. } => ClassifiedToolItem::UnsupportedCall,
        ResponseItem::CustomToolCall { call_id, .. } => ClassifiedToolItem::Call(ToolIdentity {
            kind: PairKind::Custom,
            call_id,
        }),
        ResponseItem::ToolSearchCall {
            execution: server_execution,
            ..
        } if server_execution == "server" => ClassifiedToolItem::NonTool,
        ResponseItem::ToolSearchCall {
            call_id: Some(call_id),
            ..
        } => ClassifiedToolItem::Call(ToolIdentity {
            kind: PairKind::ToolSearch,
            call_id,
        }),
        ResponseItem::ToolSearchCall { call_id: None, .. } => ClassifiedToolItem::UnsupportedCall,
        ResponseItem::FunctionCallOutput {
            call_id: Some(call_id),
            ..
        } => ClassifiedToolItem::Output(ToolIdentity {
            kind: PairKind::Function,
            call_id,
        }),
        ResponseItem::FunctionCallOutput {
            call_id: None,
            name: Some(name),
            ..
        } if !name.trim().is_empty() => ClassifiedToolItem::NonTool,
        ResponseItem::FunctionCallOutput { call_id: None, .. } => {
            ClassifiedToolItem::UnsupportedOutput
        }
        ResponseItem::CustomToolCallOutput { call_id, .. } => {
            ClassifiedToolItem::Output(ToolIdentity {
                kind: PairKind::Custom,
                call_id,
            })
        }
        ResponseItem::ToolSearchOutput {
            execution: server_execution,
            ..
        } if server_execution == "server" => ClassifiedToolItem::NonTool,
        ResponseItem::ToolSearchOutput {
            call_id: Some(call_id),
            ..
        } => ClassifiedToolItem::Output(ToolIdentity {
            kind: PairKind::ToolSearch,
            call_id,
        }),
        ResponseItem::ToolSearchOutput { call_id: None, .. } => {
            ClassifiedToolItem::UnsupportedOutput
        }
        // Merge-safety anchor: configuration controls remain singleton non-tool boundaries.
        ResponseItem::AdditionalTools { .. }
        | ResponseItem::ConfigurationUpdate { .. }
        | ResponseItem::Message { .. }
        | ResponseItem::AgentMessage { .. }
        | ResponseItem::Reasoning { .. }
        | ResponseItem::WebSearchCall { .. }
        | ResponseItem::ImageGenerationCall { .. }
        | ResponseItem::Compaction { .. }
        | ResponseItem::CompactionTrigger { .. }
        | ResponseItem::ContextCompaction { .. }
        | ResponseItem::Other => ClassifiedToolItem::NonTool,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn exec(id: &str, provider: &str) -> ResponseItemEnvelope {
        ResponseItemEnvelope::new(serde_json::from_value(json!({
            "type": "custom_tool_call", "id": id, "call_id": provider, "name": "exec", "input": id
        })).unwrap())
    }

    fn result(provider: &str, source: Option<&ResponseItemEnvelope>) -> ResponseItemEnvelope {
        let mut entry = ResponseItemEnvelope::new(serde_json::from_value(json!({
            "type": "custom_tool_call_output", "call_id": provider, "name": "exec", "output": "done"
        })).unwrap());
        if let Some(call) = source {
            entry.metadata.get_or_insert_default().exec_source_item_id = call.item.id().cloned();
        }
        entry
    }

    #[test]
    fn empty_function_id_is_not_a_recovery_batch() {
        let items = [
            serde_json::from_value(json!({
                "type": "function_call", "call_id": "", "name": "request_user_input", "arguments": "{}"
            })).unwrap(),
            serde_json::from_value(json!({
                "type": "function_call_output", "call_id": "", "output": "answer"
            })).unwrap(),
        ];
        assert!(matches!(
            complete_trailing_tool_batch(&items),
            Err("no_trailing_tool_outputs")
        ));
        assert_eq!(
            dependency_safe_cut(&items.map(ResponseItemEnvelope::new), 1),
            1
        );
    }

    #[test]
    fn stored_exec_dependency_uses_its_source_even_with_an_empty_provider_id() {
        let first = exec("first", "");
        let second = exec("second", "");
        let items = [first, second.clone(), result("", Some(&second))];
        assert_eq!(
            orphaned_results(&items, |index| index == 1).collect::<Vec<_>>(),
            [2]
        );
        assert!(first_result_pairs(&items).is_empty());
        assert!(call_keys(&items[1]).next().is_none());
    }

    #[test]
    fn overlapping_exec_occurrences_close_transitively_across_a_human_answer() {
        let a = exec("a", "x");
        let b = exec("b", "x");
        let question = ResponseItemEnvelope::new(serde_json::from_value(json!({
            "type": "function_call", "call_id": "h", "name": "request_user_input", "arguments": "{}"
        })).unwrap());
        let answer = ResponseItemEnvelope::new(
            serde_json::from_value(json!({
                "type": "function_call_output", "call_id": "h", "output": "my answer"
            }))
            .unwrap(),
        );
        let items = [
            a.clone(),
            question,
            b.clone(),
            result("x", Some(&a)),
            answer,
            result("x", Some(&b)),
        ];
        assert_eq!(dependency_safe_cut(&items, 4), 0);
        assert_eq!(dependency_safe_cut(&items, 5), 0);
        assert_eq!(dependency_safe_cut(&items, 6), 6);
        let mut reversed = items;
        reversed.swap(3, 5);
        assert_eq!(first_result_pairs(&reversed), [(2, 3), (1, 4), (0, 5)]);
    }

    #[test]
    fn late_notification_does_not_close_another_open_occurrence() {
        let a = exec("a", "x");
        let b = exec("b", "x");
        let items = [
            a.clone(),
            result("x", Some(&a)),
            b.clone(),
            result("x", Some(&a)),
            result("x", Some(&b)),
        ];
        assert_eq!(dependency_safe_cut(&items, 4), 2);
        assert_eq!(dependency_safe_cut(&items, 3), 2);
        assert_eq!(dependency_safe_cut(&items, 2), 2);
    }

    #[test]
    fn unknown_exec_source_cannot_consume_an_open_provider_call() {
        let missing = exec("missing", "x");
        let items = [
            exec("present", "x"),
            result("x", Some(&missing)),
            result("x", None),
        ];
        assert_eq!(first_result_pairs(&items), [(0, 2)]);
        assert_eq!(
            orphaned_results(&items, |index| index == 0).collect::<Vec<_>>(),
            [2]
        );
    }

    #[test]
    fn untagged_results_consume_open_calls_in_exact_provider_order() {
        let a = exec("a", "x");
        let b = exec("b", "x");
        let items = [
            a,
            exec("padded", "x "),
            b.clone(),
            result("x", None),
            result("x ", None),
            result("x", Some(&b)),
        ];
        assert_eq!(first_result_pairs(&items), [(0, 3), (1, 4), (2, 5)]);
    }
}
