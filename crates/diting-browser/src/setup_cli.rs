//! `diting setup` — one-command MCP client configurer.
//!
//! Runs BEFORE the server or V8 boots (same contract as `diting doctor`):
//! resolves the active `diting` binary path and writes or prints the exact
//! MCP stdio registration block for Claude Code, Claude Desktop, Cursor,
//! OpenCode, Windsurf, VS Code, or Codex CLI without clobbering existing
//! servers or settings.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    OpenCode,
    Windsurf,
    VsCode,
    Codex,
}

impl Client {
    pub const ALL: &'static [Client] = &[
        Client::ClaudeCode,
        Client::ClaudeDesktop,
        Client::Cursor,
        Client::OpenCode,
        Client::Windsurf,
        Client::VsCode,
        Client::Codex,
    ];

    pub fn parse(raw: &str) -> Option<Client> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claudecode" => Some(Client::ClaudeCode),
            "claude-desktop" | "claudedesktop" => Some(Client::ClaudeDesktop),
            "cursor" => Some(Client::Cursor),
            "opencode" | "open-code" => Some(Client::OpenCode),
            "windsurf" => Some(Client::Windsurf),
            "vscode" | "vs-code" | "code" => Some(Client::VsCode),
            "codex" | "codex-cli" => Some(Client::Codex),
            _ => None,
        }
    }

    pub fn canonical_name(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude-code",
            Client::ClaudeDesktop => "claude-desktop",
            Client::Cursor => "cursor",
            Client::OpenCode => "opencode",
            Client::Windsurf => "windsurf",
            Client::VsCode => "vscode",
            Client::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::ClaudeDesktop => "Claude Desktop",
            Client::Cursor => "Cursor",
            Client::OpenCode => "OpenCode",
            Client::Windsurf => "Windsurf",
            Client::VsCode => "VS Code (workspace .vscode/mcp.json)",
            Client::Codex => "Codex CLI",
        }
    }

    fn is_toml(self) -> bool {
        matches!(self, Client::Codex)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    client: Option<Client>,
    list: bool,
    help: bool,
    dry_run: bool,
    print_only: bool,
    local: bool,
    binary: Option<String>,
    config_path: Option<PathBuf>,
    allow_private_network: bool,
}

const SETUP_HELP: &str = "\
diting setup — configure AI coding clients to use Diting's built-in 16-tool MCP server

USAGE:
    diting setup <CLIENT> [FLAGS]
    diting setup --list

CLIENTS:
    claude-code (alias: claude)   ~/.claude.json (or ./.mcp.json with --local)
    claude-desktop                OS Claude Desktop config (claude_desktop_config.json)
    cursor                        ~/.cursor/mcp.json (or ./.cursor/mcp.json with --local)
    opencode                      ~/.config/opencode/opencode.json (or ./opencode.json with --local)
    windsurf                      ~/.codeium/windsurf/mcp_config.json
    vscode                        ./.vscode/mcp.json (workspace config)
    codex                         ~/.codex/config.toml

FLAGS:
    --list                        list supported clients and detected config paths
    --local                       write project-local config where supported
    --print                       print the Diting MCP snippet without editing any file
    --dry-run                     show the target path and merged result without writing
    --binary <PATH>               override the diting binary path written into config
    --config <PATH>               override the destination config file path
    --allow-private-network       pass --allow-private-network to `diting mcp`
    --help, -h                    print this help and exit

