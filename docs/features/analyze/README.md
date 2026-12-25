# Analyze

`u502 analyze` is a one-shot command that summarizes recorded messages with an LLM. It sends nothing to Telegram.

## Usage

```bash
DATABASE_PATH=/opt/data/database.sqlite OPENROUTER_API_KEY=... \
  u502 analyze --prompt prompt.md [--model MODEL]
```

## Behavior

- It finds every `(chat_id, received_at / 86400)` group that has rows with `is_processed = 0`. The day is a UTC day.
- For each group it loads the unprocessed messages, oldest first, and builds a transcript with one `Author: text` line per message. The author is `Unknown` when Telegram supplied no name. Rows without text are skipped.
- The prompt file is sent as the system message and the transcript as the user message to OpenRouter's chat-completions endpoint, with reasoning enabled.
- The answer is written to `YYYY_MM_DD-{chat_id}-summary.md` in the current directory, overwriting any existing file, and the path is printed.
- After the file is written, the group's rows are marked processed. A group that fails stays unprocessed, the error goes to standard error, the remaining groups still run, and the exit status is non-zero.
- A group with no text at all is marked processed without calling the model.

## Model

`--model` wins, then `SUMMARY_MODEL_NAME` (or `SUMMARY_MODEL_NAME_FILE`), then the default `google/gemini-3.8-flash`. The command needs only `DATABASE_PATH` and `OPENROUTER_API_KEY`.

A transcript larger than the model's context makes that group fail; transcripts are not split.
