# Diting Authoring Plugin (`authoring`)

Out-of-process Plugin Protocol v1 server providing document and media authoring endpoints:

- `POST /render` — Generate self-contained cover / card / title HTML (`kind`: `cover` | `card` | `title`).
- `POST /render_markdown` — Render Markdown + archify fenced diagrams into deterministic self-contained HTML + quality receipt.
- `POST /pdf` — Render HTML or URL into multi-page PDF, PNG slide deck, PPTX (`pptx` / `pptx-native`), or DOCX.
- `POST /video` — Render an HTML timeline document into an MP4 video.

Runs `on_demand` with 0 MB idle memory when not in use.
