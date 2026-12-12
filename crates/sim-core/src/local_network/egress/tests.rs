#![allow(clippy::unwrap_used)]

use super::*;

const FIXTURE: &str = include_str!("../../../testdata/prototype-egress-policy/addresses.json");

fn fixture() -> (Strict, u16, Vec<(String, AddressClass)>) {
    let v: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
    let ports: Vec<u16> = v["daemonPorts"].as_array().unwrap().iter().map(|p| p.as_u64().unwrap() as u16).collect();
    let ordinary = v["ordinaryPort"].as_u64().unwrap() as u16;
    let mut all = Vec::new();
    for (kind, class) in [("public", AddressClass::Public), ("private", AddressClass::Private), ("blocked", AddressClass::Blocked)] {
        for a in v["classes"][kind].as_array().unwrap() {
            all.push((a.as_str().unwrap().to_string(), class));
        }
    }
    (Strict { daemon_ports: ports }, ordinary, all)
}

#[test]
fn every_fixture_address_gets_its_class_and_port_rule() {
    let (policy, ordinary, all) = fixture();
    assert!(all.len() >= 230, "{} addresses", all.len());
    for (addr, class) in all {
        assert_eq!(classify(&addr), class, "{addr}");
        assert_eq!(policy.permits_address(&addr, ordinary), class != AddressClass::Blocked, "{addr}");
        for &p in &policy.daemon_ports {
            assert_eq!(policy.permits_address(&addr, p), class == AddressClass::Public, "{addr}:{p}");
        }
    }
}

#[test]
fn invalid_scoped_and_non_unicast_are_blocked() {
    for a in ["not-an-ip", "127.1", "fe80::1%en0", "224.0.0.1", "255.255.255.255", "ff02::1", "01.1.1.1"] {
        assert_eq!(classify(a), AddressClass::Blocked, "{a}");
    }
}

#[test]
fn hostnames() {
    let p = Strict::default();
    for h in ["localhost", "LOCALHOST.", "a.localhost", "foo.LocalHost."] {
        assert!(!p.permits_hostname(h), "{h}");
    }
    for h in ["example.test", "localhost.example", "notlocalhost"] {
        assert!(p.permits_hostname(h), "{h}");
    }
}

#[test]
fn check_url_checks_literals_before_resolving() {
    let (policy, ordinary, _) = fixture();
    for h in ["127.0.0.1", "[::1]", "[::ffff:127.0.0.1]", "[64:ff9b:1::808:808]", "10.0.2.2", "localhost", "foo.localhost."] {
        assert_eq!(check_url(h, ordinary, &policy), Err(REFUSED), "{h}");
    }
    for h in ["8.8.8.8", "10.1.2.3", "[2606:4700:4700::1111]", "[::ffff:808:808]", "example.test"] {
        assert_eq!(check_url(h, ordinary, &policy), Ok(()), "{h}");
    }
    assert_eq!(check_url("192.168.1.10", 3000, &policy), Err(REFUSED));
    assert_eq!(check_url("8.8.8.8", 3000, &policy), Ok(()));
}

#[test]
fn destination_port_defaults_by_scheme() {
    let got: Vec<u16> = [("http", None), ("https", None), ("ws", None), ("wss", None), ("wss", Some(8443))]
        .iter()
        .map(|&(s, p)| destination_port(s, p))
        .collect();
    assert_eq!(got, [80, 443, 80, 443, 8443]);
    let only443 = Strict { daemon_ports: vec![443] };
    let only80 = Strict { daemon_ports: vec![80] };
    let port = destination_port("wss", None);
    assert_eq!(check_url("192.168.1.2", port, &only443), Err(REFUSED));
    assert_eq!(check_url("192.168.1.2", port, &only80), Ok(()));
}
