//! The gate for radio streams: a small forward proxy on this computer.
//!
//! Station addresses come from a list that anyone can add to, and the player (ffmpeg) follows
//! redirects, reconnects, and fetches whatever a playlist names. So that none of this can reach
//! this computer or its own network, every connection the player makes goes through the gate.
//! The gate looks the name up itself, lets the connection pass only when every address behind
//! it is on the public internet, and connects to the very address it checked: there is no
//! second lookup that could answer differently.
//!
//! It listens on this computer only, speaks just enough HTTP for a player (`CONNECT` for https,
//! `GET` for plain http), and never reads what passes through.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};

use crate::radio::{self, NoWay};

/// A request's first lines may be this long. A player's are a few hundred bytes.
const HEAD_LIMIT: usize = 16 * 1024;
/// How long a request's first lines, a name lookup or a connection may each take.
const PATIENCE: Duration = Duration::from_secs(10);
/// Connections open at once. A playing station holds one or two.
const OPEN_AT_ONCE: usize = 64;
/// A connection on which nothing moves for this long is closed. A stream sends all the time,
/// and a player gives up on a silent one sooner than this.
const IDLE: Duration = Duration::from_secs(30);

/// Says whether an address may be connected to.
type Allow = fn(IpAddr) -> bool;

/// Opens the gate and returns its address on this computer. It stays open for the life of the
/// program.
pub async fn open() -> io::Result<SocketAddr> {
    open_with(radio::is_public_address).await
}

/// The gate with another rule for which addresses pass. Only tests use another rule.
pub(crate) async fn open_with(allow: Allow) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let room = Arc::new(Semaphore::new(OPEN_AT_ONCE));
        loop {
            let Ok((client, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            // Over the limit, the connection is closed at once.
            let Ok(place) = room.clone().try_acquire_owned() else { continue };
            tokio::spawn(async move {
                pass(client, allow).await;
                drop(place);
            });
        }
    });
    Ok(address)
}

/// What a player asks the gate for.
#[derive(Debug, PartialEq, Eq)]
enum Wanted {
    /// `CONNECT host:port`: a tunnel, which is how https goes through a proxy.
    Tunnel { host: String, port: u16 },
    /// `GET http://host/path`: a plain request. `request` is what is passed on, `GET /path`
    /// with the player's own headers.
    Fetch { host: String, port: u16, request: Vec<u8> },
}

fn find(bytes: &[u8], wanted: &[u8]) -> Option<usize> {
    bytes.windows(wanted.len()).position(|window| window == wanted)
}

/// Reads a request's first lines (up to and with the empty line that ends them). The error is
/// the HTTP status to answer with.
fn read_request(head: &[u8]) -> Result<Wanted, u16> {
    let line_end = find(head, b"\r\n").ok_or(400u16)?;
    let line = std::str::from_utf8(&head[..line_end]).map_err(|_| 400u16)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };
    if !version.starts_with("HTTP/1.") {
        return Err(400);
    }
    match method {
        "CONNECT" => {
            // Nothing but a host and a port.
            let url = reqwest::Url::parse(&format!("https://{target}/")).map_err(|_| 400u16)?;
            if url.path() != "/" || url.query().is_some() || !url.username().is_empty() || url.password().is_some() {
                return Err(400);
            }
            let host = url.host_str().ok_or(400u16)?.to_owned();
            Ok(Wanted::Tunnel { host, port: url.port_or_known_default().unwrap_or(443) })
        }
        "GET" | "HEAD" => {
            let url = reqwest::Url::parse(target).map_err(|_| 400u16)?;
            if url.scheme() != "http" {
                return Err(400);
            }
            let host = url.host_str().ok_or(400u16)?.to_owned();
            let query = url.query().map(|query| format!("?{query}")).unwrap_or_default();
            let mut request = format!("{method} {}{query} {version}\r\n", url.path()).into_bytes();
            // The player's headers, without those meant for the proxy itself.
            let mut rest = &head[line_end + 2..];
            while let Some(end) = find(rest, b"\r\n") {
                let header = &rest[..end];
                rest = &rest[end + 2..];
                if !header.get(..6).is_some_and(|start| start.eq_ignore_ascii_case(b"proxy-")) {
                    request.extend_from_slice(header);
                    request.extend_from_slice(b"\r\n");
                }
            }
            Ok(Wanted::Fetch { host, port: url.port_or_known_default().unwrap_or(80), request })
        }
        // A player only listens.
        _ => Err(405),
    }
}

/// Reads until the empty line that ends a request's first lines. `None` when the other side
/// stops early or sends too much.
async fn read_head(client: &mut TcpStream) -> Option<(Vec<u8>, usize)> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(at) = find(&buffer, b"\r\n\r\n") {
            return Some((buffer, at + 4));
        }
        if buffer.len() > HEAD_LIMIT {
            return None;
        }
        match client.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
}

