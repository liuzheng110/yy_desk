use app_mcp::server_http::start_gateway;
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::path::Path;

#[tokio::test]
async fn native_route_preserves_names_requires_auth_and_releases_session() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let cfg = dir.path().join("mcp-servers.json");
    std::fs::write(
        &cfg,
        json!({"port":port,"servers":[{"name":"mock","transport":"stdio","nativeSession":true,
        "command":"python","args":[Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mock_stdio_mcp.py")]}]})
        .to_string(),
    )
    .unwrap();
    let token = uuid::Uuid::new_v4().to_string();
    std::fs::write(dir.path().join("mcp-native-token"), &token).unwrap();
    let (_gw, _, server) = start_gateway(&cfg, &dir.path().join("cache.json")).await.unwrap();
    let url = format!("http://127.0.0.1:{port}/mcp/native/mock");
    let client = reqwest::Client::new();
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
    assert_eq!(
        client.post(&url).json(&init).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let response = client.post(&url).bearer_auth(&token).json(&init).send().await.unwrap();
    let sid = response.headers()["mcp-session-id"].to_str().unwrap().to_owned();
    assert_eq!(
        response.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
        "mock-stdio"
    );
    let post = |v: Value| {
        client
            .post(&url)
            .bearer_auth(&token)
            .header("mcp-session-id", &sid)
            .json(&v)
            .send()
    };
    let list = json!({"jsonrpc":"2.0","id":"list","method":"tools/list","params":{}});
    let response = post(list.clone()).await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(response["id"], "list");
    assert_eq!(response["result"]["tools"][0]["name"], "echo");
    let rpc = |id, text| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"echo","arguments":{"text":text}}});
    let (first, second) = tokio::join!(post(rpc(2, "a")), post(rpc(3, "b")));
    for (response, id, expected) in [(first, 2, "echo:a"), (second, 3, "echo:b")] {
        let body = response.unwrap().json::<Value>().await.unwrap();
        assert_eq!(body["id"], id);
        assert_eq!(body["result"]["content"][0]["text"], expected);
    }
    assert_eq!(
        client
            .delete(&url)
            .bearer_auth(&token)
            .header("mcp-session-id", &sid)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(post(list).await.unwrap().status(), StatusCode::NOT_FOUND);
    server.abort();
}
