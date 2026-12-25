//! Ingest service: reads incoming Telegram messages and stores them.
//!
//! The message and its attachment commit together through [`MessageRepository`], so an attachment
//! failure leaves neither row. Both are written in one transaction because a later reader age-bounds
//! an attachment by the message that carries it.

use teloxide::types::Message;

use crate::domains::InsertOutcome;
use crate::domains::attachment::AttachmentKind;
use crate::domains::message::MessageRepository;
use crate::infra::sentry;
use crate::infra::telegram_bot::Messages;
use crate::infra::telegram_mapping::{log_media, message_kind, new_attachment, new_message};
use crate::services::shutdown::Shutdown;
use crate::services::wake::WakeSender;

/// Reads incoming Telegram messages and stores each one with its attachment.
pub struct Ingestor {
    messages: Messages,
    messages_repo: MessageRepository,
    pending_attachments: WakeSender,
}

impl Ingestor {
    /// Creates the service over a message stream and the repository that owns the transaction.
    pub fn new(
        messages: Messages,
        messages_repo: MessageRepository,
        pending_attachments: WakeSender,
    ) -> Self {
        Self {
            messages,
            messages_repo,
            pending_attachments,
        }
    }

    /// Stores every message the dispatcher delivers until shutdown is requested.
    ///
    /// A signal is followed by a drain rather than a return: Telegram acknowledges an update when
    /// the dispatcher fetches it, so a message already buffered would be lost if the buffer were
    /// dropped. The receiver is closed before the drain, so it ends when the buffer is empty and a
    /// worker blocked on a full channel is released; only then does the dispatcher stop, which is
    /// what keeps that wait from deadlocking.
    pub async fn run(mut self, mut shutdown: Shutdown) {
        loop {
            let message = tokio::select! {
                () = shutdown.wait() => break,
                message = self.messages.next() => message,
            };

            let Some(message) = message else {
                break;
            };

            self.ingest(&message).await;
        }

        self.messages.close();

        while let Some(message) = self.messages.next().await {
            self.ingest(&message).await;
        }

        self.messages.stop().await;
        tracing::info!("Stopped the ingestor");
    }

    /// Stores one delivered message and, when it carries media, its attachment.
    ///
    /// Both rows commit together, so an attachment the database rejects leaves no message row
    /// either. Nothing retries a rolled-back delivery: Telegram acknowledged the update when the
    /// dispatcher fetched it.
    async fn ingest(&self, message: &Message) {
        sentry::message_received();
        let new_message = new_message(message);
        tracing::info!(
            chat_id = new_message.chat_id,
            message_id = new_message.message_id,
            kind = message_kind(message),
            text = new_message.text.as_deref().unwrap_or("<no text>"),
            "Received message"
        );
        log_media(message);

        let attachment = new_attachment(message);
        if let Some(attachment) = &attachment {
            match attachment.kind {
                AttachmentKind::Audio => sentry::attachment_audio(),
                AttachmentKind::Video => sentry::attachment_video(),
            }
        }

        match self
            .messages_repo
            .store(&new_message, attachment.as_ref())
            .await
        {
            Ok(outcome) => {
                sentry::message_stored();
                if outcome.message == InsertOutcome::Duplicate {
                    tracing::info!(
                        chat_id = new_message.chat_id,
                        message_id = new_message.message_id,
                        "Skipped an already stored message"
                    );
                }

                match outcome.attachment {
                    Some(InsertOutcome::Stored) => {
                        sentry::attachment_stored();
                        // The transcriber is idle-waiting on this edge; end its pause now.
                        self.pending_attachments.notify();
                    }
                    Some(InsertOutcome::Duplicate) => {
                        sentry::attachment_stored();
                        tracing::info!(
                            chat_id = new_message.chat_id,
                            message_id = new_message.message_id,
                            "Skipped an already stored attachment"
                        );
                    }
                    None => {}
                }
            }
            Err(error) => tracing::error!(
                error = &error as &dyn std::error::Error,
                has_attachment = attachment.is_some(),
                "Failed to store the message and its attachment"
            ),
        }
    }
}
