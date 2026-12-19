//! API integration tests — in-memory store, mock hub/archon, no real network.

use axum::routing::{get, post};
use nexus_server::{build_router, init_state, Config, ConnectorCfg};
use axum::Json;
use serde_json::{json, Value};
use std::path::PathBuf;

fn test_config(dir: &std::path::Path) -> Config {
    Config {
        db_path: dir.join("test.db"),
        web_dist: None,
        port: 0,
        config_path: Some(dir.join("config.json")),
        connectors: ConnectorCfg {
            hub_url: "http://127.0.0.1:1".into(), // nothing listens here
            hub_token: None,
            flowsint_url: None,
            openplanter_bin: None,
            workspaces: dir.join("workspaces"),
            archon_url: "http://127.0.0.1:1".into(),
            laya_url: None,
            jev_url: "https://api.typesafe.invalid".into(),
            jev_api_key: None, // force heuristic engine in tests
            laya_log: Some(dir.join("laya-decisions.jsonl")),
            glm_api_key: None,
            glm_api_base: "http://127.0.0.1:1".into(),
            glm_model: "test-model".into(),
            glm_local_model: "test-local".into(),
            glm_reasoning_effort: "high".into(),
            hibp_api_key: None,
        },
    }
}

async fn spawn_app(cfg: Config) -> String {
    let state = init_state(cfg).await;
    let router = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .unwrap();
    });
    format!("http://{addr}")
}

async fn api(base: &str, method: &str, path: &str, body: Option<Value>) -> Value {
    let client = reqwest::Client::new();
    let url = format!("{base}{path}");
    let mut req = match method {
        "POST" => client.post(&url),
        "PATCH" => client.patch(&url),
        "DELETE" => client.delete(&url),
        _ => client.get(&url),
    };
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await.expect("request failed");
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let mut v: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({"raw": text}));
    if let Some(obj) = v.as_object_mut() {
        obj.insert("_status".into(), json!(status.as_u16()));
    }
    v
}

async fn api_text(base: &str, path: &str) -> (u16, String, Option<String>) {
    let resp = reqwest::Client::new()
        .get(format!("{base}{path}"))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let ctype = resp
        .headers()
        .get("content-type")
        .and_then(|c| c.to_str().ok())
        .map(String::from);
    (status, resp.text().await.unwrap_or_default(), ctype)
}

fn tempdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "nexus-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ──────────────────────────────────────────────────────── mock services ──


async fn spawn_mock_hub() -> String {
    async fn health() -> &'static str {
        "ok"
    }
    async fn scan(Json(body): Json<Value>) -> (axum::http::StatusCode, Json<Value>) {
        // verify the fixed payload shape: multi + value object keyed by kind
        assert_eq!(body.get("type").and_then(|t| t.as_str()), Some("multi"), "body: {body}");
        let value = body.get("value").cloned().unwrap_or_default();
        assert!(value.get("username").is_some(), "value must be an object: {value}");
        (axum::http::StatusCode::ACCEPTED, Json::<Value>(json!({"job_id": "j_test"})))
    }
    async fn job() -> Json<Value> {
        Json(json!({
            "id": "j_test",
            "status": "done",
            "results": [
                {"qtype": "username", "tool": "sherlock", "status": "ok",
                 "found": [
                    {"site": "GitHub", "url": "https://github.com/janedoe"},
                    {"site": "Reddit", "url": "https://www.reddit.com/user/janedoe"}
                 ]},
                {"qtype": "username", "tool": "maigret", "status": "ok", "found": []}
            ]
        }))
    }
    let app = axum::Router::new()
        .route("/api/health", get(health))
        .route("/api/scan", post(scan))
        .route("/api/jobs/j_test", get(job));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

