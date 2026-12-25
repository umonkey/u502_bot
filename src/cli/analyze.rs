//! The `analyze` command: summarize every unprocessed chat-day with an LLM.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::domains::message::{DAY_SECONDS, MessageRepository, UnprocessedMessage};
use crate::infra::config;
use crate::infra::database::Database;
use crate::infra::openrouter::OpenRouter;
use crate::shared::result::{Error, Result};

/// Runs the command and maps its outcome to the process exit code.
pub async fn run(prompt: PathBuf, model: Option<String>) -> ExitCode {
    match analyze_all(&prompt, model).await {
        Ok(0) => ExitCode::SUCCESS,
        Ok(failed) => {
            eprintln!("error: {failed} chat-day(s) failed and stay unprocessed");

            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("error: {error}");

            ExitCode::FAILURE
        }
    }
}

/// Returns how many chat-days failed.
async fn analyze_all(prompt: &Path, model: Option<String>) -> Result<usize> {
    let settings = config::analyze_settings().await?;
    let prompt =
        tokio::fs::read_to_string(prompt)
            .await
            .map_err(|source| Error::ReadConfiguration {
                path: prompt.to_path_buf(),
                source,
            })?;
    let client = OpenRouter::new(
        settings.openrouter_api_key,
        model.unwrap_or(settings.summary_model),
    )?;
    if !tokio::fs::try_exists(&settings.database_path)
        .await
        .unwrap_or(true)
    {
        return Err(Error::DatabaseNotFound(settings.database_path));
    }

    let database = Database::connect(&settings.database_path).await?;
    let repository = MessageRepository::new(database.pool().clone());
    let outcome = analyze_days(&repository, &client, &prompt).await;
    database.close().await;

    outcome
}

async fn analyze_days(
    repository: &MessageRepository,
    client: &OpenRouter,
    prompt: &str,
) -> Result<usize> {
    let mut failed = 0;
    for (chat_id, day) in repository.unprocessed_days().await? {
        match analyze_one(repository, client, prompt, chat_id, day).await {
            Ok(Some(path)) => println!("Wrote {}", path.display()),
            Ok(None) => println!("Nothing for {} chat {chat_id}", file_date(day)),
            Err(error) => {
                failed += 1;
                eprintln!("error: chat {chat_id}, day {}: {error}", file_date(day));
            }
        }
    }

    Ok(failed)
}

async fn analyze_one(
    repository: &MessageRepository,
    client: &OpenRouter,
    prompt: &str,
    chat_id: i64,
    day: i64,
) -> Result<Option<PathBuf>> {
    let messages = repository.unprocessed_messages(chat_id, day).await?;
    let ids: Vec<i64> = messages.iter().map(|message| message.id).collect();
    let transcript = transcript(&messages);

    let summary = if transcript.is_empty() {
        None
    } else {
        Some(client.summarize(prompt, &transcript).await?)
    };
    let path = match summary.filter(|summary| !is_nothing(summary)) {
        None => None,
        Some(summary) => {
            let path = PathBuf::from(summary_file_name(day, chat_id));
            tokio::fs::write(&path, summary)
                .await
                .map_err(|source| Error::WriteFile {
                    path: path.clone(),
                    source,
                })?;

            Some(path)
        }
    };
    repository.mark_processed(&ids).await?;

    Ok(path)
}

/// Whether the model answered that nothing is on topic: empty, or exactly `[NOTHING]`.
fn is_nothing(summary: &str) -> bool {
    let summary = summary.trim();

    summary.is_empty() || summary == "[NOTHING]"
}

/// One `Author: text` line per message; text-less rows are skipped.
fn transcript(messages: &[UnprocessedMessage]) -> String {
    messages
        .iter()
        .filter_map(|message| {
            let text = message.text.as_deref()?;
            let author = message.sender_name.as_deref().unwrap_or("Unknown");

            Some(format!("{author}: {text}\n"))
        })
        .collect()
}

/// The UTC date of an epoch day as `YYYY_MM_DD`.
fn file_date(day: i64) -> String {
    let date = Timestamp::from_second(day * DAY_SECONDS)
        .map(|timestamp| TimeZone::UTC.to_datetime(timestamp).date())
        .unwrap_or_default();

    format!("{:04}_{:02}_{:02}", date.year(), date.month(), date.day())
}

fn summary_file_name(day: i64, chat_id: i64) -> String {
    format!("{}-{chat_id}-summary.md", file_date(day))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(name: Option<&str>, text: Option<&str>) -> UnprocessedMessage {
        UnprocessedMessage {
            id: 1,
            sender_name: name.map(str::to_owned),
            text: text.map(str::to_owned),
        }
    }

    #[test]
    fn transcript_prefixes_authors_and_skips_text_less_rows() {
        let messages = [
            message(Some("Ada"), Some("hi")),
            message(Some("Bob"), None),
            message(None, Some("yo")),
        ];

        assert_eq!(transcript(&messages), "Ada: hi\nUnknown: yo\n");
    }

    #[test]
    fn nothing_is_empty_or_the_marker() {
        for summary in ["", "  \n", "[NOTHING]", " [NOTHING]\n"] {
            assert!(is_nothing(summary), "{summary:?}");
        }
        for summary in ["A summary", "[nothing]", "[NOTHING] but more"] {
            assert!(!is_nothing(summary), "{summary:?}");
        }
    }

    #[test]
    fn file_name_uses_the_utc_day_and_chat_id() {
        assert_eq!(
            summary_file_name(20_446, -1005),
            "2025_12_24--1005-summary.md"
        );
        assert_eq!(summary_file_name(0, 7), "1970_01_01-7-summary.md");
    }
}
