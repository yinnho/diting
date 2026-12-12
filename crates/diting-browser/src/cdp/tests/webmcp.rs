//! The `WebMCP` domain: tools registered in the page are told to the
//! sessions that enabled it, and `invokeTool` / `cancelInvocation` drive
//! invocations whose steps come back as events.

use super::*;

const WAIT: Duration = Duration::from_secs(10);

async fn tool_page() -> (Client, String, String) {
    let site = axum::Router::new().route(
        "/",
        axum::routing::get(|| async {
            axum::response::Html("<!doctype html><html><body>mcp</body></html>")
        }),
    );
    let (mut client, addr) = connect(site).await;
    let session = page_at(&mut client, 1, &format!("http://{addr}/")).await;
    (client, session, addr.to_string())
}

/// The first event named `method` that has arrived or arrives in time.
async fn event_named(client: &mut Client, method: &str) -> Value {
    let events = client.events_until(method, WAIT).await;
    let last = events.last().cloned().unwrap_or(Value::Null);
    assert_eq!(last["method"], method, "no {method}: {events:?}");
    last
}

const REGISTER_ECHO: &str = r#"
  document.modelContext.registerTool({
    name: 'echo', description: 'Echo the input', title: 'Echo',
    inputSchema: { type: 'object', properties: { text: { type: 'string' } } },
    annotations: { readOnlyHint: true },
    execute: async (input) => ({ echoed: input.text }),
  });
  'registered'
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enable_replays_registered_tools_and_follows_changes() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, session, _) = tool_page().await;
    client.eval(REGISTER_ECHO, &session).await;
    // Let the registration settle before the domain is switched on.
    let present = client
        .eval(
            "document.modelContext.getTools().then(t => t.map(x => x.name).join())",
            &session,
        )
        .await;
    let _ = present;
    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    let added = event_named(&mut client, "WebMCP.toolsAdded").await;
    let tool = &added["params"]["tools"][0];
    assert_eq!(tool["name"], "echo");
    assert_eq!(tool["description"], "Echo the input");
    assert_eq!(tool["title"], "Echo");
    assert_eq!(tool["inputSchema"]["type"], "object");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert!(tool["frameId"].as_str().is_some_and(|f| !f.is_empty()));

    client
        .eval(
            "globalThis.ac = new AbortController();\
             document.modelContext.registerTool({ name: 'later', description: 'd', \
               execute: async () => 'x' }, { signal: ac.signal }); 1",
            &session,
        )
        .await;
    let added = event_named(&mut client, "WebMCP.toolsAdded").await;
    assert_eq!(added["params"]["tools"][0]["name"], "later");
    client.eval("ac.abort(); 1", &session).await;
    let removed = event_named(&mut client, "WebMCP.toolsRemoved").await;
    assert_eq!(removed["params"]["tools"][0]["name"], "later");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invoke_tool_reports_invoked_and_responded() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, session, _) = tool_page().await;
    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    client.eval(REGISTER_ECHO, &session).await;
    let added = event_named(&mut client, "WebMCP.toolsAdded").await;
    let frame = added["params"]["tools"][0]["frameId"].clone();

    let reply = client
        .run(
            "WebMCP.invokeTool",
            json!({ "frameId": frame, "toolName": "echo", "input": { "text": "hi" } }),
            Some(&session),
        )
        .await;
    let invocation = reply["invocationId"].as_str().expect("invocation id");
    let invoked = event_named(&mut client, "WebMCP.toolInvoked").await;
    assert_eq!(invoked["params"]["invocationId"], invocation);
    assert_eq!(invoked["params"]["toolName"], "echo");
    assert_eq!(invoked["params"]["input"]["text"], "hi");
    assert_eq!(invoked["params"]["frameId"], frame);
    let responded = event_named(&mut client, "WebMCP.toolResponded").await;
    assert_eq!(responded["params"]["invocationId"], invocation);
    assert_eq!(responded["params"]["status"], "Completed");
    let output: Value =
        serde_json::from_str(responded["params"]["output"].as_str().unwrap()).unwrap();
    assert_eq!(output["echoed"], "hi");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn page_initiated_and_failing_invocations_are_reported() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, session, _) = tool_page().await;
    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    client
        .eval(
            "document.modelContext.registerTool({ name: 'boom', description: 'd', \
               execute: async () => { throw new Error('no'); } }); 1",
            &session,
        )
        .await;
    let added = event_named(&mut client, "WebMCP.toolsAdded").await;
    let frame = added["params"]["tools"][0]["frameId"].clone();
    let reply = client
        .run(
            "WebMCP.invokeTool",
            json!({ "frameId": frame, "toolName": "boom" }),
            Some(&session),
        )
        .await;
    let invocation = reply["invocationId"].clone();
    let responded = event_named(&mut client, "WebMCP.toolResponded").await;
    assert_eq!(responded["params"]["invocationId"], invocation);
    assert_eq!(responded["params"]["status"], "Error");
    assert!(responded["params"]["errorText"].is_string());

    // The page's own executeTool call is told the same way.
    client
        .eval(
            "document.modelContext.getTools().then(ts => \
               document.modelContext.executeTool(ts[0], {})).catch(() => 0); 1",
            &session,
        )
        .await;
    let invoked = event_named(&mut client, "WebMCP.toolInvoked").await;
    assert_eq!(invoked["params"]["toolName"], "boom");
    let responded = event_named(&mut client, "WebMCP.toolResponded").await;
    assert_eq!(responded["params"]["status"], "Error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_invocation_aborts_the_tool() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, session, _) = tool_page().await;
    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    client
        .eval(
            "globalThis.aborted = false;\
             document.modelContext.registerTool({ name: 'slow', description: 'd', \
               execute: (_i, { signal }) => new Promise((res) => { \
                 signal.addEventListener('abort', () => { globalThis.aborted = true; }); }) }); 1",
            &session,
        )
        .await;
    let added = event_named(&mut client, "WebMCP.toolsAdded").await;
    let frame = added["params"]["tools"][0]["frameId"].clone();
    let reply = client
        .run(
            "WebMCP.invokeTool",
            json!({ "frameId": frame, "toolName": "slow" }),
            Some(&session),
        )
        .await;
    let invocation = reply["invocationId"].clone();
    event_named(&mut client, "WebMCP.toolInvoked").await;
    client
        .run(
            "WebMCP.cancelInvocation",
            json!({ "invocationId": invocation }),
            Some(&session),
        )
        .await;
    let responded = event_named(&mut client, "WebMCP.toolResponded").await;
    assert_eq!(responded["params"]["invocationId"], invocation);
    assert_eq!(responded["params"]["status"], "Canceled");
    // The tool's own signal fires from a task after the cancel.
    let mut aborted = Value::Null;
    for _ in 0..40 {
        aborted = client.eval("globalThis.aborted", &session).await;
        if aborted == json!(true) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(aborted, json!(true));
    // A finished invocation is no longer cancelable.
    let msg = client
        .refusal(
            "WebMCP.cancelInvocation",
            json!({ "invocationId": invocation }),
            Some(&session),
        )
        .await;
    assert!(msg.contains("No such invocation"), "{msg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_follow_the_session_enable_flag_and_bad_calls_are_refused() {
    let _net = crate::server::test_util::net_env_guard();
    let (mut client, session, _) = tool_page().await;
    // Not enabled: tools register and nobody is told.
    client.eval(REGISTER_ECHO, &session).await;
    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    event_named(&mut client, "WebMCP.toolsAdded").await;
    client
        .run("WebMCP.disable", json!({}), Some(&session))
        .await;
    client
        .eval(
            "document.modelContext.registerTool({ name: 'quiet', description: 'd', \
               execute: async () => 1 }); 1",
            &session,
        )
        .await;
    client.eval("1", &session).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    client.eval("1", &session).await;
    assert!(
        !client
            .events
            .iter()
            .any(|e| e["method"] == "WebMCP.toolsAdded"
                && e["params"]["tools"][0]["name"] == "quiet"),
        "{:?}",
        client.events
    );

    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    // A change the page made while off may still be draining when the
    // domain comes back on; the replay is the event that lists both tools.
    let mut replay = event_named(&mut client, "WebMCP.toolsAdded").await;
    while replay["params"]["tools"].as_array().unwrap().len() < 2 {
        replay = event_named(&mut client, "WebMCP.toolsAdded").await;
    }
    assert_eq!(replay["params"]["tools"].as_array().unwrap().len(), 2);

    let msg = client
        .refusal(
            "WebMCP.invokeTool",
            json!({ "frameId": "nope", "toolName": "echo" }),
            Some(&session),
        )
        .await;
    assert!(msg.contains("No tool named echo"), "{msg}");
    client
        .invalid(
            "WebMCP.invokeTool",
            json!({ "toolName": "echo" }),
            Some(&session),
        )
        .await;
    client
        .invalid("WebMCP.cancelInvocation", json!({}), Some(&session))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declarative_form_tools_discovered_before_and_after_enable() {
    let _net = crate::server::test_util::net_env_guard();
    let html = r#"<!doctype html><html><body>
      <form id="f" toolname="lookup_sku" tooldescription="Lookup SKU stock" toolautosubmit>
        <label>SKU <input name="sku" required></label>
        <button type="submit">Go</button>
      </form>
      <script>
        document.getElementById('f').addEventListener('submit', (ev) => {
          ev.preventDefault();
          if (ev.agentInvoked) {
            const sku = new FormData(ev.target).get('sku');
            ev.respondWith(Promise.resolve({ sku, stock: 17 }));
          }
        });
      </script>
    </body></html>"#;
    let site = axum::Router::new().route(
        "/",
        axum::routing::get(move || async move { axum::response::Html(html) }),
    );
    let (mut client, addr) = connect(site).await;
    let url = format!("http://{addr}/");

    // Case 1: Page.navigate first (zero document.modelContext access), then WebMCP.enable.
    let session = page_at(&mut client, 1, &url).await;
    client.run("WebMCP.enable", json!({}), Some(&session)).await;
    let added = event_named(&mut client, "WebMCP.toolsAdded").await;
    let tool = &added["params"]["tools"][0];
    assert_eq!(tool["name"], "lookup_sku");
    assert_eq!(tool["inputSchema"]["required"], json!(["sku"]));
    let frame = tool["frameId"].clone();

    let reply = client
        .run(
            "WebMCP.invokeTool",
            json!({ "frameId": frame, "toolName": "lookup_sku", "input": { "sku": "GPU-H200" } }),
            Some(&session),
        )
        .await;
    let inv_id = reply["invocationId"].as_str().unwrap();
    let responded = event_named(&mut client, "WebMCP.toolResponded").await;
    assert_eq!(responded["params"]["invocationId"], inv_id);
    assert_eq!(responded["params"]["status"], "Completed");
    let out: Value = serde_json::from_str(responded["params"]["output"].as_str().unwrap()).unwrap();
    assert_eq!(out, json!({ "sku": "GPU-H200", "stock": 17 }));

    // Case 2: WebMCP.enable already active BEFORE Page.navigate to a fresh declarative page.
    client.events.clear();
    client
        .run("Page.navigate", json!({ "url": url }), Some(&session))
        .await;
    let added_after_nav = event_named(&mut client, "WebMCP.toolsAdded").await;
    assert_eq!(added_after_nav["params"]["tools"][0]["name"], "lookup_sku");
}