async fn spawn_mock_archon() -> String {
    async fn sandboxes() -> Json<Value> {
        Json(json!([{"id": "sb_1", "name": "canon", "library_id": "canon"}]))
    }
    async fn ask(Json(body): Json<Value>) -> Json<Value> {
        Json(json!({
            "answer": format!("Canon says: {}", body.get("question").and_then(|q| q.as_str()).unwrap_or("")),
            "citations": [{"source": "canon/entries/x.md"}],
            "libraries_searched": ["canon"],
            "backend": "test",
            "found": true
        }))
    }
    let app = axum::Router::new()
        .route("/api/sandboxes", get(sandboxes).post(post_sandbox))
        .route("/api/ask", axum::routing::post(ask));
    async fn post_sandbox(Json(_): Json<Value>) -> (axum::http::StatusCode, Json<Value>) {
        (
            axum::http::StatusCode::CREATED,
            Json::<Value>(json!({"id": "sb_new", "name": "nexus-test"})),
        )
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

// ────────────────────────────────────────────────────────────────── tests ──

#[tokio::test]
async fn t01_health_has_connector_map() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let v = api(&base, "GET", "/api/health", None).await;
    assert_eq!(v["_status"], 200);
    assert_eq!(v["ok"], true);
    let connectors = v["connectors"].as_object().expect("connectors map");
    for name in ["hub", "flowsint", "openplanter", "archon", "laya", "jev"] {
        assert!(connectors.contains_key(name), "missing connector {name}");
    }
}

#[tokio::test]
async fn t02_case_crud_roundtrip() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let created = api(
        &base, "POST", "/api/cases",
        Some(json!({"name": "Case 41", "notes": "test", "tags": ["osint"]})),
    ).await;
    assert_eq!(created["_status"], 201);
    let id = created["case"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["case"]["name"], "Case 41");

    let listed = api(&base, "GET", "/api/cases", None).await;
    assert_eq!(listed["cases"].as_array().unwrap().len(), 1);

    let patched = api(&base, "PATCH", &format!("/api/cases/{id}"), Some(json!({"status": "archived"}))).await;
    assert_eq!(patched["case"]["status"], "archived");

    let got = api(&base, "GET", &format!("/api/cases/{id}"), None).await;
    assert_eq!(got["stats"]["entities"], 0);

    let deleted = api(&base, "DELETE", &format!("/api/cases/{id}"), None).await;
    assert_eq!(deleted["ok"], true);
}

#[tokio::test]
async fn t03_entity_add_dedup() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "dedup"}))).await;
    let id = case["case"]["id"].as_str().unwrap();

    let e1 = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "email", "label": "Jane@Example.com"}))).await;
    assert_eq!(e1["deduplicated"], false);

    let e2 = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "email", "label": "jane@example.com"}))).await;
    assert_eq!(e2["deduplicated"], true, "same normalized email should dedup");
    assert_eq!(e1["entity"]["id"], e2["entity"]["id"]);

    let bad = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "wibble", "label": "x"}))).await;
    assert_eq!(bad["_status"], 400);
}

#[tokio::test]
async fn t04_graph_analysis_maps() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "graph"}))).await;
    let id = case["case"]["id"].as_str().unwrap();
    let a = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "person", "label": "Jane"}))).await;
    let b = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "janedoe"}))).await;
    let (aid, bid) = (a["entity"]["id"].as_str().unwrap().to_string(), b["entity"]["id"].as_str().unwrap().to_string());

    let rel = api(&base, "POST", "/api/relations",
        Some(json!({"case_id": id, "src": aid, "dst": bid, "rel": "uses", "source": "test"}))).await;
    assert_eq!(rel["_status"], 201, "relation: {rel}");

    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    assert_eq!(g["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(g["edges"].as_array().unwrap().len(), 1);
    assert!(g["analysis"]["pagerank"].as_object().is_some());
    assert!(g["analysis"]["degree"].as_object().is_some());

    // shortest path a → b is direct
    let p = api(&base, "GET",
        &format!("/api/cases/{id}/path?a={aid}&b={bid}"), None).await;
    assert_eq!(p["path"].as_array().map(|a| a.len()), Some(2));
}

#[tokio::test]
async fn t05_doc_patch_render_roundtrip() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "docs"}))).await;
    let id = case["case"]["id"].as_str().unwrap();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "person", "label": "Jane"}))).await;
    let eid = e["entity"]["id"].as_str().unwrap();

    // render seeds skeleton
    let rendered = api(&base, "POST", &format!("/api/entities/{eid}/doc/render"), None).await;
    let doc = rendered["doc"].as_str().unwrap();
    assert!(doc.contains("# Jane"), "skeleton H1: {doc}");

    // human prose under Summary + Open questions survives re-render
    let patched = api(&base, "PATCH", &format!("/api/entities/{eid}/doc"),
        Some(json!({"markdown": "# Jane\n\n## Summary\n\nShe is a test subject.\n\n## Open questions\n\nWho is Jane really?\n\n## Connections\n\n(stale)\n"}))).await;
    assert_eq!(patched["_status"], 200);
    let rerendered = api(&base, "POST", &format!("/api/entities/{eid}/doc/render"), None).await;
    let doc2 = rerendered["doc"].as_str().unwrap();
    assert!(doc2.contains("She is a test subject."), "Summary prose preserved: {doc2}");
    assert!(doc2.contains("Who is Jane really?"), "Open questions preserved");
}