async fn refuse(mut client: TcpStream, status: u16) {
    let reason = match status {
        403 => "Forbidden",
        405 => "Method Not Allowed",
        502 => "Bad Gateway",
        _ => "Bad Request",
    };
    let answer = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = client.write_all(answer.as_bytes()).await;
    let _ = client.shutdown().await;
}

/// Connects to a host, at an address that was checked. The error is the HTTP status to answer
/// with: 403 when the host is not on the public internet.
async fn reach(host: &str, port: u16, allow: Allow) -> Result<TcpStream, u16> {
    let addresses = radio::public_addresses(host, port, allow).await.map_err(|no_way| match no_way {
        NoWay::NotPublic => 403u16,
        NoWay::NotFound => 502,
    })?;
    for address in addresses {
        if let Ok(Ok(upstream)) = timeout(PATIENCE, TcpStream::connect(address)).await {
            return Ok(upstream);
        }
    }
    Err(502)
}

/// Serves one connection from a player.
async fn pass(mut client: TcpStream, allow: Allow) {
    let Ok(Some((buffer, head_end))) = timeout(PATIENCE, read_head(&mut client)).await else { return };
    let (head, early) = buffer.split_at(head_end);
    let wanted = match read_request(head) {
        Ok(wanted) => wanted,
        Err(status) => return refuse(client, status).await,
    };
    let (host, port) = match &wanted {
        Wanted::Tunnel { host, port } | Wanted::Fetch { host, port, .. } => (host.as_str(), *port),
    };
    let mut upstream = match reach(host, port, allow).await {
        Ok(upstream) => upstream,
        Err(status) => {
            if status == 403 {
                tracing::warn!(host, port, "a radio stream asked for an address that is not public: refused");
            }
            return refuse(client, status).await;
        }
    };
    let begun = match &wanted {
        Wanted::Tunnel { .. } => client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await,
        Wanted::Fetch { request, .. } => upstream.write_all(request).await,
    };
    if begun.is_err() || upstream.write_all(early).await.is_err() {
        return;
    }
    relay(client, upstream, IDLE).await;
}

