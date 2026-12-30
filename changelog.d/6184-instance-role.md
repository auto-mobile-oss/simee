---
kind: added
---
A runtime cache in a bucket works on an EC2 Mac that has only its instance role and no AWS CLI: set `SIMEE_RUNTIME_CACHE_CREDENTIALS=instance` on the host, and `simee tooling stage` and `simee tooling xcode install --from s3://…` take the role's credentials, and the region, from the instance metadata service (IMDSv2 only). Without the setting simee never asks that service (#6184).
