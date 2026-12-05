#![cfg(test)]

use aes::Aes128;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cbc::cipher::block_padding::ZeroPadding;
use cbc::cipher::{BlockModeEncrypt, KeyIvInit};
use std::time::Duration;

use rd_cnl::{CnlError, CnlLinks, CnlServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

const JK: &str = "function f(){ return '31323334353637383930616263646566';}";

async fn server() -> (CnlServer, mpsc::Receiver<CnlLinks>) {
    server_with_capacity(8).await
}

async fn server_with_capacity(capacity: usize) -> (CnlServer, mpsc::Receiver<CnlLinks>) {
    let (sender, receiver) = mpsc::channel(capacity);
    let server = CnlServer::start(0, sender).await.unwrap();
    (server, receiver)
}

/// Sends one raw HTTP/1.1 request and returns (status line, body).
async fn send(server: &CnlServer, head: &str, body: &str) -> (String, String) {
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let request = format!(
        "{head}\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    (header.lines().next().unwrap().to_owned(), body.to_owned())
}

fn form(fields: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

fn encrypt(plain: &str, key: &[u8; 16]) -> String {
    let mut buffer = plain.as_bytes().to_vec();
    buffer.resize(plain.len().div_ceil(16) * 16, 0);
    let encrypted = cbc::Encryptor::<Aes128>::new(key.into(), key.into())
        .encrypt_padded::<ZeroPadding>(&mut buffer, plain.len())
        .unwrap();
    STANDARD.encode(encrypted)
}

#[tokio::test]
async fn addcrypted2_delivers_the_decrypted_links() {
    let (server, mut received) = server().await;
    let crypted = encrypt(
        "https://example.test/a.bin\r\nhttps://example.test/b.bin\r\n",
        b"1234567890abcdef",
    );
    let body = form(&[
        ("passwords", "secret\nother"),
        ("source", "https://links.example.test/folder"),
        ("package", "Holiday"),
        ("jk", JK),
        ("crypted", &crypted),
    ]);

    let (status, reply) = send(&server, "POST /flash/addcrypted2 HTTP/1.1", &body).await;

    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(reply, "success\r\n");
    assert_eq!(
        received.recv().await.unwrap(),
        CnlLinks {
            urls: vec![
                "https://example.test/a.bin".to_owned(),
                "https://example.test/b.bin".to_owned()
            ],
            package: Some("Holiday".to_owned()),
            passwords: vec!["secret".to_owned(), "other".to_owned()],
            source: Some("https://links.example.test/folder".to_owned()),
        }
    );
}

#[tokio::test]
async fn addcrypted2_accepts_unencoded_base64_with_spaces_for_plus() {
    let (server, mut received) = server().await;
    let key = b"1234567890abcdef";
    // Find a plaintext whose base64 contains '+', then send it raw like a sloppy client.
    let crypted = (0..)
        .map(|n| encrypt(&format!("https://example.test/{n}"), key))
        .find(|crypted| crypted.contains('+'))
        .unwrap();
    let body = format!(
        "jk={}&crypted={crypted}",
        form_urlencoded::byte_serialize(JK.as_bytes()).collect::<String>()
    );

    let (status, _) = send(&server, "POST /flash/addcrypted2 HTTP/1.1", &body).await;

    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(received.recv().await.unwrap().urls[0].starts_with("https://example.test/"));
}

#[tokio::test]
async fn flash_add_delivers_plain_links_from_body_or_query() {
    let (server, mut received) = server().await;
    let body = form(&[(
        "urls",
        "https://example.test/x\n\n  https://example.test/y  ",
    )]);

    let (status, _) = send(&server, "POST /flash/add HTTP/1.1", &body).await;
    assert_eq!(status, "HTTP/1.1 200 OK");
    let links = received.recv().await.unwrap();
    assert_eq!(
        links.urls,
        ["https://example.test/x", "https://example.test/y"]
    );
    assert_eq!(links.package, None);
    assert!(links.passwords.is_empty());

    let (status, _) = send(
        &server,
        "GET /flash/add?urls=https%3A%2F%2Fexample.test%2Fz HTTP/1.1",
        "",
    )
    .await;
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(
        received.recv().await.unwrap().urls,
        ["https://example.test/z"]
    );
}

#[tokio::test]
async fn bad_requests_are_rejected_and_deliver_nothing() {
    let (server, mut received) = server().await;
    let crypted = encrypt("https://example.test/a", b"1234567890abcdef");
    let cases = [
        (
            "/flash/add",
            form(&[("urls", " \n ")]),
            "400",
            "missing field `urls`",
        ),
        (
            "/flash/addcrypted2",
            form(&[("crypted", &crypted)]),
            "400",
            "missing field `jk`",
        ),
        (
            "/flash/addcrypted2",
            form(&[("jk", "function f(){ return k(); }"), ("crypted", &crypted)]),
            "400",
            "unsupported jk",
        ),
        (
            "/flash/addcrypted2",
            form(&[("jk", JK), ("crypted", "not base64!")]),
            "400",
            "crypted",
        ),
        (
            "/flash/addcrypted",
            form(&[("crypted", "AAAA")]),
            "400",
            "DLC",
        ),
    ];

    for (path, body, code, message) in cases {
        let (status, reply) = send(&server, &format!("POST {path} HTTP/1.1"), &body).await;
        assert!(status.contains(code), "{path}: {status}");
        assert!(
            reply.starts_with("failed ") && reply.contains(message),
            "{path}: {reply}"
        );
    }
    drop(server);
    assert!(received.recv().await.is_none());
}

#[tokio::test]
async fn body_over_one_mib_is_rejected() {
    let (server, mut received) = server().await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let head = format!(
        "POST /flash/add HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
        1024 * 1024 + 1
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut response = vec![0; 1024];
    let read = stream.read(&mut response).await.unwrap();

    assert!(String::from_utf8_lossy(&response[..read]).starts_with("HTTP/1.1 413"));
    drop(server);
    assert!(received.recv().await.is_none());
}

#[tokio::test]
async fn chunked_body_over_one_mib_is_rejected() {
    let (server, mut received) = server().await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    stream
        .write_all(
            b"POST /flash/add HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
    // 17 chunks of 64 KiB: just over the limit, and no terminating chunk.
    let chunk = format!("10000\r\n{}\r\n", "a".repeat(0x10000));
    for _ in 0..17 {
        stream.write_all(chunk.as_bytes()).await.unwrap();
    }
    let mut response = vec![0; 1024];
    let read = stream.read(&mut response).await.unwrap();

    assert!(String::from_utf8_lossy(&response[..read]).starts_with("HTTP/1.1 413"));
    drop(server);
    assert!(received.recv().await.is_none());
}

#[tokio::test]
async fn full_channel_answers_503_without_waiting() {
    let (server, _received) = server_with_capacity(1).await;
    let body = form(&[("urls", "https://example.test/a")]);

    let (status, _) = send(&server, "POST /flash/add HTTP/1.1", &body).await;
    assert_eq!(status, "HTTP/1.1 200 OK");

    let second = send(&server, "POST /flash/add HTTP/1.1", &body);
    let (status, reply) = tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .unwrap();
    assert_eq!(status, "HTTP/1.1 503 Service Unavailable");
    assert!(reply.starts_with("failed "), "{reply}");
}

#[tokio::test]
async fn slow_body_times_out_with_408() {
    let (server, mut received) = server().await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    stream
        .write_all(
            b"POST /flash/add HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100\r\n\r\nurls=",
        )
        .await
        .unwrap();
    let mut response = vec![0; 1024];

    // The server gives the body 10 s.
    let read = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut response))
        .await
        .unwrap()
        .unwrap();

    assert!(String::from_utf8_lossy(&response[..read]).starts_with("HTTP/1.1 408"));
    drop(server);
    assert!(received.recv().await.is_none());
}

#[tokio::test]
async fn connections_past_the_cap_are_closed_until_a_slot_is_free() {
    let (server, _received) = server().await;
    let mut idle = Vec::new();
    for _ in 0..32 {
        idle.push(TcpStream::connect(server.local_addr()).await.unwrap());
    }
    let mut extra = TcpStream::connect(server.local_addr()).await.unwrap();
    let mut buffer = [0; 16];
    let read = tokio::time::timeout(Duration::from_secs(2), extra.read(&mut buffer))
        .await
        .unwrap();
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");

    drop(idle);
    // Slots come back once the server has seen the closed connections.
    let request = async {
        loop {
            let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
            let request = b"GET /flash/ HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
            let mut response = String::new();
            if stream.write_all(request).await.is_ok()
                && stream.read_to_string(&mut response).await.is_ok()
                && response.starts_with("HTTP/1.1 200")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .unwrap();
}

#[tokio::test]
async fn check_endpoints_answer_like_click_n_load() {
    let (server, _received) = server().await;

    let (status, body) = send(&server, "GET /jdcheck.js HTTP/1.1", "").await;
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(body.starts_with("jdownloader=true;\r\nvar version='"));

    let (_, body) = send(&server, "GET /crossdomain.xml HTTP/1.1", "").await;
    assert!(body.contains("<allow-access-from domain=\"*\" />"));

    let (_, body) = send(&server, "GET /flash/ HTTP/1.1", "").await;
    assert_eq!(body, "JDownloader\r\n");

    let (status, _) = send(&server, "GET /flashgot HTTP/1.1", "").await;
    assert_eq!(status, "HTTP/1.1 404 Not Found");
}

#[tokio::test]
async fn binds_to_loopback_only_and_reports_a_used_port() {
    let (server, _received) = server().await;
    assert_eq!(server.local_addr().ip().to_string(), "127.0.0.1");

    let (sender, _) = mpsc::channel(1);
    let port = server.local_addr().port();
    let error = CnlServer::start(port, sender).await.unwrap_err();

    assert!(matches!(error, CnlError::PortInUse { port: p } if p == port));
    assert!(error.to_string().contains("already in use"));
}
