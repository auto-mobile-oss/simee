---
kind: added
---
The shared cache of iOS runtimes can be a bucket: `s3://bucket/prefix` for `--cache` or `SIMEE_RUNTIME_CACHE`, on AWS or on the S3-compatible store the host names in `SIMEE_RUNTIME_CACHE_ENDPOINT`. Credentials come from the environment or the AWS CLI (version 2), and simee only reads the bucket. For every runtime download, addresses go to curl on its standard input, messages show them without the query, and a `.curlrc` is no longer read (#6014, docs/farm.md "A shared runtime cache").
