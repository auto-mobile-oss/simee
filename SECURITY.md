# Security

## Report a vulnerability

Use GitHub's private reporting:
[report a vulnerability](https://github.com/auto-mobile-oss/simee/security/advisories/new). Only the
maintainer sees it. Don't open a public issue, and don't put the details in a comment.

Say in the report:

- the version (`simee --version`) or commit, and the host's OS and chip;
- the steps to reproduce it, as plain text with no binaries or archives attached;
- what someone gains by it, and what they need to have first (a page the user opens, an app in the
  device, an account on the same machine);
- what you saw happen, kept apart from what you read in the source.

A report made with an AI tool is fine if you ran the reproduction yourself. Scanner output without one
gets closed. There is no bounty and no promised response time.

## Supported versions

The latest release and `main`. simee is before 1.0, so a fix ships in the next release and older ones
don't get it.

## What counts

- A guest or an app in a device that reads, writes or runs something on the host it wasn't given.
- A web page, another user on the machine or a host on the network that reaches simee's API socket, its
  MCP server or a device without the access simee's docs describe.
- A crafted file (a bundle, image, recording, trace or plan) that does more than fail to open.
- A download that simee accepts although its checksum or signature is wrong.

These don't: anything a process running as the same user could already do without simee; a device's own
weak spots (its images are the vendors'); a feature that injects into, inspects or shapes a device's
traffic because its user asked it to; an advisory for a dependency in code simee can't reach.
