#!/usr/bin/env bash
# One-off for #4032: the throwaway AWS machine that host-gpu-trial.sh runs on. COSTS MONEY
# (g4dn.metal, about $8 an hour).
#
#   scripts/bench/host-gpu-aws.sh check   read-only: who is signed in, GPU quota, where the type is sold
#   scripts/bench/host-gpu-aws.sh create  one g4dn.metal: bare metal (so KVM works) with NVIDIA T4s
#   scripts/bench/host-gpu-aws.sh ssh [COMMAND...]
#   scripts/bench/host-gpu-aws.sh delete  terminate it, then remove its firewall rule
#
# AWS_REGION picks the region (default us-east-1). The machine shuts itself down after 3 hours, and a
# shutdown terminates it and deletes its disk. It gets no IAM role. SSH is open to this computer's
# address only, with a key made for this machine and kept in $state.
set -euo pipefail
export AWS_REGION=${AWS_REGION:-us-east-1} AWS_PAGER=""
type=g4dn.metal name=simee-gpu-trial
state=${GPU_AWS_STATE:-$HOME/.cache/simee-gpu-trial}
key=$state/id_ed25519
ec2() { aws ec2 "$@" --output text; }
# Every machine of this name that is still costing something.
running() {
  ec2 describe-instances --filters "Name=tag:Name,Values=$name" \
    Name=instance-state-name,Values=pending,running,stopping,stopped --query 'Reservations[].Instances[].InstanceId'
}
case ${1:-} in
  check)
    aws sts get-caller-identity --query Arn --output text
    echo "G-family vCPUs allowed, on demand (needs 96):"
    aws service-quotas get-service-quota --service-code ec2 --quota-code L-DB2E81BA --query Quota.Value --output text
    echo "zones selling $type in $AWS_REGION:"
    ec2 describe-instance-type-offerings --location-type availability-zone \
      --filters "Name=instance-type,Values=$type" --query 'InstanceTypeOfferings[].Location'
    echo "machines of this trial: $(running)"
    ;;
  create)
    [ -z "$(running)" ] || { echo "already there: $(running)" >&2; exit 1; }
    mkdir -p "$state"
    chmod 700 "$state"
    [ -f "$key" ] || ssh-keygen -q -t ed25519 -N '' -C "$name" -f "$key"
    cat >"$state/user-data" <<EOF
#cloud-config
ssh_authorized_keys:
  - $(cat "$key.pub")
bootcmd:
  - [shutdown, -P, "+180"]
EOF
    image=$(aws ssm get-parameter --query Parameter.Value --output text \
      --name /aws/service/canonical/ubuntu/server/24.04/stable/current/amd64/hvm/ebs-gp3/ami-id)
    zone=$(ec2 describe-instance-type-offerings --location-type availability-zone \
      --filters "Name=instance-type,Values=$type" --query 'InstanceTypeOfferings[0].Location')
    subnet=$(ec2 describe-subnets --filters Name=default-for-az,Values=true "Name=availability-zone,Values=$zone" \
      --query 'Subnets[0].SubnetId')
    vpc=$(ec2 describe-subnets --subnet-ids "$subnet" --query 'Subnets[0].VpcId')
    ip=$(curl -4 -sSf https://checkip.amazonaws.com)
    group=$(ec2 create-security-group --group-name "$name" --description "SSH for the simee GPU trial" --vpc-id "$vpc" \
      --query GroupId)
    ec2 authorize-security-group-ingress --group-id "$group" --protocol tcp --port 22 --cidr "$ip/32" >/dev/null
    ec2 run-instances --image-id "$image" --instance-type "$type" --count 1 --subnet-id "$subnet" \
      --security-group-ids "$group" --associate-public-ip-address --user-data "file://$state/user-data" \
      --instance-initiated-shutdown-behavior terminate --metadata-options HttpTokens=required \
      --block-device-mappings 'DeviceName=/dev/sda1,Ebs={VolumeSize=100,VolumeType=gp3,DeleteOnTermination=true}' \
      --tag-specifications "ResourceType=instance,Tags=[{Key=Name,Value=$name}]" --query 'Instances[0].InstanceId'
    ;;
  ssh)
    shift
    host=$(ec2 describe-instances --instance-ids "$(running)" --query 'Reservations[0].Instances[0].PublicIpAddress')
    exec ssh -i "$key" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="$state/known_hosts" \
      "ubuntu@$host" "$@"
    ;;
  delete)
    id=$(running)
    if [ -n "$id" ]; then
      ec2 terminate-instances --instance-ids "$id" --query 'TerminatingInstances[].CurrentState.Name'
      aws ec2 wait instance-terminated --instance-ids "$id"
    fi
    ec2 delete-security-group --group-name "$name"
    ;;
  *) sed -n '2,13p' "$0"; exit 2 ;;
esac