#[tokio::test]
async fn t06_dossier_markdown() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "Dossier Target"}))).await;
    let id = case["case"]["id"].as_str().unwrap();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "targetuser"}))).await;
    let eid = e["entity"]["id"].as_str().unwrap();
    api(&base, "POST", "/api/evidence",
        Some(json!({"case_id": id, "subject": eid, "kind": "manual",
                    "title": "note", "url": "https://example.com/x"}))).await;

    let (status, body, ctype) = api_text(&base, &format!("/api/cases/{id}/dossier.md")).await;
    assert_eq!(status, 200);
    assert!(ctype.unwrap().starts_with("text/markdown"));
    assert!(body.contains("Dossier Target"), "has case name");
    assert!(body.contains("## Evidence appendix"), "has evidence appendix");
    assert!(body.contains("## Key entities"));

    let (status2, brief, _) = api_text(&base, &format!("/api/cases/{id}/brief.md")).await;
    assert_eq!(status2, 200);
    assert!(brief.contains("## Claim ledger"), "brief has claim ledger");
}

#[tokio::test]
async fn t07_admin_config_redacts_secrets() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let v = api(&base, "POST", "/api/admin/config",
        Some(json!({"jev_api_key": "super-secret-key", "hub_token": "hub-secret", "hub_url": "http://127.0.0.1:9999"}))).await;
    assert_eq!(v["ok"], true);
    let text = serde_json::to_string(&v).unwrap();
    assert!(!text.contains("super-secret-key"), "jev key must be redacted");
    assert!(!text.contains("hub-secret"), "hub token must be redacted");
    assert_eq!(v["config"]["hub_url"], "http://127.0.0.1:9999");
    // persisted overlay file exists with 0600-ish content
    assert!(dir.join("config.json").exists(), "overlay persisted");
}

#[tokio::test]
async fn t08_hub_scan_end_to_end_with_mock() {
    let dir = tempdir();
    let hub = spawn_mock_hub().await;
    let mut cfg = test_config(&dir);
    cfg.connectors.hub_url = hub;
    let base = spawn_app(cfg).await;

    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "scan case"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "janedoe"}))).await;
    let eid = e["entity"]["id"].as_str().unwrap().to_string();

    let task = api(&base, "POST", &format!("/api/cases/{id}/tasks"),
        Some(json!({"kind": "hub_scan", "target": eid}))).await;
    assert_eq!(task["_status"], 202, "task: {task}");
    let tid = task["task"]["id"].as_str().unwrap().to_string();

    // poll to completion
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut done = false;
    while std::time::Instant::now() < deadline {
        let t = api(&base, "GET", &format!("/api/tasks/{tid}"), None).await;
        if t["task"]["status"] == "done" || t["task"]["status"] == "error" {
            assert_eq!(t["task"]["status"], "done", "task failed: {t}");
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    assert!(done, "task did not finish in time");

    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let nodes = g["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 3, "target + 2 hits: {nodes:?}");
    let ingested = api(&base, "GET", &format!("/api/tasks/{tid}"), None).await;
    assert_eq!(ingested["task"]["ingested"]["entities"], 2);
    assert_eq!(ingested["task"]["ingested"]["relations"], 2);
    assert_eq!(ingested["task"]["ingested"]["evidence"], 2);
}

#[tokio::test]
async fn t09_triage_heuristic_without_remote_engines() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "triage"}))).await;
    let id = case["case"]["id"].as_str().unwrap();
    api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "person", "label": "Very Important Person"}))).await;

    let t = api(&base, "POST", "/api/triage", Some(json!({"case_id": id}))).await;
    assert_eq!(t["_status"], 200);
    assert_eq!(t["engine"], "heuristic", "no jev key, no laya → heuristic");
    assert!(!t["ranked"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn t10_archon_ask_attaches_evidence() {
    let dir = tempdir();
    let archon = spawn_mock_archon().await;
    let mut cfg = test_config(&dir);
    cfg.connectors.archon_url = archon;
    let base = spawn_app(cfg).await;

    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "grounded"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();

    let status = api(&base, "GET", "/api/archon/status", None).await;
    assert_eq!(status["up"], true);

    let ans = api(&base, "POST", "/api/archon/ask",
        Some(json!({"question": "who is jane?", "case_id": id}))).await;
    assert_eq!(ans["ok"], true);
    assert!(ans["answer"].as_str().unwrap().contains("who is jane?"));
    assert_eq!(ans["citations"].as_array().unwrap().len(), 1);
    assert!(ans["evidence_id"].is_string(), "evidence attached");

    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    assert!(g["nodes"].as_array().unwrap().iter().any(|n| n["label"].as_str().unwrap_or("").starts_with("Archon:")));
}

#[tokio::test]
async fn t11_unknown_route_is_json_error() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let v = api(&base, "GET", "/api/cases/c_nope", None).await;
    assert_eq!(v["_status"], 404);
    assert!(v["error"].as_str().is_some());
}

#[tokio::test]
async fn t12_stats_summary_and_recent_gate() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    // generate usage: a case + an entity
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "stats case"}))).await;
    let id = case["case"]["id"].as_str().unwrap();
    api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "fivelidz"}))).await;

    // usage stats are operator-only — locked on tokenless instances
    let s = api(&base, "GET", "/api/stats/summary", None).await;
    assert!(s["_status"].as_u64().unwrap() >= 400, "summary must never be public");
    let r = api(&base, "GET", "/api/stats/recent", None).await;
    assert!(r["_status"].as_u64().unwrap() >= 400, "tokenless feed must be locked");
}

