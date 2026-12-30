#![allow(clippy::unwrap_used)]

use super::*;

fn unit(manager: Manager, command: Command) -> Unit {
    Unit {
        command,
        manager,
        exe: "/usr/local/bin/simee".into(),
        config: "/etc/simee/host.toml".into(),
        user: "simee".into(),
        home: None,
        args: vec![],
    }
}

#[test]
fn systemd_unit_restarts_on_failure_and_stops_with_sigterm() {
    let t = unit(Manager::Systemd, Command::Serve).render().unwrap();
    assert!(t.contains("ExecStart=/usr/local/bin/simee serve --config /etc/simee/host.toml\n"), "{t}");
    for line in [
        "User=simee",
        "Restart=on-failure",
        "KillSignal=SIGTERM",
        "KillMode=process",
        "ExecReload=/bin/kill -HUP $MAINPID",
        "RestartForceExitStatus=143",
        "SuccessExitStatus=143",
        "WantedBy=multi-user.target",
    ] {
        assert!(t.lines().any(|l| l == line), "missing {line}: {t}");
    }
}

#[test]
fn launchd_plist_keeps_alive_unless_it_exits_cleanly() {
    let mut u = unit(Manager::Launchd, Command::Mcp);
    u.args = vec!["--http".into(), "127.0.0.1:8931".into()];
    u.home = Some("/Users/simee".into());
    let t = u.render().unwrap();
    assert!(t.contains("<string>dev.simee.mcp</string>"));
    assert!(t.contains("<key>UserName</key>\n  <string>simee</string>"));
    assert!(t.contains("<key>HOME</key>\n    <string>/Users/simee</string>\n  </dict>\n  <key>ProgramArguments</key>"), "{t}");
    assert!(t.contains("  <key>AbandonProcessGroup</key>\n  <true/>"));
    assert!(t.contains("<string>mcp</string>\n    <string>--config</string>"));
    assert!(t.contains("<string>127.0.0.1:8931</string>"));
    assert!(t.contains("<key>SuccessfulExit</key>\n    <false/>"));
    assert!(t.ends_with("</plist>\n"));
}

#[test]
fn awkward_characters_are_escaped_not_injected() {
    let mut u = unit(Manager::Launchd, Command::Serve);
    u.config = "/etc/a&b <c>/host.toml".into();
    assert!(u.render().unwrap().contains("/etc/a&amp;b &lt;c&gt;/host.toml"));
    let mut u = unit(Manager::Systemd, Command::Serve);
    u.config = "/etc/my dir/100%/host.toml".into();
    assert!(u.render().unwrap().contains("--config \"/etc/my dir/100%%/host.toml\"\n"));
}

#[test]
fn refuses_what_a_unit_cannot_carry() {
    let mut u = unit(Manager::Systemd, Command::Serve);
    u.exe = "simee".into();
    assert!(u.render().unwrap_err().contains("absolute"));
    let mut u = unit(Manager::Systemd, Command::Serve);
    u.exe = r"C:\Program Files\simee\simee.exe".into();
    assert!(u.render().unwrap_err().contains("absolute"));
    let mut u = unit(Manager::Systemd, Command::Serve);
    u.user = "root\nExecStartPre=/bin/x".into();
    assert!(u.render().is_err());
    u.user = String::new();
    assert!(u.render().is_err());
    let mut u = unit(Manager::Systemd, Command::Serve);
    u.args = vec!["a\nb".into()];
    assert!(u.render().unwrap_err().contains("line break"));
}

#[test]
fn names_and_paths() {
    assert_eq!(name(Command::Mcp), "simee-mcp");
    assert_eq!(path(Manager::Systemd, Command::Serve), PathBuf::from("/etc/systemd/system/simee-serve.service"));
    assert_eq!(path(Manager::Launchd, Command::Serve), PathBuf::from("/Library/LaunchDaemons/dev.simee.serve.plist"));
}

#[test]
fn both_units_give_the_server_the_stop_timeout() {
    let s = unit(Manager::Systemd, Command::Serve).render().unwrap();
    assert!(s.lines().any(|l| l == format!("TimeoutStopSec={STOP_TIMEOUT_S}")), "{s}");
    let p = unit(Manager::Launchd, Command::Serve).render().unwrap();
    assert!(p.contains(&format!("<key>ExitTimeOut</key>\n  <integer>{STOP_TIMEOUT_S}</integer>")), "{p}");
}
