use codex_code_mode::ImageDetail as CodeModeImageDetail;
use codex_protocol::models::DEFAULT_IMAGE_DETAIL;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageDetail;
use codex_protocol::models::ImageReference;

trait IntoProtocol<T> {
    fn into_protocol(self) -> T;
}

pub(super) fn into_function_call_output_content_items(
    items: Vec<codex_code_mode::FunctionCallOutputContentItem>,
) -> Vec<FunctionCallOutputContentItem> {
    into_protocol_content_items(items, Some(DEFAULT_IMAGE_DETAIL))
}

// Merge-safety anchor: trace round-trips preserve optional image detail; model output still supplies its default.
pub(super) fn into_trace_content_items(
    items: Vec<codex_code_mode::FunctionCallOutputContentItem>,
) -> Vec<FunctionCallOutputContentItem> {
    into_protocol_content_items(items, None)
}

fn into_protocol_content_items(
    items: Vec<codex_code_mode::FunctionCallOutputContentItem>,
    default_image_detail: Option<ImageDetail>,
) -> Vec<FunctionCallOutputContentItem> {
    items
        .into_iter()
        .map(|item| match item {
            codex_code_mode::FunctionCallOutputContentItem::InputText { text } => {
                FunctionCallOutputContentItem::InputText { text }
            }
            codex_code_mode::FunctionCallOutputContentItem::InputImage { image_url, detail } => {
                FunctionCallOutputContentItem::InputImage {
                    image: ImageReference::Inline { image_url },
                    detail: detail
                        .map(IntoProtocol::into_protocol)
                        .or(default_image_detail),
                }
            }
            codex_code_mode::FunctionCallOutputContentItem::InputAudio { audio_url } => {
                FunctionCallOutputContentItem::InputAudio { audio_url }
            }
        })
        .collect()
}

pub(super) fn into_code_mode_content_items(
    items: Vec<FunctionCallOutputContentItem>,
) -> Vec<codex_code_mode::FunctionCallOutputContentItem> {
    items
        .into_iter()
        .map(|item| match item {
            FunctionCallOutputContentItem::InputText { text } => {
                codex_code_mode::FunctionCallOutputContentItem::InputText { text }
            }
            FunctionCallOutputContentItem::InputImage {
                image: ImageReference::Inline { image_url },
                detail,
            } => codex_code_mode::FunctionCallOutputContentItem::InputImage {
                image_url,
                detail: detail.map(|detail| match detail {
                    ImageDetail::Auto => CodeModeImageDetail::Auto,
                    ImageDetail::Low => CodeModeImageDetail::Low,
                    ImageDetail::High => CodeModeImageDetail::High,
                    ImageDetail::Original => CodeModeImageDetail::Original,
                }),
            },
            FunctionCallOutputContentItem::InputAudio { audio_url } => {
                codex_code_mode::FunctionCallOutputContentItem::InputAudio { audio_url }
            }
            FunctionCallOutputContentItem::EncryptedContent { .. }
            | FunctionCallOutputContentItem::InputImage {
                image: ImageReference::File { .. },
                ..
            } => unreachable!("output truncation must not introduce new content types"),
        })
        .collect()
}

impl IntoProtocol<ImageDetail> for CodeModeImageDetail {
    fn into_protocol(self) -> ImageDetail {
        let value = self;
        match value {
            CodeModeImageDetail::Auto => ImageDetail::Auto,
            CodeModeImageDetail::Low => ImageDetail::Low,
            CodeModeImageDetail::High => ImageDetail::High,
            CodeModeImageDetail::Original => ImageDetail::Original,
        }
    }
}
