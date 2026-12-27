//! End-to-end test of `sysknife mcp-server --http` over real HTTP.
//!
//! The stdio contract test pins the wire for local subprocess clients; this
//! one pins the Streamable HTTP transport used for multi-host calls: a
//! remote MCP client must be able to `initialize`, acknowledge, and
//! `tools/list` against `/mcp` with the identical catalogue. Tool
//! *execution* is covered by the handler tests (and needs a daemon); here
//! the daemon socket is pointed at a nonexistent path so discovery falls
//! back to the local distro, exactly like the stdio test.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const IO_TIMEOUT: Duration = Duration::from_secs(20);

struct HttpChild {
    child: Child,
    port: u16,
}

impl Drop for HttpChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind probe listener")
        .local_addr()
        .expect("probe local addr")
        .port()
}

fn spawn_http_server() -> HttpChild {
    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_sysknife"))
        .args(["mcp-server", "--http", &format!("127.0.0.1:{port}")])
        .env(
            "SYSKNIFE_SOCKET",
            "/nonexistent/sysknife-mcp-http-test.sock",
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sysknife mcp-server --http");
    // Poll until the listener accepts (cold start under load).
    let deadline = Instant::now() + IO_TIMEOUT;
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return HttpChild { child, port };
        }
        assert!(Instant::now() < deadline, "server never listened on {port}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One HTTP POST; returns (status line, headers, body) as raw text. Chunked
/// and SSE framing pass through untouched — the assertions look for JSON
/// substrings, which framing bytes never obscure.
fn post(port: u16, body: &str, session: Option<&str>) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let session_header = session
        .map(|s| format!("Mcp-Session-Id: {s}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n{session_header}\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).expect("write request");
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => break, // read timeout: whatever arrived is the response
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn session_id_of(response: &str) -> String {
    response
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("mcp-session-id:")
                .map(str::to_owned)
        })
        .map(|s| s.trim().to_owned())
        .expect("initialize response carries Mcp-Session-Id")
}

#[test]
fn http_transport_initialize_and_tools_list() {
    let server = spawn_http_server();

    let init = post(
        server.port,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"mcp-http-test","version":"0"}}}"#,
        None,
    );
    assert!(init.contains("200"), "initialize not 200: {init}");
    assert!(
        init.contains("\"name\":\"sysknife\""),
        "initialize result is not the sysknife server: {init}"
    );
    let session = session_id_of(&init);

    let ack = post(
        server.port,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        Some(&session),
    );
    assert!(ack.contains("202"), "initialized ack not 202: {ack}");

    let list = post(
        server.port,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        Some(&session),
    );
    assert!(list.contains("200"), "tools/list not 200: {list}");
    assert!(
        list.contains("sysknife_doctor"),
        "tools/list does not expose the fixed catalogue: {list}"
    );
    assert!(
        list.contains("sysknife_get_date_time"),
        "tools/list does not expose direct read-only actions: {list}"
    );
}
