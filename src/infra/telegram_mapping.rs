//! Translation from Telegram messages to the rows the bot stores.
//!
//! Teloxide types stay in this module and in the Telegram client; the ingestor only asks for a
//! [`NewMessage`], an optional [`NewAttachment`], and the coarse kind used by its logs.

use teloxide::types::{Message, User};

use crate::domains::attachment::{AttachmentKind, NewAttachment};
use crate::domains::message::NewMessage;

/// Logs the media payloads whose content is not text, so an incoming voice note or video is visible
/// even though it stores no message body.
pub fn log_media(message: &Message) {
    let sender = message
        .from
        .as_ref()
        .map(User::full_name)
        .unwrap_or_else(|| "<unknown>".to_owned());

    if let Some(voice) = message.voice() {
        let mime_type = voice
            .mime_type
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "<unknown>".to_owned());
        tracing::info!(
            sender = sender.as_str(),
            duration_seconds = voice.duration.seconds(),
            mime_type = mime_type.as_str(),
            file_size = voice.file.size,
            file_id = %voice.file.id,
            "Voice message received"
        );
    } else if let Some(audio) = message.audio() {
        let mime_type = audio
            .mime_type
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "<unknown>".to_owned());
        let file_name = audio.file_name.as_deref().unwrap_or("<unknown>");
        tracing::info!(
            sender = sender.as_str(),
            duration_seconds = audio.duration.seconds(),
            file_name = file_name,
            mime_type = mime_type.as_str(),
            file_size = audio.file.size,
            file_id = %audio.file.id,
            "Audio received"
        );
    } else if let Some(video_note) = message.video_note() {
        tracing::info!(
            sender = sender.as_str(),
            duration_seconds = video_note.duration.seconds(),
            length = video_note.length,
            file_size = video_note.file.size,
            file_id = %video_note.file.id,
            "Video message received"
        );
    } else if let Some(video) = message.video() {
        let mime_type = video
            .mime_type
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "<unknown>".to_owned());
        let file_name = video.file_name.as_deref().unwrap_or("<unknown>");
        tracing::info!(
            sender = sender.as_str(),
            duration_seconds = video.duration.seconds(),
            width = video.width,
            height = video.height,
            file_name = file_name,
            mime_type = mime_type.as_str(),
            file_size = video.file.size,
            file_id = %video.file.id,
            "Video received"
        );
    }
}

/// Classifies a message into a coarse kind for the log line.
///
/// The order mirrors [`new_attachment`]: the first matching payload wins, so captioned media is
/// classified by its payload rather than by its caption, and an unrecognised message is
/// `"other"`.
pub fn message_kind(message: &Message) -> &'static str {
    if message.voice().is_some() {
        "voice"
    } else if message.audio().is_some() {
        "audio"
    } else if message.video_note().is_some() {
        "video_note"
    } else if message.video().is_some() {
        "video"
    } else if message.animation().is_some() {
        "animation"
    } else if message.photo().is_some() {
        "photo"
    } else if message.document().is_some() {
        "document"
    } else if message.sticker().is_some() {
        "sticker"
    } else if message.text().is_some() {
        "text"
    } else {
        "other"
    }
}

/// Maps a Telegram message to the row the repository stores.
pub fn new_message(message: &Message) -> NewMessage {
    NewMessage {
        chat_id: message.chat.id.0,
        message_id: i64::from(message.id.0),
        received_at: message.date.timestamp(),
        sender_id: message
            .from
            .as_ref()
            .and_then(|user| i64::try_from(user.id.0).ok()),
        sender_name: message.from.as_ref().map(User::full_name),
        text: message
            .text()
            .or_else(|| message.caption())
            .map(str::to_owned),
    }
}

