use crate::CitationStreamParser;
use crate::StreamTextParser;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssistantTextChunk {
    pub visible_text: String,
    pub citations: Vec<String>,
}

impl AssistantTextChunk {
    pub fn is_empty(&self) -> bool {
        self.visible_text.is_empty() && self.citations.is_empty()
    }
}

// Merge-safety anchor: native Plan stream parsing is retired; assistant text retains citation parsing only.
/// Strips `<oai-mem-citation>` tags from streaming assistant text and extracts citation payloads.
#[derive(Debug, Default)]
pub struct AssistantTextStreamParser {
    citations: CitationStreamParser,
}

impl AssistantTextStreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_str(&mut self, chunk: &str) -> AssistantTextChunk {
        let parsed = self.citations.push_str(chunk);
        AssistantTextChunk {
            visible_text: parsed.visible_text,
            citations: parsed.extracted,
        }
    }

    pub fn finish(&mut self) -> AssistantTextChunk {
        let parsed = self.citations.finish();
        AssistantTextChunk {
            visible_text: parsed.visible_text,
            citations: parsed.extracted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AssistantTextStreamParser;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_citations_across_seed_and_delta_boundaries() {
        let mut parser = AssistantTextStreamParser::new();

        let seeded = parser.push_str("hello <oai-mem-citation>doc");
        let parsed = parser.push_str("1</oai-mem-citation> world");
        let tail = parser.finish();

        assert_eq!(seeded.visible_text, "hello ");
        assert_eq!(seeded.citations, Vec::<String>::new());
        assert_eq!(parsed.visible_text, " world");
        assert_eq!(parsed.citations, vec!["doc1".to_string()]);
        assert_eq!(tail.visible_text, "");
        assert_eq!(tail.citations, Vec::<String>::new());
    }

    #[test]
    fn preserves_proposed_plan_tags_as_text_while_stripping_citations() {
        let mut parser = AssistantTextStreamParser::new();

        let seeded = parser.push_str("Intro\n<proposed");
        let parsed = parser.push_str("_plan>\n- step <oai-mem-citation>doc</oai-mem-citation>\n");
        let tail = parser.push_str("</proposed_plan>\nOutro");
        let finish = parser.finish();

        assert_eq!(seeded.visible_text, "Intro\n<proposed");
        assert_eq!(parsed.visible_text, "_plan>\n- step \n");
        assert_eq!(parsed.citations, vec!["doc".to_string()]);
        assert_eq!(tail.visible_text, "</proposed_plan>\nOutro");
        assert!(finish.is_empty());
    }
}
