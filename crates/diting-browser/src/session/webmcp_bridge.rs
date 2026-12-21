//! Shared WebMCP privileged session bridge used by both the MCP face
//! (`mcp.rs`) and the CDP `WebMCP.*` domain (`cdp/webmcp.rs`).

use serde_json::Value;

use super::{send_command, SessionCommand, SessionError};

/// Hidden privileged WebMCP bridge handle installed on the page realm.
pub(crate) const WEBMCP_HANDLE: &str = "globalThis.__diting_webmcp";

/// Build the privileged JS snippet returning all currently registered WebMCP tools.
pub(crate) fn list_tools_script(include_model_context_fallback: bool) -> String {
    if include_model_context_fallback {
        format!(
            "(async function(){{\
                var h = {WEBMCP_HANDLE};\
                if (h && typeof h.tools === 'function') return h.tools();\
                var mc = document.modelContext;\
                if (mc && typeof mc.getTools === 'function') {{\
                    var list = await mc.getTools();\
                    return Array.from(list || []).map(function(t){{\
                        return {{name:t.name, description:t.description||'', inputSchema:t.inputSchema||{{type:'object'}}}};\
                    }});\
                }}\
                return [];\
            }})()"
        )
    } else {
        format!("(function(){{var h={WEBMCP_HANDLE};return h?h.tools():[];}})()")
    }
}

/// Evaluate a privileged WebMCP listing call on `engine_session`.
pub(crate) async fn list_tools(
    engine_session: &str,
    include_model_context_fallback: bool,
) -> Result<Value, SessionError> {
    let script = list_tools_script(include_model_context_fallback);
    send_command(engine_session, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: Some(5000),
        reply,
    })
    .await
}

/// Invoke a named WebMCP tool on `engine_session` via `document.modelContext.executeTool`.
pub(crate) async fn call_tool(
    engine_session: &str,
    tool_name: &str,
    input: &Value,
    timeout_ms: u64,
) -> Result<Value, SessionError> {
    let tool_lit = serde_json::to_string(tool_name).unwrap_or_else(|_| "\"\"".into());
    let input_lit = serde_json::to_string(input).unwrap_or_else(|_| "{}".into());
    let script = format!(
        "(async function(){{\
            var h = {WEBMCP_HANDLE};\
            if (h && typeof h.tools === 'function') h.tools();\
            var mc = document.modelContext;\
            if (!mc || typeof mc.getTools !== 'function') {{\
                throw new Error('WebMCP is not available on this page');\
            }}\
            var target = {tool_lit};\
            var list = await mc.getTools();\
            var tool = Array.from(list || []).find(function(t){{ return t && t.name === target; }});\
            if (!tool) throw new Error('Unknown WebMCP tool: ' + target);\
            var out = await mc.executeTool(tool, {input_lit});\
            if (typeof out === 'string') {{ try {{ return JSON.parse(out); }} catch (_) {{}} }}\
            return out;\
        }})()"
    );
    send_command(engine_session, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: Some(timeout_ms),
        reply,
    })
    .await
}
