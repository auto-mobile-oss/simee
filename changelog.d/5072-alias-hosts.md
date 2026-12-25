---
kind: fixed
---
iOS `network_shape` rules for a hostname that is a DNS alias (such as `www.apple.com`) now match its connections: a rule that kept such a host online while everything else was offline still refused them with -1004.