#[tokio::test]
async fn t13_person_sweep_derives_handles_and_sweeps() {
    let dir = tempdir();
    let hub = spawn_mock_hub().await;
    let mut cfg = test_config(&dir);
    cfg.connectors.hub_url = hub;
    let base = spawn_app(cfg).await;

    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "sweep case"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let p = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "person", "label": "Jane Doe"}))).await;
    let pid = p["entity"]["id"].as_str().unwrap().to_string();

    let t = api(&base, "POST", &format!("/api/cases/{id}/tasks"),
        Some(json!({"kind": "person_sweep", "target": pid}))).await;
    let tid = t["task"]["id"].as_str().unwrap().to_string();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let st = api(&base, "GET", &format!("/api/tasks/{tid}"), None).await;
        let status = st["task"]["status"].as_str().unwrap().to_string();
        if status == "done" || status == "error" {
            assert_eq!(status, "done", "sweep failed: {st}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "sweep timeout");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }

    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let nodes = g["nodes"].as_array().unwrap();
    // derived candidate handles exist with sweep provenance
    let cands: Vec<&Value> = nodes.iter().filter(|n| {
        n["data"]["method"] == "person_sweep"
    }).collect();
    assert!(!cands.is_empty(), "no derived candidates: {nodes:?}");
    assert!(cands.iter().any(|n| n["label"] == "jane.doe"), "expected jane.doe candidate");
    // person --uses--> candidate relations exist
    let edges = g["edges"].as_array().unwrap();
    assert!(edges.iter().any(|e| e["src"] == pid && e["rel"] == "uses"
        && cands.iter().any(|c| c["id"] == e["dst"])));
    // hub hits land as profile entities, one per (handle, platform), joined
    // to their candidate by has_profile — never as site-named username nodes
    let hits = nodes.iter().filter(|n| n["etype"] == "social_profile"
        && n["data"]["url"].is_string()).count();
    assert!(hits >= 2, "expected ingested profiles under candidates, got {hits}");
    assert!(
        edges.iter().any(|e| e["rel"] == "has_profile"
            && cands.iter().any(|c| c["id"] == e["src"])),
        "candidate —has_profile→ profile edges missing: {edges:?}"
    );
    assert!(
        !nodes.iter().any(|n| n["etype"] == "username" && n["data"]["url"].is_string()),
        "hits must not be modelled as username entities labelled by site"
    );
}

#[tokio::test]
async fn t14_coverage_matrix_reports_platform_state() {
    let dir = tempdir();
    let hub = spawn_mock_hub().await;
    let mut cfg = test_config(&dir);
    cfg.connectors.hub_url = hub;
    let base = spawn_app(cfg).await;

    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "coverage"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "janedoe"}))).await;
    let eid = e["entity"]["id"].as_str().unwrap().to_string();

    // no scan yet → nothing checked
    let cov = api(&base, "GET", &format!("/api/cases/{id}/coverage/{eid}"), None).await;
    assert_eq!(cov["_status"], 200);
    let platforms = cov["platforms"].as_array().unwrap();
    assert!(platforms.len() >= 40, "curated checklist should have ~45 platforms");
    assert!(platforms.iter().all(|p| p["checked"] == false));

    // run the mock hub scan (2 hits incl. GitHub) → GitHub checked+hit
    let t = api(&base, "POST", &format!("/api/cases/{id}/tasks"),
        Some(json!({"kind": "hub_scan", "target": eid}))).await;
    let tid = t["task"]["id"].as_str().unwrap().to_string();
    for _ in 0..60 {
        let st = api(&base, "GET", &format!("/api/tasks/{tid}"), None).await;
        if st["task"]["status"] == "done" { break; }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    let cov = api(&base, "GET", &format!("/api/cases/{id}/coverage/{eid}"), None).await;
    let gh = cov["platforms"].as_array().unwrap().iter()
        .find(|p| p["platform"] == "GitHub").expect("GitHub in checklist");
    assert_eq!(gh["checked"], true, "hub scan ran → sherlock covers GitHub");
    assert_eq!(gh["hit"], true, "mock returns a GitHub hit");
    assert!(cov["coverage_pct"].as_f64().unwrap() > 0.0);
}