/// Maps a media payload to the attachment the repository stores.
///
/// Telegram delivers at most one media payload per message, so the first match wins. Anything else,
/// including text, photos, documents, and stickers, carries no attachment.
pub fn new_attachment(message: &Message) -> Option<NewAttachment> {
    let chat_id = message.chat.id.0;
    let message_id = i64::from(message.id.0);

    if let Some(voice) = message.voice() {
        Some(NewAttachment {
            chat_id,
            message_id,
            kind: AttachmentKind::Audio,
            file_id: voice.file.id.to_string(),
            mime_type: voice.mime_type.as_ref().map(ToString::to_string),
            duration_seconds: Some(i64::from(voice.duration.seconds())),
            file_size: Some(i64::from(voice.file.size)),
        })
    } else if let Some(audio) = message.audio() {
        Some(NewAttachment {
            chat_id,
            message_id,
            kind: AttachmentKind::Audio,
            file_id: audio.file.id.to_string(),
            mime_type: audio.mime_type.as_ref().map(ToString::to_string),
            duration_seconds: Some(i64::from(audio.duration.seconds())),
            file_size: Some(i64::from(audio.file.size)),
        })
    } else if let Some(video_note) = message.video_note() {
        Some(NewAttachment {
            chat_id,
            message_id,
            kind: AttachmentKind::Video,
            file_id: video_note.file.id.to_string(),
            mime_type: None,
            duration_seconds: Some(i64::from(video_note.duration.seconds())),
            file_size: Some(i64::from(video_note.file.size)),
        })
    } else {
        message.video().map(|video| NewAttachment {
            chat_id,
            message_id,
            kind: AttachmentKind::Video,
            file_id: video.file.id.to_string(),
            mime_type: video.mime_type.as_ref().map(ToString::to_string),
            duration_seconds: Some(i64::from(video.duration.seconds())),
            file_size: Some(i64::from(video.file.size)),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(value: serde_json::Value) -> Message {
        serde_json::from_value(value).expect("fixture should be a valid Telegram message")
    }

    fn base_message(text: serde_json::Value) -> serde_json::Value {
        let mut value = json!({
            "message_id": 7,
            "date": 1_700_000_000,
            "chat": {"id": 42, "type": "private"},
            "from": {"id": 5, "is_bot": false, "first_name": "Ann", "last_name": "Lee"},
        });
        value
            .as_object_mut()
            .expect("fixture is an object")
            .extend(text.as_object().expect("payload is an object").clone());
        value
    }

    #[test]
    fn new_message_maps_the_text_and_sender() {
        let message = message(base_message(json!({"text": "hello"})));

        let row = new_message(&message);

        assert_eq!(row.chat_id, 42);
        assert_eq!(row.message_id, 7);
        assert_eq!(row.received_at, 1_700_000_000);
        assert_eq!(row.sender_id, Some(5));
        assert_eq!(row.sender_name.as_deref(), Some("Ann Lee"));
        assert_eq!(row.text.as_deref(), Some("hello"));
    }

    #[test]
    fn new_message_reads_a_caption_when_there_is_no_text() {
        let message = message(base_message(json!({
            "photo": [{"file_id": "photo-1", "file_unique_id": "pu-1", "width": 10, "height": 10}],
            "caption": "look at this"
        })));

        let row = new_message(&message);

        assert_eq!(row.text.as_deref(), Some("look at this"));
    }

    #[test]
    fn a_photo_has_no_attachment() {
        let message = message(base_message(json!({
            "photo": [{"file_id": "photo-1", "file_unique_id": "pu-1", "width": 10, "height": 10}],
            "caption": "look at this"
        })));

        assert_eq!(message_kind(&message), "photo");
        assert!(new_attachment(&message).is_none());
    }

    #[test]
    fn text_is_classified_as_text_and_stores_no_attachment() {
        let message = message(base_message(json!({"text": "hello"})));

        assert_eq!(message_kind(&message), "text");
        assert!(new_attachment(&message).is_none());
    }

    #[test]
    fn a_voice_note_maps_to_an_audio_attachment() {
        let message = message(base_message(json!({
            "voice": {
                "file_id": "voice-1",
                "file_unique_id": "vu-1",
                "duration": 3,
                "mime_type": "audio/ogg",
                "file_size": 123
            }
        })));

        let attachment = new_attachment(&message).expect("voice note is an attachment");

        assert_eq!(message_kind(&message), "voice");
        assert_eq!(attachment.chat_id, 42);
        assert_eq!(attachment.message_id, 7);
        assert_eq!(attachment.kind, AttachmentKind::Audio);
        assert_eq!(attachment.file_id, "voice-1");
        assert_eq!(attachment.mime_type.as_deref(), Some("audio/ogg"));
        assert_eq!(attachment.duration_seconds, Some(3));
        assert_eq!(attachment.file_size, Some(123));
    }

    #[test]
    fn captioned_voice_is_classified_by_its_payload() {
        let message = message(base_message(json!({
            "voice": {
                "file_id": "voice-1",
                "file_unique_id": "vu-1",
                "duration": 3,
                "mime_type": "audio/ogg",
                "file_size": 123
            },
            "caption": "note"
        })));

        assert_eq!(message_kind(&message), "voice");
        assert!(new_attachment(&message).is_some());
    }

    #[test]
    fn an_audio_file_maps_to_an_audio_attachment() {
        let message = message(base_message(json!({
            "audio": {
                "file_id": "audio-1",
                "file_unique_id": "au-1",
                "duration": 5,
                "mime_type": "audio/mpeg",
                "file_name": "track.mp3",
                "file_size": 500
            }
        })));

        let attachment = new_attachment(&message).expect("audio is an attachment");

        assert_eq!(message_kind(&message), "audio");
        assert_eq!(attachment.kind, AttachmentKind::Audio);
        assert_eq!(attachment.file_id, "audio-1");
        assert_eq!(attachment.mime_type.as_deref(), Some("audio/mpeg"));
        assert_eq!(attachment.duration_seconds, Some(5));
        assert_eq!(attachment.file_size, Some(500));
    }

    #[test]
    fn a_video_note_maps_to_a_video_attachment_without_a_mime_type() {
        let message = message(base_message(json!({
            "video_note": {
                "file_id": "note-1",
                "file_unique_id": "nu-1",
                "length": 240,
                "duration": 4,
                "file_size": 400
            }
        })));

        let attachment = new_attachment(&message).expect("video note is an attachment");

        assert_eq!(message_kind(&message), "video_note");
        assert_eq!(attachment.kind, AttachmentKind::Video);
        assert_eq!(attachment.file_id, "note-1");
        assert_eq!(attachment.mime_type, None);
        assert_eq!(attachment.duration_seconds, Some(4));
        assert_eq!(attachment.file_size, Some(400));
    }

    #[test]
    fn a_video_maps_to_a_video_attachment() {
        let message = message(base_message(json!({
            "video": {
                "file_id": "video-1",
                "file_unique_id": "vi-1",
                "width": 640,
                "height": 360,
                "duration": 6,
                "mime_type": "video/mp4",
                "file_name": "clip.mp4",
                "file_size": 600
            }
        })));

        let attachment = new_attachment(&message).expect("video is an attachment");

        assert_eq!(message_kind(&message), "video");
        assert_eq!(attachment.kind, AttachmentKind::Video);
        assert_eq!(attachment.file_id, "video-1");
        assert_eq!(attachment.mime_type.as_deref(), Some("video/mp4"));
        assert_eq!(attachment.duration_seconds, Some(6));
        assert_eq!(attachment.file_size, Some(600));
    }
}
