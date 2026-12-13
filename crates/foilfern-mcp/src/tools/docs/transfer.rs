//! Download public PDFs and invoke an optional local OCR executable. Both
//! paths are independent of project loading and run outside the session lock.
use super::{ErrorKind, ToolError, ToolResult, io, store};
use reqwest::{Client, Url};
use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, runtime::Handle, time::timeout};

fn network(e: impl std::fmt::Display) -> ToolError {
    ToolError::new(ErrorKind::Network, e.to_string())
}
fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_documentation()
                || a == 0
                || a >= 224
                || a == 100 && (64..128).contains(&b)
                || a == 198 && (18..20).contains(&b)
                || a == 192 && b == 0)
        }
        IpAddr::V6(v) => {
            v.segments()[0] & 0xe000 == 0x2000
                && !matches!(
                    (v.segments()[0], v.segments()[1]),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _)
                )
        }
    }
}

fn public_host(url: &Url) -> ToolResult<&str> {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ToolError::invalid(
            "Expected an HTTPS PDF on port 443 without credentials.",
        ));
    }
    url.domain()
        .ok_or_else(|| ToolError::invalid("Expected a public DNS name."))
}

pub fn validate_url(url: &str) -> ToolResult<()> {
    public_host(&Url::parse(url).map_err(|_| ToolError::invalid("Invalid datasheet URL."))?)?;
    Ok(())
}

// Pin the validated addresses for every hop. An untrusted library resource
// must not redirect a local docs sync into a private service.
async fn fetch(url: &str) -> ToolResult<Vec<u8>> {
    let mut url = Url::parse(url).map_err(network)?;
    for _ in 0..6 {
        let host = public_host(&url)?;
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, 443))
            .await
            .map_err(network)?
            .collect();
        if addresses.is_empty() || addresses.iter().any(|a| !public(a.ip())) {
            return Err(ToolError::new(
                ErrorKind::Refused,
                "Non-public PDF destination.",
            ));
        }
        let client = Client::builder()
            .no_proxy()
            .resolve_to_addrs(host, &addresses)
            .user_agent(concat!("Foilfern/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(network)?;
        let mut response = client.get(url.clone()).send().await.map_err(network)?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| network("Missing redirect location."))?;
            url = url.join(location).map_err(network)?;
            continue;
        }
        response.error_for_status_ref().map_err(network)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if (bytes.len() + chunk.len()) as u64 > store::PDF_LIMIT {
                return Err(network("PDF exceeds size limit."));
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(bytes);
    }
    Err(network("Too many PDF redirects."))
}

pub fn download(url: &str) -> ToolResult<Vec<u8>> {
    Handle::current()
        .block_on(timeout(Duration::from_secs(90), fetch(url)))
        .map_err(network)?
}

/// No capability to select an executable, credentials or a higher budget
/// from project files or tool arguments. A zero budget disables uploads.
pub fn budget(requested: Option<u32>) -> u32 {
    std::env::var("FOILFERN_DOCS_OCR_MAX_PAGES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
        .min(requested.unwrap_or(u32::MAX))
}

pub fn recognize(
    root: &Path,
    pdf: &[u8],
    output: &str,
    pages: &[u32],
    started: impl FnOnce(),
) -> ToolResult<()> {
    let binary = std::env::var_os("FOILFERN_MISTRAL_OCR").unwrap_or_else(|| "mistral_ocr".into());
    if std::env::var_os("MISTRAL_API_KEY").is_none_or(|key| key.is_empty()) {
        return Err(ToolError::new(
            ErrorKind::NotAvailable,
            "MISTRAL_API_KEY is unset.",
        ));
    }
    let input = root.join("input.pdf");
    std::fs::write(&input, pdf).map_err(io)?;
    let dest = store::path(root, output)?;
    let selection = pages
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let status = Handle::current().block_on(async {
        let mut child = Command::new(binary)
            .arg(&input)
            .args(["--images", "separate", "--pages", &selection, "--output"])
            .arg(&dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                ToolError::new(
                    ErrorKind::NotAvailable,
                    format!("Cannot run mistral_ocr: {e}"),
                )
            })?;
        started();
        timeout(Duration::from_secs(1000), child.wait())
            .await
            .map_err(|_| ToolError::new(ErrorKind::Cancelled, "OCR timed out."))?
            .map_err(io)
    })?;
    if !status.success() {
        return Err(ToolError::new(
            ErrorKind::Io,
            format!("mistral_ocr exited with {status}."),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_internal_targets() {
        for value in [
            "127.0.0.1",
            "169.254.169.254",
            "::1",
            "::ffff:10.0.0.5",
            "fd10::1",
            "100.64.0.1",
        ] {
            assert!(!super::public(value.parse().unwrap()));
        }
    }
}