#[tokio::test]
async fn t15_batch_intake_queues_and_caps() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "batch"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();

    let csv = "Jane Smith\nJohn Doe\nbob@example.com";
    let b = api(&base, "POST", &format!("/api/cases/{id}/batch"),
        Some(json!({"csv": csv, "sweep": false}))).await;
    assert_eq!(b["_status"], 200);
    let rows = b["rows"].as_array().unwrap();
    assert_eq!(b["queued"].as_u64().unwrap(), 3, "queued is a count: {b}");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["label"], "Jane Smith");
    assert!(rows[0]["task_id"].is_null(), "sweep:false queues no task");
    assert_eq!(rows[2]["etype"], "email");

    // 30 rows → capped at 25
    let big: String = (0..30).map(|i| format!("Person {i}\n")).collect();
    let b2 = api(&base, "POST", &format!("/api/cases/{id}/batch"),
        Some(json!({"csv": big, "sweep": false}))).await;
    assert_eq!(b2["queued"].as_u64().unwrap(), 25);
    assert_eq!(b2["rows"].as_array().unwrap().len(), 25);
    assert!(b2["skipped"].as_i64().unwrap() >= 5);
}

#[tokio::test]
async fn t16_monitors_crud() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "monitored"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "person", "label": "Watched Person"}))).await;
    let pid = e["entity"]["id"].as_str().unwrap().to_string();

    let m = api(&base, "POST", &format!("/api/cases/{id}/monitors"),
        Some(json!({"entity_id": pid, "kind": "person_sweep", "interval_hours": 24}))).await;
    assert_eq!(m["_status"], 201);
    let mid = m["monitor"]["id"].as_str().unwrap().to_string();

    let list = api(&base, "GET", &format!("/api/cases/{id}/monitors"), None).await;
    assert_eq!(list["monitors"].as_array().unwrap().len(), 1);

    let d = api(&base, "DELETE", &format!("/api/monitors/{mid}"), None).await;
    assert_eq!(d["ok"], true);
    let list2 = api(&base, "GET", &format!("/api/cases/{id}/monitors"), None).await;
    assert_eq!(list2["monitors"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn t17_dossier_csv_export() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "csv case"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "janedoe"}))).await;
    let _ = e;

    let resp = reqwest::Client::new()
        .get(format!("{base}/api/cases/{id}/dossier.csv"))
        .send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(body.starts_with("type,id,label,etype,"));
    assert!(body.contains("janedoe"));
}

// ─────────────────────────────────────────────── intake, model, privacy ──

#[tokio::test]
async fn t16_intake_links_identifiers_to_the_person() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "intake"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();

    let r = api(&base, "POST", &format!("/api/cases/{id}/intake"), Some(json!({
        "name": "Jane Doe", "aliases": ["J Doe"],
        "usernames": ["janedoe", "@jane_doe"],
        "emails": ["Jane@Example.com"], "phones": ["+61400000001"],
        "location": "Sydney", "notes": "test subject",
    }))).await;
    assert_eq!(r["_status"], 201, "{r}");
    let pid = r["person"]["id"].as_str().unwrap().to_string();

    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let nodes = g["nodes"].as_array().unwrap();
    let edges = g["edges"].as_array().unwrap();
    let by_label = |l: &str| nodes.iter().find(|n| n["label"] == l).unwrap_or_else(|| panic!("missing {l}: {nodes:?}"));
    assert_eq!(by_label("Jane Doe")["id"], pid);
    assert_eq!(by_label("Jane Doe")["data"]["location"], "Sydney");
    // '@' stripped, email lowercased
    assert_eq!(by_label("jane_doe")["etype"], "username");
    assert_eq!(by_label("jane@example.com")["etype"], "email");
    // the alias hangs off the person as an alias…
    let alias = by_label("J Doe");
    assert!(edges.iter().any(|ed| ed["src"] == alias["id"] && ed["dst"] == pid && ed["rel"] == "same_as"), "{edges:?}");
    // …every identifier with analyst confidence
    for label in ["janedoe", "jane_doe", "jane@example.com", "+61400000001"] {
        let ent = by_label(label);
        let edge = edges.iter().find(|ed| ed["src"] == pid && ed["dst"] == ent["id"] && ed["rel"] == "uses")
            .unwrap_or_else(|| panic!("no person→{label} edge: {edges:?}"));
        assert!((edge["confidence"].as_f64().unwrap() - 0.9).abs() < 1e-9, "{label}");
    }
    assert_eq!(by_label("janedoe")["data"]["origin"], "provided");
    // intake is idempotent on re-submit: same person, no duplicate handles
    let again = api(&base, "POST", &format!("/api/cases/{id}/intake"), Some(json!({
        "name": "jane doe", "usernames": ["janedoe"],
    }))).await;
    assert_eq!(again["person"]["id"], pid);
    let g2 = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    assert_eq!(g2["nodes"].as_array().unwrap().len(), nodes.len(), "re-intake must dedup");
    // nothing needs to be empty
    let bad = api(&base, "POST", &format!("/api/cases/{id}/intake"), Some(json!({"location": "x"}))).await;
    assert_eq!(bad["_status"], 400);
}

