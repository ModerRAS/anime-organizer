use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const ADDRESS: &str = "127.0.0.1:32145";
const HOST_HEADER: &str = "127.0.0.1:32145";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(700);
const IO_TIMEOUT: Duration = Duration::from_millis(1200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProbeError {
    Unreachable(String),
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Health {
    Online { version: String },
    Unreachable(String),
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonStatus {
    pub(crate) current_job_id: Option<i64>,
}

fn request(method: &str, path: &str) -> Result<HttpResponse, ProbeError> {
    let address: SocketAddr = ADDRESS
        .parse()
        .map_err(|error| ProbeError::Invalid(format!("daemon 地址无效：{error}")))?;
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .map_err(|error| ProbeError::Unreachable(error.to_string()))?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {HOST_HEADER}\r\nAccept: application/json\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| ProbeError::Invalid(error.to_string()))?;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                bytes.extend_from_slice(&buffer[..read]);
                if bytes.len() > 256 * 1024 {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(error) => return Err(ProbeError::Invalid(error.to_string())),
        }
    }
    if bytes.is_empty() {
        return Err(ProbeError::Invalid("daemon 关闭了连接且没有响应".into()));
    }
    parse_response(&bytes).map_err(ProbeError::Invalid)
}

fn parse_response(bytes: &[u8]) -> Result<HttpResponse, String> {
    let text = String::from_utf8_lossy(bytes);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "HTTP 响应不完整".to_string())?;
    let status_line = head
        .lines()
        .next()
        .ok_or_else(|| "HTTP 响应为空".to_string())?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| format!("HTTP 状态行无效：{status_line}"))?;
    Ok(HttpResponse {
        status,
        body: body.to_string(),
    })
}

fn parse_health(body: &str) -> Result<String, String> {
    let value: Value = serde_json::from_str(body).map_err(|error| error.to_string())?;
    if value.get("status").and_then(Value::as_str) != Some("ok") {
        return Err("daemon 健康检查状态不是 ok".into());
    }
    Ok(value
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string())
}

pub(crate) fn health() -> Health {
    match request("GET", "/api/v1/health") {
        Ok(response) if response.status == 200 => match parse_health(&response.body) {
            Ok(version) => Health::Online { version },
            Err(error) => Health::Invalid(error),
        },
        Ok(response) => Health::Invalid(format!("健康检查返回 HTTP {}", response.status)),
        Err(ProbeError::Unreachable(error)) => Health::Unreachable(error),
        Err(ProbeError::Invalid(error)) => Health::Invalid(error),
    }
}

pub(crate) fn status() -> Result<DaemonStatus, String> {
    let response = request("GET", "/api/v1/status").map_err(|error| match error {
        ProbeError::Unreachable(message) | ProbeError::Invalid(message) => message,
    })?;
    if response.status != 200 {
        return Err(format!("status 返回 HTTP {}", response.status));
    }
    let value: Value = serde_json::from_str(&response.body)
        .map_err(|error| format!("status JSON 无效：{error}"))?;
    Ok(DaemonStatus {
        current_job_id: value.get("current_job_id").and_then(Value::as_i64),
    })
}

pub(crate) fn shutdown() -> Result<(), String> {
    let response = request("POST", "/api/v1/shutdown").map_err(|error| match error {
        ProbeError::Unreachable(message) | ProbeError::Invalid(message) => message,
    })?;
    if response.status == 200 || response.status == 202 {
        Ok(())
    } else {
        Err(format!("shutdown 返回 HTTP {}", response.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_response() {
        let response = parse_response(
            b"HTTP/1.1 202 Accepted\r\nContent-Length: 20\r\n\r\n{\"status\":\"stopping\"}",
        )
        .unwrap();
        assert_eq!(response.status, 202);
        assert_eq!(response.body, "{\"status\":\"stopping\"}");
    }

    #[test]
    fn parses_health_version_and_rejects_non_ok() {
        assert_eq!(
            parse_health(r#"{"status":"ok","version":"1.0.0+124"}"#).unwrap(),
            "1.0.0+124"
        );
        assert!(parse_health(r#"{"status":"degraded"}"#).is_err());
        assert!(parse_health("not json").is_err());
    }

    #[test]
    fn rejects_incomplete_response() {
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n").is_err());
        assert!(parse_response(b"garbage").is_err());
    }
}
