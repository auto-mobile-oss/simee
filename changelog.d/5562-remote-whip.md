---
kind: added
---
`stream_start` publishes to `https` WHIP endpoints on any host, with the certificate checked against the public authorities; a server with a private CA's certificate is refused. `allow_plaintext: true` (`simee stream start --allow-plaintext`) also takes plaintext `http` to a host other than this one, never with a token: the token is not sent in the clear off the host, after a redirect either.
