# ADR 0018: Summarize unprocessed messages with an LLM

- Status: accepted
- Date: 2026-12-25

## Context

Recorded messages pile up with `is_processed = 0` and nothing reads them. Operators want a per-chat, per-day summary driven by their own prompt.

## Decision

Add a one-shot `analyze` command. It groups unprocessed rows by chat and UTC epoch day, builds an author-prefixed transcript, and asks a dedicated OpenRouter chat-completions model, with reasoning enabled, to analyze it using a prompt file. A substantive result goes to `YYYY_MM_DD-{chat_id}-summary.md`, and only then are the rows marked processed. An empty answer, or the explicit `[NOTHING]` marker, means there is nothing to report: no file is written and the rows are marked processed. The model comes from `--model`, `SUMMARY_MODEL_NAME`, or the default `google/gemini-3.8-flash`, separate from the transcription model.

## Consequences

- a failed group stays unprocessed and is retried on the next run
- the UTC grouping can disagree with `export`'s local days
- an oversized transcript fails its group; there is no splitting
- a group with nothing to report leaves no file and is not retried
- rows are marked processed after the file is written, so a crash between the two re-summarizes the group