EXAMPLES:
    diting setup claude-code
    diting setup cursor --dry-run
    diting setup opencode --local
    diting setup codex --print";

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut opts = Options {
        client: None,
        list: false,
        help: false,
        dry_run: false,
        print_only: false,
        local: false,
        binary: None,
        config_path: None,
        allow_private_network: false,
    };

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--help" | "-h" => opts.help = true,
            "--list" | "-l" => opts.list = true,
            "--dry-run" => opts.dry_run = true,
            "--print" => opts.print_only = true,
            "--local" => opts.local = true,
            "--allow-private-network" => opts.allow_private_network = true,
            "--binary" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--binary requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("--binary path must not be empty".to_string());
                }
                opts.binary = Some(val.clone());
            }
            "--config" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--config requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("--config path must not be empty".to_string());
                }
                opts.config_path = Some(PathBuf::from(val));
            }
            flag if flag.starts_with('-') => {
                return Err(format!(
                    "unrecognized setup flag {flag:?} (run `diting setup --help`)"
                ));
            }
            positional => {
                if opts.client.is_some() {
                    return Err(format!(
                        "unexpected extra argument {positional:?} (expected a single client name)"
                    ));
                }
                let parsed = Client::parse(positional).ok_or_else(|| {
                    format!(
                        "unknown client {positional:?}; supported clients: claude-code, claude-desktop, cursor, opencode, windsurf, vscode, codex"
                    )
                })?;
                opts.client = Some(parsed);
            }
        }
        i += 1;
    }

    Ok(opts)
}

fn home_dir() -> Result<PathBuf, String> {
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(h));
    }
    if let Some(h) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(h));
    }
    Err("could not determine home directory (HOME / USERPROFILE not set)".to_string())
}

fn default_config_path_with(
    client: Client,
    local: bool,
    home: &Path,
    cwd: &Path,
    xdg_config: Option<&Path>,
    appdata: Option<&Path>,
) -> PathBuf {
    match client {
        Client::ClaudeCode => {
            if local {
                cwd.join(".mcp.json")
            } else {
                home.join(".claude.json")
            }
        }
        Client::ClaudeDesktop => {
            if cfg!(target_os = "macos") {
                home.join("Library")
                    .join("Application Support")
                    .join("Claude")
                    .join("claude_desktop_config.json")
            } else if cfg!(target_os = "windows") {
                let base = appdata
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData").join("Roaming"));
                base.join("Claude").join("claude_desktop_config.json")
            } else {
                let base = xdg_config
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"));
                base.join("Claude").join("claude_desktop_config.json")
            }
        }
        Client::Cursor => {
            if local {
                cwd.join(".cursor").join("mcp.json")
            } else {
                home.join(".cursor").join("mcp.json")
            }
        }
        Client::OpenCode => {
            if local {
                cwd.join("opencode.json")
            } else {
                let base = xdg_config
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"));
                base.join("opencode").join("opencode.json")
            }
        }
        Client::Windsurf => home
            .join(".codeium")
            .join("windsurf")
            .join("mcp_config.json"),
        Client::VsCode => cwd.join(".vscode").join("mcp.json"),
        Client::Codex => home.join(".codex").join("config.toml"),
    }
}

fn resolve_config_path(client: Client, local: bool) -> Result<PathBuf, String> {
    let home = home_dir()?;
    let cwd = std::env::current_dir().map_err(|e| format!("failed to resolve cwd: {e}"))?;
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    Ok(default_config_path_with(
        client,
        local,
        &home,
        &cwd,
        xdg.as_deref(),
        appdata.as_deref(),
    ))
}

fn resolve_binary(override_bin: Option<&str>) -> String {
    if let Some(path) = override_bin {
        return path.to_string();
    }
    match std::env::current_exe() {
        Ok(exe) => exe.to_string_lossy().into_owned(),
        Err(_) => "diting".to_string(),
    }
}

fn mcp_args(allow_private_network: bool) -> Vec<String> {
    let mut out = vec!["mcp".to_string()];
    if allow_private_network {
        out.push("--allow-private-network".to_string());
    }
    out
}

fn json_container_key(client: Client) -> &'static str {
    match client {
        Client::OpenCode => "mcp",
        Client::VsCode => "servers",
        Client::ClaudeCode | Client::ClaudeDesktop | Client::Cursor | Client::Windsurf => {
            "mcpServers"
        }
        Client::Codex => "",
    }
}

