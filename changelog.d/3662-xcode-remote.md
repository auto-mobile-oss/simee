---
kind: added
---
`simee tooling xcode install 27.2 --from <address>` (`tooling_xcode {action: "install", from}`) downloads the `.xip` from your own `https` server, or from `s3://bucket/key.xip` or `s3://bucket/prefix/` with the credentials and the endpoint of the shared runtime cache, and installs it with the same checks as a local file. The `.xip` of every install, and of a setup plan, must now also have the `xcode_xip_sha256` of the project's `.simee/tooling.toml` when the project asks for that release; one that differs from `--xip-sha256` is refused. An install that no digest was compared for says so in `note` (#3662).
