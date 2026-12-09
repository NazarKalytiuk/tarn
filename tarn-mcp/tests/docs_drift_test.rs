//! Every MCP tool the server advertises is documented wherever the
//! tool list is written out by hand, so a new tool cannot ship
//! undocumented.

use std::path::Path;

fn advertised_tools() -> Vec<String> {
    tarn_mcp::protocol::tools_list()["tools"]
        .as_array()
        .expect("tools/list returns a tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a tool has a name").to_owned())
        .collect()
}

/// A repository file as Git stores it: with LF line endings, which Git
/// for Windows turns into CRLF on checkout.
fn repo_file(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn the_server_advertises_fifteen_tools() {
    // The docs say "15 tools"; change them together with this number.
    assert_eq!(advertised_tools().len(), 15);
}

#[test]
fn every_advertised_tool_is_documented() {
    let docs = [
        "README.md",
        "AGENTS.md",
        "docs/MCP_WORKFLOW.md",
        "plugin/skills/tarn-api-testing/references/mcp-integration.md",
        "docs/site/mcp.html",
        "docs/site/reference/mcp-tools.html",
    ];
    let mut missing = Vec::new();
    for doc in docs {
        let text = repo_file(doc);
        for tool in advertised_tools() {
            if !text.contains(&tool) {
                missing.push(format!("{doc}: {tool}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "undocumented MCP tools:\n{}",
        missing.join("\n")
    );
}

const PAGE: &str = "docs/site/reference/mcp-tools.html";

/// The parts of the MCP tools reference page rendered from `tools/list`:
/// `(marker, rendered html)`.
fn generated_sections() -> Vec<(&'static str, String)> {
    let tools = tarn_mcp::protocol::tools_list()["tools"]
        .as_array()
        .expect("tools array")
        .clone();
    let mut body = String::new();
    let mut nav = String::new();
    for tool in &tools {
        let name = tool["name"].as_str().expect("name");
        let anchor = name.replace('_', "-");
        nav.push_str(&format!(
            "              <a class=\"sidebar-link\" href=\"#{anchor}\"><strong>{name}</strong></a>\n"
        ));
        body.push_str(&format!(
            "            <h2 id=\"{anchor}\">{name}</h2>\n            <p>{}</p>\n",
            inline_html(tool["description"].as_str().unwrap_or(""))
        ));
        let schema = &tool["inputSchema"];
        let required: Vec<&str> = schema["required"]
            .as_array()
            .map(|names| names.iter().filter_map(|n| n.as_str()).collect())
            .unwrap_or_default();
        let Some(props) = schema["properties"].as_object().filter(|p| !p.is_empty()) else {
            continue;
        };
        body.push_str(
            "            <div class=\"table-wrap\">\n              <table class=\"table\">\n                <thead>\n                  <tr><th>Parameter</th><th>Type</th><th>Required</th><th>Description</th></tr>\n                </thead>\n                <tbody>\n",
        );
        for (prop, spec) in props {
            let mut description = spec["description"].as_str().unwrap_or("").to_owned();
            if let Some(values) = spec["enum"].as_array() {
                let values: Vec<String> = values
                    .iter()
                    .map(|v| {
                        format!(
                            "`{}`",
                            v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                        )
                    })
                    .collect();
                description = format!("{description} One of {}.", values.join(", "));
            }
            body.push_str(&format!(
                "                  <tr><td><code>{prop}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                type_name(spec),
                if required.contains(&prop.as_str()) { "Yes" } else { "No" },
                inline_html(description.trim()),
            ));
        }
        body.push_str("                </tbody>\n              </table>\n            </div>\n");
    }
    vec![("mcp-tools", body), ("mcp-tools-nav", nav)]
}

/// A property's JSON Schema type, as the page shows it.
fn type_name(spec: &serde_json::Value) -> String {
    match &spec["type"] {
        serde_json::Value::String(t) => t.clone(),
        serde_json::Value::Array(ts) => ts
            .iter()
            .filter_map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(" | "),
        _ => ["oneOf", "anyOf"]
            .iter()
            .find_map(|key| spec[*key].as_array())
            .map(|variants| {
                variants
                    .iter()
                    .map(type_name)
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_else(|| "any".to_owned()),
    }
}

/// Escape `text` for HTML and render its `code` spans.
fn inline_html(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let mut out = String::new();
    for (i, part) in escaped.split('`').enumerate() {
        if i % 2 == 1 {
            out.push_str(&format!("<code>{part}</code>"));
        } else {
            out.push_str(part);
        }
    }
    out
}

/// `page` with each generated section between its markers replaced.
fn with_sections(page: &str, sections: &[(&str, String)]) -> String {
    let mut page = page.to_owned();
    for (marker, html) in sections {
        let start = format!("<!-- generated:{marker}:start -->\n");
        let end = format!("<!-- generated:{marker}:end -->");
        let a = page
            .find(&start)
            .unwrap_or_else(|| panic!("{PAGE} has no {start:?}"))
            + start.len();
        let b = page[a..]
            .find(&end)
            .unwrap_or_else(|| panic!("{PAGE} has no {end:?}"))
            + a;
        // Keep the end marker's indentation.
        let indent_start = page[..b].rfind('\n').map_or(b, |i| i + 1);
        page.replace_range(a..indent_start, html);
    }
    page
}

/// The tool reference is rendered from what the server advertises. Run
/// with `TARN_UPDATE_DOCS=1` to rewrite it after changing a tool.
#[test]
fn the_tools_reference_page_matches_the_server() {
    let current = repo_file(PAGE);
    let expected = with_sections(&current, &generated_sections());
    if std::env::var_os("TARN_UPDATE_DOCS").is_some() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(PAGE);
        std::fs::write(path, &expected).expect("write the tools reference page");
        return;
    }
    assert!(
        current == expected,
        "{PAGE} is out of date with tools/list; rerun this test with TARN_UPDATE_DOCS=1"
    );
}
