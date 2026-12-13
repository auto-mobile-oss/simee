#!/usr/bin/env bash
# One-off for #4032: the throwaway Google Cloud machine that host-gpu-trial.sh runs on. COSTS MONEY.
#
#   scripts/bench/host-gpu-gcp.sh check  PROJECT [ZONE]   read-only: GPU quota, and T4s in the zone
#   scripts/bench/host-gpu-gcp.sh create PROJECT [ZONE]   one n1-standard-8 with a T4 and nested KVM
#   scripts/bench/host-gpu-gcp.sh ssh    PROJECT [ZONE] [COMMAND]
#   scripts/bench/host-gpu-gcp.sh delete PROJECT [ZONE]
#
# Google deletes the machine and its disk after 3 hours of running, whatever happens here. It gets no
# service account, so nothing on it can reach the project.
set -euo pipefail
[ $# -ge 2 ] || { sed -n '2,11p' "$0"; exit 2; }
action=$1 project=$2 zone=${3:-us-central1-a} name=simee-gpu-trial
region=${zone%-*}
g=(gcloud --project "$project" compute)
case $action in
  check)
    "${g[@]}" project-info describe --flatten='quotas[]' --filter='quotas.metric=GPUS_ALL_REGIONS' \
      --format='table(quotas.metric,quotas.limit,quotas.usage)'
    "${g[@]}" regions describe "$region" --flatten='quotas[]' --filter='quotas.metric=NVIDIA_T4_GPUS' \
      --format='table(quotas.metric,quotas.limit,quotas.usage)'
    "${g[@]}" accelerator-types list --filter="name=nvidia-tesla-t4 AND zone:$zone"
    ;;
  create)
    "${g[@]}" instances create "$name" --zone "$zone" \
      --machine-type n1-standard-8 --accelerator type=nvidia-tesla-t4,count=1 \
      --enable-nested-virtualization --min-cpu-platform 'Intel Skylake' \
      --maintenance-policy TERMINATE --max-run-duration 3h --instance-termination-action DELETE \
      --image-family ubuntu-2404-lts-amd64 --image-project ubuntu-os-cloud \
      --boot-disk-size 100GB --boot-disk-type pd-ssd --boot-disk-auto-delete \
      --no-service-account --no-scopes
    ;;
  ssh)
    if [ $# -ge 4 ]; then "${g[@]}" ssh "$name" --zone "$zone" --command "$4"; else "${g[@]}" ssh "$name" --zone "$zone"; fi
    ;;
  delete) "${g[@]}" instances delete "$name" --zone "$zone" ;;
  *) echo "unknown action $action" >&2; exit 2 ;;
esac
