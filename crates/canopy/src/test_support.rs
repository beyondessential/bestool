//! Helpers shared by the unit tests in this crate.

use crate::ClientBuilderFactory;
use std::sync::Arc;

pub(crate) const TEST_DEVICE_KEY: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgVvhzsYiidp38GYn1
KxD5Wipc/h8lglVsy1UFZq/SZbGhRANCAAT2EsEq7xjeWVnim9XwdYXga/LBbppm
fXLgamTYOa/w9n/Ta64fiYWmN54kEd0DgnflJDLtID321Zz6xswvK/VN
-----END PRIVATE KEY-----";

pub(crate) fn test_factory() -> ClientBuilderFactory {
	Arc::new(reqwest::Client::builder)
}

/// A loopback URL nothing is listening on, so a probe refuses immediately.
pub(crate) fn closed_url() -> String {
	let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
	let addr = listener.local_addr().unwrap();
	drop(listener);
	format!("http://{addr}")
}

pub(crate) struct Captured {
	pub(crate) request_line: String,
	pub(crate) headers: String,
	pub(crate) body: String,
}

/// Bind a loopback socket and answer exactly one HTTP request with
/// `response`, capturing the received request line, headers, and body.
pub(crate) fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<Captured>) {
	let (base, handle) = serve_each(vec![response]);
	let handle = std::thread::spawn(move || handle.join().unwrap().pop().unwrap());
	(base, handle)
}

/// Bind a loopback socket and answer one HTTP request per entry of
/// `responses`, in order, each on its own connection, capturing each request.
///
/// Every response but the last needs `Connection: close`, so the client opens
/// a new connection for the next request.
pub(crate) fn serve_each(
	responses: Vec<&'static str>,
) -> (String, std::thread::JoinHandle<Vec<Captured>>) {
	use std::io::{Read, Write};
	use std::net::TcpListener;

	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let base = format!("http://{}", listener.local_addr().unwrap());
	let handle = std::thread::spawn(move || {
		let mut captured = Vec::new();
		for response in responses {
			let (mut stream, _) = listener.accept().unwrap();
			let mut buf = Vec::new();
			let mut chunk = [0u8; 1024];
			let header_end = loop {
				if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
					break pos + 4;
				}
				let n = stream.read(&mut chunk).unwrap();
				if n == 0 {
					panic!("connection closed before headers were complete");
				}
				buf.extend_from_slice(&chunk[..n]);
			};

			let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
			let content_length = head
				.lines()
				.find_map(|line| {
					let (name, value) = line.split_once(':')?;
					name.trim()
						.eq_ignore_ascii_case("content-length")
						.then(|| value.trim().parse::<usize>().ok())
						.flatten()
				})
				.unwrap_or(0);

			// Read the request body so the client's send completes before we reply.
			let mut body = buf[header_end..].to_vec();
			while body.len() < content_length {
				let n = stream.read(&mut chunk).unwrap();
				if n == 0 {
					break;
				}
				body.extend_from_slice(&chunk[..n]);
			}

			stream.write_all(response.as_bytes()).unwrap();
			stream.flush().unwrap();

			let mut lines = head.lines();
			let request_line = lines.next().unwrap_or_default().to_owned();
			let headers = lines.collect::<Vec<_>>().join("\n");
			captured.push(Captured {
				request_line,
				headers,
				body: String::from_utf8_lossy(&body).into_owned(),
			});
		}
		captured
	});
	(base, handle)
}