/// Carries bytes both ways until either side closes or fails, or nothing has moved for `idle`.
/// Then both connections are closed: a server that keeps a connection open and silent cannot
/// hold a place at the gate after the player has gone, or for longer than `idle`.
async fn relay(mut client: TcpStream, mut upstream: TcpStream, idle: Duration) {
    let (mut from_client, mut to_client) = client.split();
    let (mut from_upstream, mut to_upstream) = upstream.split();
    let (mut asked, mut answered) = ([0u8; 4096], [0u8; 16 * 1024]);
    loop {
        let carried = tokio::select! {
            read = from_client.read(&mut asked) => match read {
                Ok(count) if count > 0 => to_upstream.write_all(&asked[..count]).await.is_ok(),
                _ => false,
            },
            read = from_upstream.read(&mut answered) => match read {
                Ok(count) if count > 0 => to_client.write_all(&answered[..count]).await.is_ok(),
                _ => false,
            },
            () = tokio::time::sleep(idle) => false,
        };
        if !carried {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends `request` to the gate and returns everything that comes back.
    async fn ask(gate: &SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(gate).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let _ = timeout(Duration::from_secs(5), stream.read_to_end(&mut answer)).await;
        String::from_utf8_lossy(&answer).into_owned()
    }

    /// A server on this computer that answers one request with `hello`, and hands back what it
    /// was sent.
    async fn local_server() -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, _) = read_head(&mut stream).await.unwrap();
            stream.write_all(b"HTTP/1.0 200 OK\r\n\r\nhello").await.unwrap();
            String::from_utf8(head).unwrap()
        });
        (port, heard)
    }

    #[test]
    fn a_player_s_requests_are_understood() {
        assert_eq!(
            read_request(b"CONNECT stream.example.org:443 HTTP/1.1\r\nHost: stream.example.org:443\r\n\r\n"),
            Ok(Wanted::Tunnel { host: "stream.example.org".to_owned(), port: 443 })
        );
        assert_eq!(
            read_request(b"CONNECT [2a00:1450:4001::200e]:8443 HTTP/1.1\r\n\r\n"),
            Ok(Wanted::Tunnel { host: "[2a00:1450:4001::200e]".to_owned(), port: 8443 })
        );
        let fetch = read_request(
            b"GET http://66.45.232.131:9994/;stream/1/;?a=b%3dc HTTP/1.1\r\nUser-Agent: x\r\nProxy-Connection: keep-alive\r\nproxy-authorization: Basic eA==\r\nIcy-MetaData: 1\r\n\r\n",
        );
        assert_eq!(
            fetch,
            Ok(Wanted::Fetch {
                host: "66.45.232.131".to_owned(),
                port: 9994,
                request: b"GET /;stream/1/;?a=b%3dc HTTP/1.1\r\nUser-Agent: x\r\nIcy-MetaData: 1\r\n\r\n".to_vec(),
            })
        );
    }

    #[test]
    fn anything_else_is_turned_away() {
        assert_eq!(read_request(b"POST http://example.org/ HTTP/1.1\r\n\r\n"), Err(405));
        assert_eq!(read_request(b"GET /not-through-a-proxy HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(read_request(b"GET file:///etc/passwd HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(read_request(b"GET https://example.org/ HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(read_request(b"CONNECT example.org:443/path HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(read_request(b"CONNECT user@example.org:443 HTTP/1.1\r\n\r\n"), Err(400));
        assert_eq!(read_request(b"GET http://example.org/ HTTP/1.1 extra\r\n\r\n"), Err(400));
        assert_eq!(read_request(b"\xff\xfe\r\n\r\n"), Err(400));
    }

    #[tokio::test]
    async fn nothing_on_this_computer_or_its_network_is_reached() {
        let (port, heard) = local_server().await;
        let gate = open().await.unwrap();
        for request in [
            format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\n\r\n"),
            format!("GET http://localhost:{port}/ HTTP/1.1\r\n\r\n"),
            format!("GET http://[::1]:{port}/ HTTP/1.1\r\n\r\n"),
            format!("GET http://2130706433:{port}/ HTTP/1.1\r\n\r\n"),
            format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n"),
            format!("CONNECT localhost:{port} HTTP/1.1\r\n\r\n"),
            "CONNECT 192.168.1.1:443 HTTP/1.1\r\n\r\n".to_owned(),
            "CONNECT 10.0.0.1:80 HTTP/1.1\r\n\r\n".to_owned(),
            "GET http://169.254.169.254/latest/meta-data/ HTTP/1.1\r\n\r\n".to_owned(),
        ] {
            let answer = ask(&gate, &request).await;
            assert!(answer.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{request:?} got {answer:?}");
        }
        assert!(!heard.is_finished(), "the local server was never connected to");
    }

    /// With a rule that lets every address pass, the gate's own work can be seen without the
    /// internet: a plain request is passed on in the form a server expects.
    #[tokio::test]
    async fn a_plain_request_is_passed_on_and_answered() {
        let (port, heard) = local_server().await;
        let gate = open_with(|_| true).await.unwrap();
        let request = format!("GET http://127.0.0.1:{port}/live;x?n=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nProxy-Connection: close\r\n\r\n");
        assert_eq!(ask(&gate, &request).await, "HTTP/1.0 200 OK\r\n\r\nhello");
        assert_eq!(heard.await.unwrap(), format!("GET /live;x?n=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));
    }

    /// Two ends of a connection on this computer.
    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let near = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        (near, listener.accept().await.unwrap().0)
    }

    #[tokio::test]
    async fn a_silent_server_does_not_hold_its_place() {
        let (_player, gate_side_of_player) = pair().await;
        let (gate_side_of_server, _server) = pair().await;
        // Both ends stay open and say nothing.
        let ended = timeout(Duration::from_secs(5), relay(gate_side_of_player, gate_side_of_server, Duration::from_millis(200))).await;
        assert!(ended.is_ok(), "the relay ends by itself");
    }

    #[tokio::test]
    async fn the_relay_ends_when_the_player_goes() {
        let (player, gate_side_of_player) = pair().await;
        let (gate_side_of_server, mut server) = pair().await;
        let relay = tokio::spawn(relay(gate_side_of_player, gate_side_of_server, Duration::from_secs(600)));
        drop(player);
        assert!(timeout(Duration::from_secs(5), relay).await.is_ok(), "long before the idle time");
        // And the server's connection is closed with it.
        let mut rest = Vec::new();
        assert_eq!(timeout(Duration::from_secs(5), server.read_to_end(&mut rest)).await.unwrap().unwrap(), 0);
    }

    #[tokio::test]
    async fn a_tunnel_carries_bytes_both_ways() {
        let (port, heard) = local_server().await;
        let gate = open_with(|_| true).await.unwrap();
        // What follows the CONNECT goes to the server untouched.
        let request = format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\nGET /inside HTTP/1.0\r\n\r\n");
        assert_eq!(ask(&gate, &request).await, "HTTP/1.1 200 Connection established\r\n\r\nHTTP/1.0 200 OK\r\n\r\nhello");
        assert_eq!(heard.await.unwrap(), "GET /inside HTTP/1.0\r\n\r\n");
    }
}
