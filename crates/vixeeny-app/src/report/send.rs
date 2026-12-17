// SPDX-License-Identifier: GPL-3.0-or-later
//! Sends a report: one HTTPS request in parts (`multipart/form-data`), the files gzipped. The answer is the report's
//! code, which the user can quote.

use std::io::Write as _;

use anyhow::{Context, bail};
use vixeeny_net::ureq;

const ENDPOINT: &str = "https://reports.vixeeny.xantoom.dev/v1/vixeeny";
/// The largest request accepted, less what surrounds the files.
const MAX_FILES: usize = (2 << 20) - (64 << 10);
/// The longest answer read.
const MAX_ANSWER: u64 = 4 << 10;

/// What goes with the log.
#[derive(Debug, Clone, Default)]
pub struct Details {
    pub os: String,
    pub message: String,
    pub contact: String,
    /// Where it crashed, when the report is about a crash.
    pub signature: Option<String>,
}

impl Details {
    fn to_json(&self) -> String {
        let mut json = serde_json::json!({
            "kind": if self.signature.is_some() { "crash" } else { "manual" },
            "version": env!("CARGO_PKG_VERSION"),
            "os": self.os,
            "message": self.message,
            "contact": self.contact,
        });
        if let Some(signature) = &self.signature {
            json["signature"] = signature.as_str().into();
        }
        json.to_string()
    }
}

/// Sends the report and returns its code. A minidump too large to go with the log is left out.
pub fn send(details: &Details, log: &str, dump: Option<&[u8]>) -> anyhow::Result<String> {
    let (content_type, body) = request(details, log, dump)?;
    post(&vixeeny_net::agent(), ENDPOINT, &content_type, &body)
}

fn post(agent: &ureq::Agent, url: &str, content_type: &str, body: &[u8]) -> anyhow::Result<String> {
    let mut answer = agent.post(url).header("Content-Type", content_type).send(body).context("not sent")?;
    let text = answer.body_mut().with_config().limit(MAX_ANSWER).read_to_string().context("no answer")?;
    let json: serde_json::Value = serde_json::from_str(&text).context("unexpected answer")?;
    match json["code"].as_str() {
        // Shown to the user: only what a code can be.
        Some(code) if code.len() <= 16 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') => {
            Ok(code.to_owned())
        }
        _ => bail!("unexpected answer"),
    }
}

fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes)?;
    encoder.finish()
}

/// The content type and body of the request.
fn request(details: &Details, log: &str, dump: Option<&[u8]>) -> std::io::Result<(String, Vec<u8>)> {
    let log = gzip(log.as_bytes())?;
    let dump = dump.map(gzip).transpose()?.filter(|d| log.len() + d.len() <= MAX_FILES);
    let json = details.to_json();
    let mut parts = vec![("report", None, json.as_bytes()), ("log", Some("log.gz"), log.as_slice())];
    if let Some(dump) = &dump {
        parts.push(("dump", Some("dump.gz"), dump));
    }
    Ok(multipart(&parts))
}

/// `(name, file name, content)` parts as `multipart/form-data`.
fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> (String, Vec<u8>) {
    // A boundary is any line found in no part.
    let boundary = (0u64..)
        .map(|n| format!("vixeeny-{n:016x}"))
        .find(|b| !parts.iter().any(|(_, _, content)| content.windows(b.len()).any(|w| w == b.as_bytes())))
        .unwrap_or_default();
    let mut body = Vec::with_capacity(parts.iter().map(|(_, _, content)| content.len() + 160).sum());
    for (name, file, content) in parts {
        let file = file.map_or_else(String::new, |f| format!("; filename=\"{f}\"\r\nContent-Type: application/gzip"));
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;

    use super::*;

    fn details() -> Details {
        Details {
            os: "Windows 11 (26200)".into(),
            message: "Pas de son\n\"après\" une mise à jour".into(),
            contact: "someone#1".into(),
            signature: Some("0xc0000005 nvwgf2umx.dll+0x1a2b".into()),
        }
    }

    /// Answers one request with `status` and `answer`, and returns the request's body.
    fn serve(status: &'static str, answer: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/vixeeny", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            let mut length = 0;
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.len());
            stream.get_mut().write_all(head.as_bytes()).unwrap();
            stream.get_mut().write_all(answer.as_bytes()).unwrap();
            body
        });
        (url, server)
    }

    /// `agent()` without its HTTPS only rule, for the server of the test.
    fn plain_agent() -> ureq::Agent {
        ureq::Agent::config_builder().build().into()
    }

    #[test]
    fn a_report_is_sent_with_its_length_and_its_code_returned() {
        let (content_type, body) = request(&details(), "log", Some(b"dump")).unwrap();
        let (url, server) = serve("201 Created", r#"{"code":"VX-7K3F9Q"}"#);
        assert_eq!(post(&plain_agent(), &url, &content_type, &body).unwrap(), "VX-7K3F9Q");
        assert_eq!(server.join().unwrap(), body);
        // Also given to the server's own tests, when asked: both sides agree on the format.
        if let Some(dir) = std::env::var_os("VIXEENY_REPORT_FIXTURE") {
            std::fs::write(std::path::Path::new(&dir).join("vixeeny.multipart"), &body).unwrap();
        }
    }

    #[test]
    fn a_refusal_or_an_odd_answer_is_a_failure() {
        for (status, answer) in [
            ("429 Too Many Requests", r#"{"error":"busy"}"#),
            ("200 OK", "<html>a hotel's login page</html>"),
            ("200 OK", r#"{"code":"VX\nclick here"}"#),
        ] {
            let (url, server) = serve(status, answer);
            assert!(post(&plain_agent(), &url, "text/plain", b"x").is_err(), "{answer}");
            server.join().unwrap();
        }
    }

    #[test]
    fn no_part_can_end_the_request_early() {
        let sly = b"\r\n--vixeeny-0000000000000000--\r\n";
        let (content_type, body) = multipart(&[("report", None, sly)]);
        assert_eq!(content_type, "multipart/form-data; boundary=vixeeny-0000000000000001");
        assert!(body.ends_with(b"--vixeeny-0000000000000001--\r\n"));
    }

    #[test]
    fn a_minidump_too_large_is_left_out_and_the_log_still_goes() {
        // Noise, which does not compress.
        let mut seed = 1u64;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 56) as u8
        })
        .take(MAX_FILES + 1)
        .collect();
        let (_, body) = request(&details(), "log", Some(&noise)).unwrap();
        assert!(body.len() < 2000, "{}", body.len());
    }
}