#[tokio::test]
async fn t17_profiles_are_per_handle_and_platform() {
    // the defect this guards: hits used to be one entity per SITE, so every
    // candidate's "GitHub" collapsed into one node that falsely linked them
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "model"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();

    let snapshot = json!({
        "id": "j_two", "status": "done",
        "value": {"username": "annsmith"},
        "results": [
            {"qtype": "username", "qvalue": "annsmith", "tool": "sherlock", "status": "done",
             "found": [{"site": "GitHub", "url": "https://www.github.com/annsmith"},
                       {"site": "7Cups", "url": "https://www.7cups.com/@annsmith"}]},
            {"qtype": "username", "qvalue": "annsmith", "tool": "maigret", "status": "done",
             "found": [{"site": "GitHub", "url": "https://github.com/annsmith"}]}
        ],
        "hits": [
            {"qtype": "username", "qvalue": "annsmith", "site": "GitHub", "url": "https://github.com/annsmith",
             "host": "github.com", "platform": "github.com", "handle": "annsmith",
             "tools": ["sherlock", "maigret"], "tier": "verified", "score": 90},
            {"qtype": "username", "qvalue": "annsmith", "site": "7Cups", "url": "https://www.7cups.com/@annsmith",
             "host": "7cups.com", "platform": "7cups.com", "handle": "annsmith",
             "tools": ["sherlock"], "tier": "filtered", "score": 0, "soft": true}
        ]
    });
    let r = api(&base, "POST", &format!("/api/cases/{id}/hub_import"), Some(json!({"snapshot": snapshot}))).await;
    assert_eq!(r["_status"], 200, "{r}");

    // second handle, same platform, different person's account
    let snapshot2 = json!({
        "id": "j_b", "status": "done",
        "value": {"username": "bsmith"},
        "results": [{"qtype": "username", "qvalue": "bsmith", "tool": "sherlock", "status": "done",
             "found": [{"site": "GitHub", "url": "https://github.com/bsmith"}]}]
    });
    api(&base, "POST", &format!("/api/cases/{id}/hub_import"), Some(json!({"snapshot": snapshot2}))).await;

    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let nodes = g["nodes"].as_array().unwrap();
    let edges = g["edges"].as_array().unwrap();
    let ann = nodes.iter().find(|n| n["label"] == "annsmith @ github.com").expect("ann profile");
    let bob = nodes.iter().find(|n| n["label"] == "bsmith @ github.com").expect("bob profile");
    assert_ne!(ann["id"], bob["id"], "two handles' GitHub profiles must be two nodes");
    assert_eq!(ann["data"]["url"], "https://github.com/annsmith");
    assert_eq!(bob["data"]["url"], "https://github.com/bsmith");
    assert_eq!(ann["etype"], "social_profile");
    assert!((ann["confidence"].as_f64().unwrap() - 0.9).abs() < 1e-9, "verified tier → 0.9");
    assert_eq!(ann["data"]["tools"], json!(["sherlock", "maigret"]), "merged across tools");
    // soft-404: evidence on the handle, never a node
    assert!(!nodes.iter().any(|n| n["label"].to_string().contains("7cups")), "{nodes:?}");
    let ann_handle = nodes.iter().find(|n| n["label"] == "annsmith").unwrap();
    let ev = api(&base, "GET", &format!("/api/entities/{}/evidence", ann_handle["id"].as_str().unwrap()), None).await;
    assert!(ev["evidence"].as_array().unwrap().iter().any(|e|
        e["title"].as_str().unwrap_or("").starts_with("soft-404 filtered")), "{ev}");
    // handle —has_profile→ profile
    assert!(edges.iter().any(|e| e["src"] == ann_handle["id"] && e["dst"] == ann["id"] && e["rel"] == "has_profile"), "{edges:?}");
    // no site-named username nodes
    assert!(!nodes.iter().any(|n| n["etype"] == "username" && n["data"]["url"].is_string()), "{nodes:?}");
}

