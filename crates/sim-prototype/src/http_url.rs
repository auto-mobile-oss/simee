//! Whether `new URL(text)` parses to an `http:` or `https:` URL, for the `request` url rule.
//!
//! A conservative port of the WHATWG URL parser's authority handling: enough to agree with the
//! scheme, the host and the port, which is all the rule reads. A non-ASCII host is accepted as is
//! (no IDNA mapping) and nothing else about the path, query or fragment can fail a parse.

/// Characters the parser strips or ignores: leading and trailing C0 controls and space, and tab
/// and newlines anywhere.
fn cleaned(text: &str) -> String {
    text.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect()
}

/// True when the text is an absolute `http:` or `https:` URL the WHATWG parser accepts.
pub(crate) fn is_http_url(text: &str) -> bool {
    let text = cleaned(text);
    let Some((scheme, rest)) = text.split_once(':') else { return false };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }
    // A special scheme takes any run of slashes and backslashes before the authority.
    let rest = rest.trim_start_matches(['/', '\\']);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, tail)| tail);
    let (host, port) = split_port(host_port);
    port.is_none_or(valid_port) && valid_host(host)
}

fn split_port(host_port: &str) -> (&str, Option<&str>) {
    let search_from = if host_port.starts_with('[') { host_port.find(']').unwrap_or(host_port.len()) } else { 0 };
    match host_port[search_from..].find(':') {
        Some(at) => (&host_port[..search_from + at], Some(&host_port[search_from + at + 1..])),
        None => (host_port, None),
    }
}

fn valid_port(port: &str) -> bool {
    port.is_empty() || (port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u32>().is_ok_and(|p| p <= 65535))
}

fn valid_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if let Some(inner) = host.strip_prefix('[') {
        return inner
            .strip_suffix(']')
            .is_some_and(|ip| !ip.is_empty() && ip.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.'));
    }
    let Some(decoded) = percent_decode(host) else { return false };
    let forbidden =
        |c: char| c <= ' ' || c == '\u{7f}' || matches!(c, '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|' | '%');
    if decoded.is_empty() || decoded.chars().any(forbidden) {
        return false;
    }
    // A host ending in a number is an IPv4 address, which must then parse as one.
    let labels: Vec<&str> = decoded.trim_end_matches('.').split('.').collect();
    match labels.last().copied().filter(|last| number(last).is_some()) {
        Some(_) => ipv4(&labels),
        None => true,
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (bytes.get(at + 1).and_then(|b| hex(*b)), bytes.get(at + 2).and_then(|b| hex(*b)))
        {
            out.push((high * 16 + low) as u8);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// An IPv4 part: decimal, `0x` hexadecimal or leading-zero octal.
fn number(part: &str) -> Option<u64> {
    let (digits, radix) = if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        (hex, 16)
    } else if part.len() > 1 && part.starts_with('0') {
        (&part[1..], 8)
    } else {
        (part, 10)
    };
    if digits.is_empty() {
        return (radix == 16).then_some(0);
    }
    digits.bytes().all(|b| (b as char).is_digit(radix)).then(|| u64::from_str_radix(digits, radix).unwrap_or(u64::MAX))
}

fn ipv4(labels: &[&str]) -> bool {
    if labels.len() > 4 {
        return false;
    }
    let Some(parts) = labels.iter().map(|l| number(l)).collect::<Option<Vec<u64>>>() else { return false };
    let (last, init) = parts.split_last().expect("labels is never empty");
    init.iter().all(|p| *p <= 255) && *last < 256u64.pow(5 - parts.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::is_http_url;

    #[test]
    fn accepts_what_new_url_accepts() {
        for ok in [
            "https://example.com",
            "HTTPS://example.com/",
            " \thttps://example.com/\n",
            "http://[::1]/",
            "http://0177.1/",
            "https://a7.example.com:65535",
            "https://user:pass@example.com/x",
            "https:\\\\example.com/x",
            "http:example.com",
        ] {
            assert!(is_http_url(ok), "{ok}");
        }
    }

    #[test]
    fn refuses_what_new_url_refuses() {
        for bad in [
            "",
            "javascript:alert(1)",
            "https:///",
            "https://[::1",
            "example.com/x",
            "tel:+15551234567",
            "https://exa mple.com",
            "https://example.com:99999",
            "http://1.2.3.256/",
            "http://1.2.3.4.5/",
            "http://a^b/",
        ] {
            assert!(!is_http_url(bad), "{bad}");
        }
    }

    #[test]
    fn hostile_input_is_linear_and_does_not_panic() {
        let long = format!("https://{}", "a%".repeat(200_000));
        assert!(!is_http_url(&long));
        assert!(!is_http_url(&format!("https://{}", "[".repeat(100_000))));
        assert!(is_http_url(&format!("https://{}.com/", "a".repeat(200_000))));
    }
}
