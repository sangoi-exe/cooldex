use crate::context_manager::estimate_item_token_count;
use crate::utils::json::serialized_json_bytes;
pub use codex_api::ResponseEvent;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::DEFAULT_IMAGE_DETAIL;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_tools::ToolSpec;
use codex_tools::create_tools_json_for_responses_lite;
use codex_tools::create_tools_raw_json_for_responses_api;
use codex_utils_output_truncation::approx_tokens_from_byte_count;
use futures::Stream;
use serde_json::Value;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::OnceLock;
use std::task::Context;
use std::task::Poll;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// API request payload for a single model turn
#[derive(Debug, Clone)]
pub struct Prompt {
    /// Conversation context input items.
    pub input: Vec<ResponseItem>,

    /// Tool definitions to inject into this request, empty when supplied by history.
    pub(crate) tools: Arc<[ToolSpec]>,

    /// Whether parallel tool calls are permitted for this prompt.
    pub(crate) parallel_tool_calls: bool,

    pub base_instructions: BaseInstructions,

    /// Optional the output schema for the model's response.
    pub output_schema: Option<Value>,

    /// Whether the Responses API should strictly validate `output_schema`.
    pub output_schema_strict: bool,

    /// Merge-safety anchor: an optional output-token ceiling must propagate identically to both
    /// Responses transports when a caller supplies one.
    pub(crate) max_output_tokens: Option<u32>,

    pub(crate) cyber_access_program: Option<codex_protocol::turn_input::CyberAccessProgram>,

    /// Merge-safety anchor: local evidence of dispatch for recorded media, never part of the wire request.
    pub(crate) request_dispatched: Option<Arc<OnceLock<()>>>,
}

impl Default for Prompt {
    fn default() -> Self {
        Self {
            input: Vec::new(),
            tools: Arc::default(),
            parallel_tool_calls: false,
            base_instructions: BaseInstructions::default(),
            output_schema: None,
            output_schema_strict: true,
            max_output_tokens: None,
            cyber_access_program: None,
            request_dispatched: None,
        }
    }
}

impl Prompt {
    // Merge-safety anchor: price only the final request catalog. Incremental declarations
    // are already counted in input, and Lite groups functions into a namespace.
    pub(crate) fn estimated_token_count(&self, use_responses_lite: bool) -> Result<i64> {
        let catalog_bytes = if self.tools.is_empty() {
            0
        } else if use_responses_lite {
            serialized_json_bytes(&create_tools_json_for_responses_lite(&self.tools)?)?
        } else {
            create_tools_raw_json_for_responses_api(&self.tools)?
                .get()
                .len()
        };
        let prefix = approx_tokens_from_byte_count(self.base_instructions.text.len())
            .saturating_add(approx_tokens_from_byte_count(catalog_bytes));
        Ok(self.input.iter().map(estimate_item_token_count).fold(
            i64::try_from(prefix).unwrap_or(i64::MAX),
            i64::saturating_add,
        ))
    }

    pub(crate) fn get_formatted_input_for_request(
        &self,
        model_info: &ModelInfo,
    ) -> Vec<ResponseItem> {
        let mut input = self.input.clone();
        normalize_image_details(&mut input, model_info);
        input
    }
}

fn normalize_image_details(items: &mut [ResponseItem], model_info: &ModelInfo) {
    for item in items {
        match item {
            ResponseItem::Message { content, .. } => {
                for content_item in content {
                    if let ContentItem::InputImage { detail, .. } = content_item {
                        normalize_image_detail(detail, model_info);
                    }
                }
            }
            ResponseItem::FunctionCallOutput { output, .. }
            | ResponseItem::CustomToolCallOutput { output, .. } => {
                if let Some(content) = output.content_items_mut() {
                    for content_item in content {
                        if let FunctionCallOutputContentItem::InputImage { detail, .. } =
                            content_item
                        {
                            normalize_image_detail(detail, model_info);
                        }
                    }
                }
            }
            ResponseItem::AdditionalTools { .. }
            | ResponseItem::Reasoning { .. }
            | ResponseItem::AgentMessage { .. }
            | ResponseItem::LocalShellCall { .. }
            | ResponseItem::FunctionCall { .. }
            | ResponseItem::ToolSearchCall { .. }
            | ResponseItem::CustomToolCall { .. }
            | ResponseItem::ToolSearchOutput { .. }
            | ResponseItem::WebSearchCall { .. }
            | ResponseItem::ImageGenerationCall { .. }
            | ResponseItem::Compaction { .. }
            | ResponseItem::ConfigurationUpdate { .. }
            | ResponseItem::CompactionTrigger { .. }
            | ResponseItem::ContextCompaction { .. }
            | ResponseItem::Other => {}
        }
    }
}

fn normalize_image_detail(detail: &mut Option<ImageDetail>, model_info: &ModelInfo) {
    if model_info.use_responses_lite {
        *detail = None;
    } else if *detail == Some(ImageDetail::Original) && !model_info.supports_image_detail_original {
        *detail = Some(DEFAULT_IMAGE_DETAIL);
    }
}

pub(crate) enum MappedResponseEvent {
    Event(Result<ResponseEvent>),
    WebsocketClosed(CodexErr),
}

pub struct ResponseStream {
    pub(crate) rx_event: mpsc::Receiver<MappedResponseEvent>,
    pub(crate) interrupt: Option<oneshot::Sender<codex_api::ResponseInterrupt>>,
    /// Signals the mapper task that the consumer stopped polling before the
    /// provider stream reached its own terminal event.
    pub(crate) consumer_dropped: CancellationToken,
}

impl ResponseStream {
    pub(crate) async fn next_for_sampling(&mut self) -> Option<MappedResponseEvent> {
        self.rx_event.recv().await
    }
}

impl Stream for ResponseStream {
    type Item = Result<ResponseEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx_event.poll_recv(cx) {
            Poll::Ready(Some(MappedResponseEvent::Event(event))) => Poll::Ready(Some(event)),
            Poll::Ready(Some(MappedResponseEvent::WebsocketClosed(error))) => {
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for ResponseStream {
    fn drop(&mut self) {
        self.consumer_dropped.cancel();
    }
}

#[cfg(test)]
#[path = "client_common_tests.rs"]
mod tests;
