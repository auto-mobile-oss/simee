//! Where a viewer plays a stream (#266): the WHEP URL that goes with a WHIP URL.
//!
//! A media server that takes WHIP at `…/<path>/whip` serves WHEP at `…/<path>/whep` (MediaMTX does,
//! with WHEP on its own port, which the caller can't know). So the URL is only offered when the
//! publish URL follows that convention, and the server's port is the publish port: a server with
//! separate ports gives the player's port by hand.

/// The WHEP URL beside `whip_url` (`http://h:8889/sim/whip` → `http://h:8889/sim/whep`), or
/// `None` when the path doesn't end in a `whip` segment. Any query string stays.
pub fn whep_url(whip_url: &str) -> Option<String> {
    let (base, query) = match whip_url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (whip_url, None),
    };
    let (head, last) = base.trim_end_matches('/').rsplit_once('/')?;
    // `http://host` alone has no path: the segment before the last slash is the scheme's.
    if !last.eq_ignore_ascii_case("whip") || head.ends_with('/') || !head.contains("://") {
        return None;
    }
    Some(match query {
        Some(q) => format!("{head}/whep?{q}"),
        None => format!("{head}/whep"),
    })
}

#[cfg(test)]
mod tests {
    use super::whep_url;

    #[test]
    fn a_whip_path_maps_to_the_whep_path_beside_it() {
        assert_eq!(whep_url("http://127.0.0.1:8889/sim/whip").as_deref(), Some("http://127.0.0.1:8889/sim/whep"));
        assert_eq!(whep_url("https://live.example.com/a/b/whip/").as_deref(), Some("https://live.example.com/a/b/whep"));
        assert_eq!(whep_url("https://h/p/whip?x=1").as_deref(), Some("https://h/p/whep?x=1"));
    }

    #[test]
    fn other_urls_have_no_whep_twin() {
        for url in ["http://h/sim/ingest", "http://h/whipper", "http://h/sim/whip/session-0", "http://whip", "http://h//whip", "whip", ""] {
            assert_eq!(whep_url(url), None, "{url}");
        }
    }
}
