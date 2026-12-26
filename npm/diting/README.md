# `@yinnho/diting`

Zero-dependency `npx` launcher for [Diting](https://github.com/yinnho/diting) — one-binary Rust + V8 browser and information engine (zero Chromium, zero Docker).

## Quickstart

```sh
# Render a page to clean Agent Markdown
npx -y @yinnho/diting markdown example.com

# Extract structured JSON via CSS selectors
npx -y @yinnho/diting extract example.com --spec '{"title":"h1","about":"p"}'

# Capture a PNG screenshot or paginated PDF
npx -y @yinnho/diting screenshot example.com -o page.png
npx -y @yinnho/diting pdf example.com -o page.pdf

# Run the built-in 16-tool MCP stdio server (Claude Code, Cursor, Codex, VS Code)
npx -y @yinnho/diting mcp
```

On first run, the launcher reuses an existing `diting` binary on `PATH` if present, or downloads and SHA-256-verifies the matching release binary from GitHub Releases into `~/.cache/diting/npx/`.
