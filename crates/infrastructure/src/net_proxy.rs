//! Apply the OS user proxy when explicit proxy environment variables are unset.
use reqwest::blocking::ClientBuilder;
#[cfg(any(windows, test))]
use reqwest::{NoProxy, Proxy};

#[cfg(windows)]
fn has_env_proxy() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .into_iter()
    .any(|key| std::env::var_os(key).is_some_and(|val| !val.is_empty()))
}

#[cfg(any(windows, test))]
fn ensure_scheme(endpoint: &str) -> String {
    let trimmed = endpoint.trim();
    if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    }
}

/// Extract `(http_proxy, https_proxy)` URLs from a WinINET `ProxyServer` string.
#[cfg(any(windows, test))]
fn parse_proxy_server(raw: &str) -> Option<(Option<String>, Option<String>)> {
    let mut global = None;
    let mut http = None;
    let mut https = None;
    for part in raw.split([';', ' ', '\t', '\r', '\n']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((scheme, target)) = part.split_once('=') {
            let target = target.trim();
            if target.is_empty() {
                continue;
            }
            if scheme.eq_ignore_ascii_case("https") {
                https = Some(ensure_scheme(target));
            } else if scheme.eq_ignore_ascii_case("http") {
                http = Some(ensure_scheme(target));
            }
        } else if global.is_none() {
            global = Some(ensure_scheme(part));
        }
    }
    if https.is_some() || http.is_some() {
        let resolved_https = https.clone().or_else(|| http.clone());
        let resolved_http = http.or(https);
        Some((resolved_http, resolved_https))
    } else {
        global.map(|url| (Some(url.clone()), Some(url)))
    }
}

#[cfg(any(windows, test))]
fn format_no_proxy(override_list: Option<&str>) -> String {
    let mut rules = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    if let Some(raw) = override_list {
        for item in raw.split(';') {
            let token = item.trim();
            if token.is_empty() || token.eq_ignore_ascii_case("<local>") {
                continue;
            }
            let mapped = match token {
                "127.*" => "127.0.0.0/8",
                "10.*" => "10.0.0.0/8",
                "192.168.*" => "192.168.0.0/16",
                _ if token.starts_with("*.") && !token[2..].contains('*') => &token[1..],
                _ if !token.contains('*') => token,
                _ => continue,
            };
            if !rules.iter().any(|existing| existing == mapped) {
                rules.push(mapped.to_owned());
            }
        }
    }
    rules.join(",")
}

#[cfg(any(windows, test))]
pub(crate) fn apply_proxy_settings(
    mut builder: ClientBuilder,
    raw_server: &str,
    raw_override: Option<&str>,
) -> ClientBuilder {
    let Some((http_url, https_url)) = parse_proxy_server(raw_server) else {
        return builder;
    };
    let bypass = format_no_proxy(raw_override);
    if http_url == https_url {
        if let Some(proxy) = https_url.as_deref().and_then(|url| Proxy::all(url).ok()) {
            return builder.proxy(proxy.no_proxy(NoProxy::from_string(&bypass)));
        }
        return builder;
    }
    if let Some(proxy) = http_url.as_deref().and_then(|url| Proxy::http(url).ok()) {
        builder = builder.proxy(proxy.no_proxy(NoProxy::from_string(&bypass)));
    }
    if let Some(proxy) = https_url.as_deref().and_then(|url| Proxy::https(url).ok()) {
        builder = builder.proxy(proxy.no_proxy(NoProxy::from_string(&bypass)));
    }
    builder
}

pub(crate) fn apply(builder: ClientBuilder) -> ClientBuilder {
    #[cfg(windows)]
    if !has_env_proxy() {
        return match bdm_windows_fs::system_proxy_settings() {
            Some((server, bypass)) => apply_proxy_settings(builder, &server, bypass.as_deref()),
            None => builder,
        };
    }
    builder
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Duration,
    };

    #[test]
    fn parses_bare_and_per_scheme_windows_proxy_strings() {
        assert_eq!(
            parse_proxy_server("127.0.0.1:7897"),
            Some((
                Some("http://127.0.0.1:7897".into()),
                Some("http://127.0.0.1:7897".into()),
            ))
        );
        assert_eq!(
            parse_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892"),
            Some((
                Some("http://127.0.0.1:7890".into()),
                Some("http://127.0.0.1:7891".into()),
            ))
        );
        assert_eq!(parse_proxy_server("   "), None);
    }

    #[test]
    fn maps_wininet_override_tokens_and_keeps_loopback_direct() {
        let bypass = format_no_proxy(Some("localhost;127.*;192.168.*;*.local;<local>"));
        assert!(bypass.contains("localhost"));
        assert!(bypass.contains("127.0.0.1"));
        assert!(bypass.contains("127.0.0.0/8"));
        assert!(bypass.contains("192.168.0.0/16"));
        assert!(bypass.contains(".local"));
        assert!(!bypass.contains("<local>"));
    }

    #[test]
    fn https_only_client_tunnels_through_http_system_proxy_and_bypasses_loopback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buf = [0u8; 512];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            req
        });

        let client = apply_proxy_settings(
            reqwest::blocking::Client::builder()
                .https_only(true)
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(5)),
            &addr.to_string(),
            Some("localhost;127.*;<local>"),
        )
        .build()
        .unwrap();

        let _ = client.get("https://danbooru.donmai.us/tags.json").send();
        let captured = handle.join().unwrap();
        assert!(
            captured.starts_with("CONNECT danbooru.donmai.us:443 HTTP/1.1"),
            "unexpected proxy request: {captured}"
        );
    }
}
