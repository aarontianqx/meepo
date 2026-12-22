use super::{DOWNLOAD, Fault};
use reqwest::{Client, Url};
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

pub(super) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && a != 0
                && a < 224
                && !matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (198, 18..=19, _) | (192, 0, 0) | (192, 88, 99)
                )
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..0x4000).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && (a & 0xfff0) != 0x3ff0
        }
    }
}

fn blocked() -> Fault {
    Fault::new(
        "blocked",
        "Only public HTTP(S) URLs without credentials are allowed.",
    )
}
pub(super) struct Page {
    pub url: Url,
    pub format: &'static str,
    pub encoding: &'static encoding_rs::Encoding,
    pub data: Vec<u8>,
}
pub(super) async fn get(mut url: Url) -> Result<Page, Fault> {
    for hop in 0..=5 {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(blocked());
        }
        let host = url.host_str().ok_or_else(blocked)?.trim_matches(['[', ']']);
        let port = url.port_or_known_default().ok_or_else(blocked)?;
        let start = Instant::now();
        let addresses: Vec<_> = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| Fault::new("dns_timeout", "Try another source."))?
        .map_err(|_| Fault::new("dns", "Check the host or try another source."))?
        .collect();
        let resolved = Instant::now();
        if addresses.is_empty() || addresses.iter().any(|a| !public(a.ip())) {
            return Err(blocked());
        }
        // A worker can delegate the final DNS and peer checks to a trusted egress proxy.
        let proxy = std::env::var("MEEPO_FETCH_PROXY").ok();
        let mut builder = Client::builder().no_proxy();
        if let Some(value) = &proxy {
            let endpoint = Url::parse(value)
                .map_err(|_| Fault::new("proxy", "Worker proxy configuration is invalid."))?;
            if !matches!(endpoint.scheme(), "http" | "https")
                || !endpoint.username().is_empty()
                || endpoint.password().is_some()
            {
                return Err(Fault::new(
                    "proxy",
                    "Worker proxy configuration is invalid.",
                ));
            }
            builder = builder.proxy(
                reqwest::Proxy::all(endpoint)
                    .map_err(|_| Fault::new("proxy", "Worker proxy configuration is invalid."))?,
            );
        }
        let client = builder
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(9))
            .read_timeout(Duration::from_secs(12))
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(|_| Fault::new("client", "HTTP client unavailable."))?;
        let mut response = client
            .get(url.clone())
            .header("Accept-Encoding", "identity")
            .header("User-Agent", "Meepo/1.0")
            .send()
            .await
            .map_err(|e| {
                let kind = match (e.is_connect(), e.is_timeout()) {
                    (true, true) => "connect_timeout",
                    (true, false) => "connect",
                    (false, true) => "response_timeout",
                    _ => "request",
                };
                Fault::new(
                    kind,
                    if proxy.is_some() {
                        "Request via worker proxy failed. Try another source."
                    } else {
                        "Direct request failed. Try another source."
                    },
                )
            })?;
        if proxy.is_none()
            && !response
                .remote_addr()
                .is_some_and(|a| addresses.contains(&a))
        {
            return Err(blocked());
        }
        let headers = Instant::now();
        let status = response.status();
        tracing::debug!(
            hop,
            dns_ms = (resolved - start).as_millis(),
            headers_ms = (headers - resolved).as_millis(),
            status = status.as_u16(),
            "web response"
        );
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if hop == 5 {
                return Err(Fault::new("redirect_limit", "Too many redirects."));
            }
            let mut next = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| url.join(v).ok())
                .filter(|v| v.as_str().len() <= 8192)
                .ok_or_else(|| Fault::new("redirect", "Invalid redirect."))?;
            if next.fragment().is_none() {
                next.set_fragment(url.fragment())
            }
            if next.as_str().len() > 8192 {
                return Err(Fault::new("redirect", "Redirect too long."));
            }
            url = next;
            continue;
        }
        if !status.is_success() {
            return Err(Fault::http(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|n| n > DOWNLOAD as u64)
        {
            return Err(Fault::oversize());
        }
        let mut mime = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';');
        let format = match mime
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "text/html" | "application/xhtml+xml" => "html",
            "text/plain" => "text",
            "text/markdown" | "text/x-markdown" => "markdown",
            _ => {
                return Err(Fault::new(
                    "unsupported_format",
                    "Read a public HTML, Markdown or plain text source.",
                ));
            }
        };
        let encoding = mime
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("charset"))
            .and_then(|(_, v)| {
                encoding_rs::Encoding::for_label(v.trim().trim_matches(['"', '\'']).as_bytes())
            })
            .unwrap_or(encoding_rs::UTF_8);
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| {
            Fault::new(
                if e.is_timeout() {
                    "download_timeout"
                } else {
                    "download"
                },
                "Download interrupted. Try another source.",
            )
        })? {
            if data.len() + chunk.len() > DOWNLOAD {
                return Err(Fault::oversize());
            }
            data.extend_from_slice(&chunk);
        }
        tracing::debug!(
            download_ms = headers.elapsed().as_millis(),
            bytes = data.len(),
            "web download"
        );
        return Ok(Page {
            url,
            format,
            encoding,
            data,
        });
    }
    Err(Fault::new("redirect_limit", "Too many redirects."))
}