#[tokio::test]
async fn t18_phone_facts_ingest_by_key() {
    // the hub sends {key, value}; the connector used to read {k, v} → nothing landed
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "phone"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let snapshot = json!({
        "id": "j_p", "status": "done",
        "results": [{"qtype": "phone", "qvalue": "+61400000001", "tool": "phoneinfoga", "status": "done", "found": [],
            "info": [{"key": "Country", "value": "AU"}, {"key": "Carrier", "value": "Telstra"},
                     {"key": "search pivot", "url": "https://www.google.com/search?q=%2261400000001%22"}]}]
    });
    let r = api(&base, "POST", &format!("/api/cases/{id}/hub_import"), Some(json!({"snapshot": snapshot}))).await;
    assert_eq!(r["_status"], 200, "{r}");
    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let nodes = g["nodes"].as_array().unwrap();
    let phone = nodes.iter().find(|n| n["etype"] == "phone").expect("phone entity");
    assert_eq!(phone["data"]["Carrier"], "Telstra");
    assert_eq!(phone["data"]["Country"], "AU");
    let ev = api(&base, "GET", &format!("/api/entities/{}/evidence", phone["id"].as_str().unwrap()), None).await;
    let titles: Vec<&str> = ev["evidence"].as_array().unwrap().iter().map(|x| x["title"].as_str().unwrap_or("")).collect();
    assert!(titles.iter().any(|t| t.contains("search pivot")), "pivot kept as evidence: {titles:?}");
}

#[tokio::test]
async fn t19_search_is_private_behind_a_proxy() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "privacy"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let e = api(&base, "POST", &format!("/api/cases/{id}/entities"),
        Some(json!({"etype": "username", "label": "janedoe"}))).await;
    let eid = e["entity"]["id"].as_str().unwrap().to_string();

    let client = reqwest::Client::new();
    let proxied = |method: reqwest::Method, url: String, body: Option<Value>| {
        let client = client.clone();
        async move {
            let mut req = client.request(method, &url).header("cf-connecting-ip", "203.0.113.9");
            if let Some(b) = body { req = req.json(&b); }
            let resp = req.send().await.unwrap();
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            (status, serde_json::from_str::<Value>(&text).unwrap_or(Value::Null))
        }
    };
    // an internet visitor cannot search
    let (status, body) = proxied(
        reqwest::Method::POST, format!("{base}/api/cases/{id}/tasks"),
        Some(json!({"kind": "hub_scan", "target": eid})),
    ).await;
    assert_eq!(status, 401, "search must not be public: {body}");
    assert_eq!(body["code"], "search_private");
    // …nor write anything
    let (status, _) = proxied(reqwest::Method::POST, format!("{base}/api/cases"), Some(json!({"name": "spam"}))).await;
    assert_eq!(status, 401, "anonymous writes must be refused");
    // …but can still look at a curated case
    let (status, _) = proxied(reqwest::Method::GET, format!("{base}/api/cases"), None).await;
    assert_eq!(status, 200, "read-only viewing stays open");
    // a direct local session (no proxy headers, loopback peer) searches freely
    let t = api(&base, "POST", &format!("/api/cases/{id}/tasks"),
        Some(json!({"kind": "hub_scan", "target": eid}))).await;
    assert_eq!(t["_status"], 202, "local search allowed: {t}");
}

#[tokio::test]
async fn t20_intake_with_snapshot_and_run() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    // case + subject in one call; snapshot in hand; run chains link_names
    let r = api(&base, "POST", "/api/intake", Some(json!({
        "subject": {"usernames": ["janedoe"], "hub_snapshot": {
            "id": "lite-1", "status": "done",
            "results": [{"qtype": "username", "qvalue": "janedoe", "tool": "cloudcheck", "status": "done",
                         "found": [{"site": "GitHub", "url": "https://github.com/janedoe"}]}]
        }},
        "run": false,
    }))).await;
    assert_eq!(r["_status"], 201, "{r}");
    let id = r["case"]["id"].as_str().unwrap().to_string();
    assert!(r["person"].is_null(), "no name given → no person yet");
    assert!(r["task_id"].is_null());
    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let nodes = g["nodes"].as_array().unwrap();
    assert!(nodes.iter().any(|n| n["label"] == "janedoe @ github.com"), "{nodes:?}");
    assert_eq!(r["case"]["name"], "janedoe", "case named after the handle");
    // `run` at the top level (where the hub's "Open in NEXUS" sends it) starts the pathway:
    // a lone handle goes handle-first
    let r2 = api(&base, "POST", "/api/intake", Some(json!({
        "subject": {"usernames": ["janedoe"]}, "run": true,
    }))).await;
    assert_eq!(r2["_status"], 201, "{r2}");
    let tid = r2["task_id"].as_str().unwrap_or_default().to_string();
    assert!(!tid.is_empty(), "top-level run must queue the investigation: {r2}");
    let t = api(&base, "GET", &format!("/api/tasks/{tid}"), None).await;
    assert_eq!(t["task"]["kind"], "link_names", "{}", t["task"]);
}

