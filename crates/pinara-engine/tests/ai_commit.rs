use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use pinara_core::settings::{AiEndpoint, CommitAiSettings, NetworkProxy};
use pinara_engine::git::ai_commit::{CommitScope, endpoint_url, generate};
use pinara_engine::process::CancelToken;
use serde_json::{Value, json};

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let result = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "git {args:?}");
    result.stdout
}

fn config(endpoint: AiEndpoint, base: &str) -> CommitAiSettings {
    CommitAiSettings {
        endpoint,
        base_url: base.into(),
        model: "test-model".into(),
    }
}

#[test]
fn ai_commit_validates_base_and_supports_full_routes() {
    use AiEndpoint::*;
    for url in [
        "http://remote.invalid",
        "https://x@y.invalid",
        "https://x.invalid/?key=abc",
        "file:///tmp",
    ] {
        assert!(endpoint_url(&config(Responses, url)).is_err());
    }
    assert_eq!(
        endpoint_url(&config(Responses, "https://example.org"))
            .unwrap()
            .path(),
        "/v1/responses"
    );
    assert_eq!(
        endpoint_url(&config(
            ChatCompletions,
            "https://example.org/custom/chat/completions/"
        ))
        .unwrap()
        .path(),
        "/custom/chat/completions"
    );
    assert_ne!(
        config(Responses, "https://a.invalid").credential_target(),
        config(Responses, "https://b.invalid").credential_target()
    );
}

async fn exchange(
    root: &Path,
    scope: CommitScope,
    endpoint: AiEndpoint,
    status: u16,
    reply: Value,
    via_proxy: bool,
) -> (Result<String, String>, String, Value) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let base = if via_proxy {
        pinara_engine::network::set_proxy(NetworkProxy::Custom {
            host: addr.ip().to_string(),
            port: addr.port(),
        });
        "http://127.0.0.1:1/custom/v1/".to_owned()
    } else {
        pinara_engine::network::set_proxy(NetworkProxy::Direct);
        format!("http://{addr}/custom/v1/")
    };
    let server = std::thread::spawn(move || {
        let (mut stream, _) = socket.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        let headers = headers.to_ascii_lowercase();
        let size = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut data = vec![0; size];
        reader.read_exact(&mut data).unwrap();
        let reply = reply.to_string();
        write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        (headers, serde_json::from_slice(&data).unwrap())
    });
    let result = generate(
        root,
        None,
        scope,
        &config(endpoint, &base),
        b"fixture-key",
        &CancelToken::new(),
    )
    .await;
    assert!(result.is_ok() || status != 200, "{result:?}");
    let (headers, body) = server.join().unwrap();
    (result, headers, body)
}

#[tokio::test]
async fn ai_commit_uses_real_index_and_selected_paths_without_mutation() {
    use AiEndpoint::*;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    git(root, &["init", "-q"]);
    std::fs::write(root.join("main.c"), "index_line\n").unwrap();
    git(root, &["add", "main.c"]);
    std::fs::write(root.join("main.c"), "working_line\n").unwrap();
    std::fs::write(root.join("other.c"), "excluded\n").unwrap();
    let (result, headers, body) = exchange(
        root,
        CommitScope::Index,
        ChatCompletions,
        200,
        json!({"choices":[{"message":{"content":" initial commit\n"}}]}),
        false,
    )
    .await;
    assert_eq!(result.unwrap(), "initial commit");
    assert!(headers.starts_with("post /custom/v1/chat/completions "));
    assert!(headers.contains("authorization: bearer fixture-key"));
    assert_eq!(body["model"], "test-model");
    let diff = body["messages"][1]["content"].as_str().unwrap();
    assert!(
        diff.contains("index_line") && !diff.contains("working_line") && !diff.contains("other.c")
    );

    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let before = git(root, &["status", "--porcelain"]);
    let scope = CommitScope::WorkingTree {
        paths: vec!["main.c".into()],
        unborn: false,
    };
    let (result, headers, body) = exchange(root, scope.clone(), Responses, 200,
        json!({"output":[{"type":"reasoning"},{"type":"message","content":[{"type":"output_text","text":"update"}]}]}), true).await;
    assert_eq!(result.unwrap(), "update");
    assert!(headers.starts_with("post http://127.0.0.1:1/custom/v1/responses "));
    let diff = body["input"].as_str().unwrap();
    assert!(diff.contains("working_line") && !diff.contains("other.c"));

    let (result, headers, body) = exchange(
        root,
        CommitScope::WorkingTree {
            paths: vec!["other.c".into()],
            unborn: false,
        },
        AnthropicMessages,
        200,
        json!({"content":[{"type":"text","text":"add file"}]}),
        false,
    )
    .await;
    assert_eq!(result.unwrap(), "add file");
    assert!(headers.starts_with("post /custom/v1/messages "));
    assert!(headers.contains("x-api-key: fixture-key") && !headers.contains("authorization:"));
    let diff = body["messages"][0]["content"].as_str().unwrap();
    assert!(
        diff.contains("other.c") && !diff.contains("excluded") && !diff.contains("working_line")
    );
    let (result, _, _) = exchange(
        root,
        scope,
        Responses,
        401,
        json!({"error":"fixture-key"}),
        false,
    )
    .await;
    let error = result.unwrap_err();
    assert!(error.contains("401") && !error.contains("fixture-key"));
    assert_eq!(git(root, &["status", "--porcelain"]), before);
}