fn json_entry(client: Client, binary: &str, allow_private_network: bool) -> Value {
    let args = mcp_args(allow_private_network);
    match client {
        Client::OpenCode => {
            let mut command = Vec::with_capacity(args.len() + 1);
            command.push(binary.to_string());
            command.extend(args);
            json!({
                "type": "local",
                "command": command,
                "enabled": true,
            })
        }
        Client::ClaudeCode | Client::VsCode => json!({
            "type": "stdio",
            "command": binary,
            "args": args,
        }),
        Client::ClaudeDesktop | Client::Cursor | Client::Windsurf => json!({
            "command": binary,
            "args": args,
        }),
        Client::Codex => Value::Null,
    }
}

fn render_snippet(client: Client, binary: &str, allow_private_network: bool) -> String {
    if client.is_toml() {
        return render_codex_toml_section(binary, allow_private_network);
    }
    let key = json_container_key(client);
    let mut root = Map::new();
    let mut servers = Map::new();
    servers.insert(
        "diting".to_string(),
        json_entry(client, binary, allow_private_network),
    );
    root.insert(key.to_string(), Value::Object(servers));
    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_else(|_| "{}".to_string())
}

fn merge_json_config(
    existing: Option<&str>,
    client: Client,
    binary: &str,
    allow_private_network: bool,
) -> Result<String, String> {
    let mut root = match existing {
        None => Map::new(),
        Some(raw) if raw.trim().is_empty() => Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Err(
                    "existing config JSON must have a top-level object; refusing to overwrite"
                        .to_string(),
                );
            }
            Err(e) => {
                return Err(format!(
                    "existing config is not valid JSON ({e}); fix it or pass --print to copy the snippet manually"
                ));
            }
        },
    };

    let container_key = json_container_key(client);
    let entry = root
        .entry(container_key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = entry.as_object_mut().ok_or_else(|| {
        format!("existing `{container_key}` field is not a JSON object; refusing to overwrite")
    })?;
    servers.insert(
        "diting".to_string(),
        json_entry(client, binary, allow_private_network),
    );

    let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| format!("failed to serialize JSON config: {e}"))?;
    rendered.push('\n');
    Ok(rendered)
}

fn escape_toml_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render_codex_toml_section(binary: &str, allow_private_network: bool) -> String {
    let args = mcp_args(allow_private_network)
        .into_iter()
        .map(|a| escape_toml_basic_string(&a))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[mcp_servers.diting]\ncommand = {}\nargs = [{}]\n",
        escape_toml_basic_string(binary),
        args
    )
}

fn merge_codex_toml(existing: Option<&str>, binary: &str, allow_private_network: bool) -> String {
    let section = render_codex_toml_section(binary, allow_private_network);
    let Some(raw) = existing else {
        return section;
    };
    if raw.trim().is_empty() {
        return section;
    }

    let lines: Vec<&str> = raw.lines().collect();
    let header_idx = lines
        .iter()
        .position(|line| line.trim() == "[mcp_servers.diting]");

    if let Some(start) = header_idx {
        let mut end = lines.len();
        for (idx, line) in lines.iter().enumerate().skip(start + 1) {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && !trimmed.starts_with("[[mcp_servers.diting.") {
                end = idx;
                break;
            }
        }
        let mut rebuilt = String::new();
        for line in &lines[..start] {
            rebuilt.push_str(line);
            rebuilt.push('\n');
        }
        rebuilt.push_str(&section);
        if end < lines.len() {
            rebuilt.push('\n');
            for line in &lines[end..] {
                rebuilt.push_str(line);
                rebuilt.push('\n');
            }
        }
        rebuilt
    } else {
        let mut rebuilt = raw.to_string();
        if !rebuilt.ends_with('\n') {
            rebuilt.push('\n');
        }
        rebuilt.push('\n');
        rebuilt.push_str(&section);
        rebuilt
    }
}

fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("diting-config");
    let tmp_path = path.with_file_name(format!(".{file_name}.diting-tmp-{pid}"));
    std::fs::write(&tmp_path, content.as_bytes())
        .map_err(|e| format!("failed to write temporary file {}: {e}", tmp_path.display()))?;
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to update {}: {e}", path.display()));
    }
    Ok(())
}

fn print_client_list(local: bool) {
    println!("Supported MCP clients for `diting setup <CLIENT>`:\n");
    for &client in Client::ALL {
        let path_str = match resolve_config_path(client, local) {
            Ok(p) => {
                let marker = if p.exists() {
                    "[exists]"
                } else if p.parent().is_some_and(Path::exists) {
                    "[dir found]"
                } else {
                    "[new]"
                };
                format!("{} {marker}", p.display())
            }
            Err(e) => format!("(unresolved: {e})"),
        };
        println!(
            "  {:<15} {:<38} {}",
            client.canonical_name(),
            client.label(),
            path_str
        );
    }
    println!(
        "\nRun `diting setup <CLIENT>` to configure, or add `--dry-run` / `--print` to preview."
    );
}

/// Entrypoint for `diting setup ...`. Returns process exit code.
pub fn run(args: &[String]) -> i32 {
    let opts = match parse_options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("diting setup: {e}");
            return 2;
        }
    };

    if opts.help {
        println!("{SETUP_HELP}");
        return 0;
    }

    if opts.list {
        print_client_list(opts.local);
        return 0;
    }

    let Some(client) = opts.client else {
        println!("{SETUP_HELP}");
        return 0;
    };

    let binary = resolve_binary(opts.binary.as_deref());

    if opts.print_only {
        println!(
            "{}",
            render_snippet(client, &binary, opts.allow_private_network)
        );
        return 0;
    }

    let path = match opts.config_path {
        Some(p) => p,
        None => match resolve_config_path(client, opts.local) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("diting setup: {e}");
                return 1;
            }
        },
    };

    let existing = if path.exists() {
        match std::fs::read_to_string(&path) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("diting setup: failed to read {}: {e}", path.display());
                return 1;
            }
        }
    } else {
        None
    };

    let merged = if client.is_toml() {
        merge_codex_toml(existing.as_deref(), &binary, opts.allow_private_network)
    } else {
        match merge_json_config(
            existing.as_deref(),
            client,
            &binary,
            opts.allow_private_network,
        ) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("diting setup: {}: {e}", path.display());
                return 1;
            }
        }
    };

    if opts.dry_run {
        println!("[dry-run] target: {}", path.display());
        println!(
            "[dry-run] client: {} ({})",
            client.label(),
            client.canonical_name()
        );
        println!("{merged}");
        return 0;
    }

    if let Err(e) = write_atomic(&path, &merged) {
        eprintln!("diting setup: {e}");
        return 1;
    }

    println!(
        "Configured {} ({}) -> {}",
        client.label(),
        client.canonical_name(),
        path.display()
    );
    println!("  binary: {binary}");
    println!(
        "  args:   {}",
        mcp_args(opts.allow_private_network).join(" ")
    );
    println!(
        "Restart {} to pick up the 16-tool Diting MCP server.",
        client.label()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_options_handles_clients_aliases_and_flags() {
        let o = parse_options(&s(&["claude", "--dry-run", "--allow-private-network"])).unwrap();
        assert_eq!(o.client, Some(Client::ClaudeCode));
        assert!(o.dry_run);
        assert!(o.allow_private_network);

        let o2 =
            parse_options(&s(&["opencode", "--local", "--binary", "/opt/bin/diting"])).unwrap();
        assert_eq!(o2.client, Some(Client::OpenCode));
        assert!(o2.local);
        assert_eq!(o2.binary.as_deref(), Some("/opt/bin/diting"));

        assert!(parse_options(&s(&["unknown-editor"])).is_err());
        assert!(parse_options(&s(&["cursor", "--bogus"])).is_err());
        assert!(parse_options(&s(&["cursor", "--binary"])).is_err());
    }

    #[test]
    fn merge_json_preserves_existing_keys_and_is_idempotent() {
        let initial = r#"{
  "theme": "dark",
  "mcpServers": {
    "other": { "command": "other-mcp", "args": [] }
  }
}"#;
        let merged = merge_json_config(
            Some(initial),
            Client::ClaudeCode,
            "/usr/local/bin/diting",
            false,
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["other"]["command"], "other-mcp");
        assert_eq!(parsed["mcpServers"]["diting"]["type"], "stdio");
        assert_eq!(
            parsed["mcpServers"]["diting"]["command"],
            "/usr/local/bin/diting"
        );
        assert_eq!(parsed["mcpServers"]["diting"]["args"], json!(["mcp"]));

        let merged_again = merge_json_config(
            Some(&merged),
            Client::ClaudeCode,
            "/usr/local/bin/diting",
            false,
        )
        .unwrap();
        assert_eq!(merged, merged_again);
    }

    #[test]
    fn merge_opencode_and_vscode_use_client_specific_schemas() {
        let oc = merge_json_config(None, Client::OpenCode, "/bin/diting", true).unwrap();
        let oc_v: Value = serde_json::from_str(&oc).unwrap();
        assert_eq!(oc_v["mcp"]["diting"]["type"], "local");
        assert_eq!(oc_v["mcp"]["diting"]["enabled"], true);
        assert_eq!(
            oc_v["mcp"]["diting"]["command"],
            json!(["/bin/diting", "mcp", "--allow-private-network"])
        );

        let vs = merge_json_config(None, Client::VsCode, "/bin/diting", false).unwrap();
        let vs_v: Value = serde_json::from_str(&vs).unwrap();
        assert_eq!(vs_v["servers"]["diting"]["type"], "stdio");
        assert_eq!(vs_v["servers"]["diting"]["command"], "/bin/diting");
        assert_eq!(vs_v["servers"]["diting"]["args"], json!(["mcp"]));
    }

    #[test]
    fn merge_json_rejects_malformed_or_non_object_files() {
        assert!(merge_json_config(Some("{broken"), Client::Cursor, "diting", false).is_err());
        assert!(merge_json_config(Some("[1, 2, 3]"), Client::Cursor, "diting", false).is_err());
        assert!(
            merge_json_config(
                Some(r#"{"mcpServers": "nope"}"#),
                Client::Cursor,
                "diting",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn merge_codex_toml_appends_and_replaces_in_place() {
        let base = "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other\"\n";
        let added = merge_codex_toml(Some(base), "/usr/local/bin/diting", false);
        assert!(added.contains("[mcp_servers.other]"));
        assert!(added.contains(
            "[mcp_servers.diting]\ncommand = \"/usr/local/bin/diting\"\nargs = [\"mcp\"]\n"
        ));

        let updated = merge_codex_toml(Some(&added), "/opt/diting", true);
        assert_eq!(updated.matches("[mcp_servers.diting]").count(), 1);
        assert!(updated.contains("command = \"/opt/diting\""));
        assert!(updated.contains("args = [\"mcp\", \"--allow-private-network\"]"));
        assert!(updated.contains("[mcp_servers.other]"));
    }

    #[test]
    fn end_to_end_run_writes_atomically_to_custom_config_path() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("nested").join("mcp.json");
        let code = run(&s(&[
            "cursor",
            "--config",
            target.to_str().unwrap(),
            "--binary",
            "/usr/local/bin/diting",
        ]));
        assert_eq!(code, 0);
        let raw = std::fs::read_to_string(&target).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            v["mcpServers"]["diting"]["command"],
            "/usr/local/bin/diting"
        );
        assert_eq!(v["mcpServers"]["diting"]["args"], json!(["mcp"]));
    }
}