#[tokio::test]
async fn t21_a_page_on_another_site_is_not_a_local_session() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let client = reqwest::Client::new();
    let post = |origin: &'static str, name: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .post(format!("{base}/api/cases"))
                .header("Origin", origin)
                .json(&json!({"name": name}))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    // the browser on this box is a loopback peer too — a page on another site
    // must not ride that trust
    assert_eq!(post("https://evil.example", "drive-by").await, 401, "cross-site write refused");
    assert_eq!(post("http://127.0.0.1:8799", "hub on this box").await, 201, "a loopback page is local");
}

#[tokio::test]
async fn t22_named_hub_job_links_the_person() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "handoff"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    // what "Send to NEXUS" posts when the analyst typed a name next to the handle
    let r = api(&base, "POST", &format!("/api/cases/{id}/hub_import"), Some(json!({
        "snapshot": {
            "id": "j_1", "status": "done", "value": {"username": "janedoe", "name": "Jane Doe"},
            "hits": [{"qtype": "username", "qvalue": "janedoe", "site": "GitHub", "url": "https://github.com/janedoe",
                      "platform": "github.com", "handle": "janedoe", "tools": ["sherlock", "maigret"], "tier": "verified"}],
            "results": [{"qtype": "username", "qvalue": "janedoe", "tool": "sherlock", "status": "done",
                         "found": [{"site": "GitHub", "url": "https://github.com/janedoe"}]}]
        }
    }))).await;
    assert_eq!(r["_status"], 200, "{r}");
    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let by_label = |l: &str| g["nodes"].as_array().unwrap().iter().find(|n| n["label"] == l).cloned().unwrap_or(Value::Null);
    let person = by_label("Jane Doe");
    let handle = by_label("janedoe");
    assert!(!person.is_null() && !handle.is_null(), "person + handle: {}", g["nodes"]);
    let uses = g["edges"].as_array().unwrap().iter().find(|e| e["src"] == person["id"] && e["dst"] == handle["id"]).cloned().expect("person uses handle");
    assert_eq!(uses["rel"], "uses");
    let ent = api(&base, "GET", &format!("/api/entities/{}", handle["id"].as_str().unwrap()), None).await;
    assert_eq!(ent["entity"]["data"]["origin"], "provided", "the analyst supplied it alongside the name");
    assert!(g["nodes"].as_array().unwrap().iter().any(|n| n["label"] == "janedoe @ github.com"));
}

#[tokio::test]
async fn t23_a_page_the_hub_saw_gone_is_not_an_account() {
    let dir = tempdir();
    let base = spawn_app(test_config(&dir)).await;
    let case = api(&base, "POST", "/api/cases", Some(json!({"name": "gone"}))).await;
    let id = case["case"]["id"].as_str().unwrap().to_string();
    let r = api(&base, "POST", &format!("/api/cases/{id}/hub_import"), Some(json!({
        "snapshot": {
            "id": "j_2", "status": "done", "value": {"username": "janedoe"},
            "hits": [
                {"qtype": "username", "qvalue": "janedoe", "site": "GitHub", "url": "https://github.com/janedoe",
                 "platform": "github.com", "handle": "janedoe", "tools": ["sherlock", "maigret"], "tier": "verified",
                 "check": {"state": "confirmed", "status": 200}},
                {"qtype": "username", "qvalue": "janedoe", "site": "Dribbble", "url": "https://dribbble.com/janedoe",
                 "platform": "dribbble.com", "handle": "janedoe", "tools": ["sherlock", "maigret"], "tier": "weak",
                 "check": {"state": "gone", "status": 404}}
            ],
            "results": []
        }
    }))).await;
    assert_eq!(r["_status"], 200, "{r}");
    let g = api(&base, "GET", &format!("/api/cases/{id}/graph"), None).await;
    let labels: Vec<&str> = g["nodes"].as_array().unwrap().iter().map(|n| n["label"].as_str().unwrap_or("")).collect();
    assert!(labels.contains(&"janedoe @ github.com"), "{labels:?}");
    assert!(!labels.iter().any(|l| l.contains("dribbble")), "a 404 page is not an account: {labels:?}");
    let profile = g["nodes"].as_array().unwrap().iter().find(|n| n["label"] == "janedoe @ github.com").cloned().unwrap();
    let ev = api(&base, "GET", &format!("/api/entities/{}/evidence", profile["id"].as_str().unwrap()), None).await;
    let conf = ev["evidence"].as_array().unwrap().iter().map(|x| x["confidence"].as_f64().unwrap_or(0.0)).fold(0.0, f64::max);
    assert!(conf >= 0.85, "a hub-confirmed page is firm evidence: {conf}");
}
