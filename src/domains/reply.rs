//! Renderer for transcript replies: escaped Telegram HTML split into chunks.
//!
//! The outbox sends every row with `ParseMode::Html`, so this module owns the escaping, the
//! chunking limit, and the header placed on the first chunk. Only the first chunk answers the
//! source message, so the reply thread stays on the message that was transcribed.

use crate::domains::outbox::NewOutboxMessage;

/// Plain-text header placed above the transcript in the first reply.
const REPLY_HEADER: &str = "Расшифровка:";

/// Maximum visible characters per outbox row: Telegram rejects a message longer than 4096.
///
/// The limit budgets the text Telegram counts after entity parsing, not the markup, so chunking
/// stays on the raw transcript and escaping is applied per chunk, where a chunk boundary can never
/// split a tag.
const CHUNK_LIMIT: usize = 4_000;

/// Renders a transcript as outbox rows.
pub struct Reply;

impl Reply {
    /// Renders `transcript` as outbox rows, answering only the first chunk.
    pub fn render(
        chat_id: i64,
        source_message_id: i64,
        now: i64,
        transcript: &str,
    ) -> Vec<NewOutboxMessage> {
        chunks(transcript, CHUNK_LIMIT)
            .into_iter()
            .enumerate()
            .map(|(index, chunk)| NewOutboxMessage {
                chat_id,
                thread_id: (index == 0).then_some(source_message_id),
                added_at: now,
                message: reply_html(chunk, index == 0),
            })
            .collect()
    }
}

/// Escapes the characters Telegram's HTML parse mode treats as markup.
///
/// The ampersand is replaced first, so the entities introduced by the later replacements are not
/// escaped twice. Everything else is left untouched.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Renders one chunk as Telegram HTML: the header above the transcript, the transcript quoted.
///
/// Only the first chunk carries [`REPLY_HEADER`]; the rest are the bare blockquote. The transcript
/// is escaped, so its content can never inject markup.
fn reply_html(chunk: &str, first: bool) -> String {
    if first {
        format!(
            "{REPLY_HEADER}\n<blockquote>{}</blockquote>",
            escape_html(chunk)
        )
    } else {
        format!("<blockquote>{}</blockquote>", escape_html(chunk))
    }
}

/// Splits `text` into pieces of at most `limit` bytes without cutting a character in half.
fn chunks(text: &str, limit: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut start = 0;

    while start < text.len() {
        let mut end = (start + limit).min(text.len());

        while !text.is_char_boundary(end) {
            end -= 1;
        }

        // A limit smaller than the next character still has to make progress.
        if end == start {
            end = start + text[start..].chars().next().map_or(0, char::len_utf8);
        }

        chunks.push(&text[start..end]);
        start = end;
    }

    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_html_escapes_markup_characters() {
        assert_eq!(escape_html("&"), "&amp;");
        assert_eq!(escape_html("<"), "&lt;");
        assert_eq!(escape_html(">"), "&gt;");
    }

    #[test]
    fn escape_html_escapes_the_ampersand_first() {
        assert_eq!(escape_html("a & b < c > d"), "a &amp; b &lt; c &gt; d");
        assert_eq!(escape_html("&lt;"), "&amp;lt;");
    }

    #[test]
    fn reply_html_renders_the_first_chunk_with_the_header() {
        assert_eq!(
            reply_html("Hello guys I am leaving", true),
            "Расшифровка:\n<blockquote>Hello guys I am leaving</blockquote>"
        );
    }

    #[test]
    fn reply_html_renders_a_continuation_chunk_without_the_header() {
        assert_eq!(
            reply_html("and another thing", false),
            "<blockquote>and another thing</blockquote>"
        );
    }

    #[test]
    fn reply_html_renders_a_transcript_containing_markup_inert() {
        assert_eq!(
            reply_html("</blockquote><b>x</b>", true),
            "Расшифровка:\n<blockquote>&lt;/blockquote&gt;&lt;b&gt;x&lt;/b&gt;</blockquote>"
        );
    }

    #[test]
    fn render_marks_only_the_first_chunk_as_a_reply() {
        let messages = Reply::render(42, 7, 1_700_000_000, "Hello guys I am leaving");

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].chat_id, 42);
        assert_eq!(messages[0].thread_id, Some(7));
        assert_eq!(messages[0].added_at, 1_700_000_000);
        assert!(messages[0].message.starts_with(REPLY_HEADER));
    }

    #[test]
    fn render_renders_one_header_for_a_long_transcript() {
        let transcript = "x".repeat(CHUNK_LIMIT + 1);

        let messages = Reply::render(42, 7, 1_700_000_000, &transcript);

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].thread_id, Some(7));
        assert!(messages[0].message.contains(REPLY_HEADER));
        assert_eq!(messages[1].thread_id, None);
        assert!(!messages[1].message.contains(REPLY_HEADER));
    }

    #[test]
    fn render_escapes_the_transcript() {
        let messages = Reply::render(42, 7, 1_700_000_000, "a <b> c");

        assert_eq!(messages.len(), 1);
        assert!(messages[0].message.contains("&lt;b&gt;"));
    }

    #[test]
    fn chunks_splits_ascii_text_at_the_limit() {
        assert_eq!(chunks("abcdef", 2), vec!["ab", "cd", "ef"]);
    }

    #[test]
    fn chunks_keeps_text_within_the_limit_in_one_piece() {
        assert_eq!(chunks("abcde", 5), vec!["abcde"]);
        assert_eq!(chunks("abc", 5), vec!["abc"]);
    }

    #[test]
    fn chunks_returns_nothing_for_empty_text() {
        assert!(chunks("", 5).is_empty());
    }

    #[test]
    fn chunks_never_splits_a_multibyte_character() {
        let text = "привет".repeat(2);

        let chunks = chunks(&text, 5);

        assert_eq!(chunks.concat(), text);
        for chunk in &chunks {
            assert!(!chunk.is_empty(), "a chunk must make progress");
            assert!(chunk.len() <= 5, "chunk {chunk:?} exceeds the limit");
        }
    }

    #[test]
    fn chunks_progress_even_below_one_character() {
        let chunks = chunks("привет", 1);

        assert_eq!(chunks.concat(), "привет");
        assert_eq!(chunks.len(), 6);
    }
}
