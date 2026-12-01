//! Where a viewer plays a stream (#266): the WHEP URL that goes with a WHIP URL.
//!
//! A media server that takes WHIP at `…/<path>/whip` serves WHEP at `…/<path>/whep` (MediaMTX does,
//! on the same WebRTC port). So the URL is only offered when the publish URL follows that
//! convention, and the server's port is the publish port: a server with separate ports gives the
//! player's port by hand. The URL is meant to be shared with viewers, so it carries none of the
//! publisher's credentials: no `user:pass@`, no query string, no fragment.

/// The WHEP URL beside `whip_url` (`http://h:8889/sim/whip` → `http://h:8889/sim/whep`), or
/// `None` when the path doesn't end in a `whip` segment. The query string, fragment and
/// `user:pass@` are dropped: they can carry the publisher's credentials.
pub fn whep_url(whip_url: &str) -> Option<String> {
    let base = whip_url.split(['?', '#']).next().unwrap_or(whip_url);
    let (head, last) = base.trim_end_matches('/').rsplit_once('/')?;
    // `http://host` alone has no path: the segment before the last slash is the scheme's.
    if !last.eq_ignore_ascii_case("whip") || head.ends_with('/') || !head.contains("://") {
        return None;
    }
    let (scheme, rest) = head.split_once("://")?;
    // The authority ends at the first `/`; userinfo is whatever precedes its last `@`.
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let path = if path.is_empty() { String::new() } else { format!("/{path}") };
    Some(format!("{scheme}://{host}{path}/whep"))
}

#[cfg(test)]
mod tests {
    use super::whep_url;

    #[test]
    fn a_whip_path_maps_to_the_whep_path_beside_it() {
        assert_eq!(whep_url("http://127.0.0.1:8889/sim/whip").as_deref(), Some("http://127.0.0.1:8889/sim/whep"));
        assert_eq!(whep_url("https://live.example.com/a/b/whip/").as_deref(), Some("https://live.example.com/a/b/whep"));
    }

    #[test]
    fn the_shared_url_carries_no_credentials() {
        for (whip, whep) in [
            ("https://h/p/whip?token=s3cret", "https://h/p/whep"),
            ("https://h/p/whip/?x=1#frag", "https://h/p/whep"),
            ("https://user:pass@h:8889/p/whip", "https://h:8889/p/whep"),
            ("https://u:p@h/a/b/whip?k=v", "https://h/a/b/whep"),
            ("https://a@b@h/p/whip", "https://h/p/whep"),
        ] {
            assert_eq!(whep_url(whip).as_deref(), Some(whep), "{whip}");
        }
    }

    #[test]
    fn other_urls_have_no_whep_twin() {
        for url in ["http://h/sim/ingest", "http://h/whipper", "http://h/sim/whip/session-0", "http://whip", "http://h//whip", "whip", ""] {
            assert_eq!(whep_url(url), None, "{url}");
        }
    }
}
