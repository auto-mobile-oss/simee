#!/usr/bin/env python3
"""Measures simee on EC2 and takes everything down again (#5619). It costs money.

  session.py plan                                         what it may cost; talks to nobody
  session.py --approved A --profile P --dir D guard       the roles and the clean-up, tried out on a throwaway stack
  session.py --approved A --profile P --dir D go virtual --simee DIR
  session.py --approved A --profile P --dir D go metal --simee DIR      only after `go virtual` passed
  session.py --approved A --profile P --dir D cleanup     deletes it all, then lists what is left
  session.py --profile P --dir D left                     only lists

`--approved` names the option the account's owner said yes to: B has no bare metal. Nothing outside
APPROVED can be started. `--dir` keeps the session's state, key, logs and results; use the same one throughout.
<DIR> of --simee holds `simee` and `emu` for x86_64 Linux.

What stops an instance: its own timer from the first boot; a schedule at AWS, made before the instance, that
deletes its CloudFormation stack every 15 minutes from the limit on; and this script, whatever happens to it
short of being killed. Volumes have a schedule of their own.
"""

import argparse
import datetime as dt
import json
import os
import pathlib
import subprocess
import sys
import time
import urllib.request

REGION = "us-east-2"
TAG = {"Key": "simee", "Value": "ec2-session"}
PREFIX = "simee-ec2-"
# Dollars per hour, on demand: spot's own limit is this price too, and every hour is counted at it.
# From AWS's price file for us-east-2 published 2026-12-24.
PRICE = {"c8id.8xlarge": 1.77408, "c5d.metal": 4.608}
APPROVED = {"A": {"c8id.8xlarge": 4.0, "c5d.metal": 2.0}, "B": {"c8id.8xlarge": 4.0}}
LIMIT = {"A": 20, "B": 10}
# What each instance is and how many hours it may have.
STEPS = {
    "virtual-1": ("c8id.8xlarge", 2.5),
    "virtual-2": ("c8id.8xlarge", 1.5),
    "metal-1": ("c5d.metal", 2.0),
}
ROOT_GB = 30
VOLUMES = {"ssd": ("gp3", 160), "hdd": ("st1", 125)}
VOLUME_HOURS = 24
GB_MONTH = {"gp3": 0.08, "st1": 0.045}
NOTICE_MINUTES = 10  # AWS's Fault Injection Service, $0.10 a minute
MARGIN = dt.timedelta(minutes=10)  # the schedule fires this long before the approved hours end
DEVICES, ROUNDS = 16, 3
AMI = "/aws/service/canonical/ubuntu/server/24.04/stable/current/amd64/hvm/ebs-gp3/ami-id"
HERE = pathlib.Path(__file__).resolve().parent


class Stop(Exception):
    """Says why the session can't go on."""


def utc():
    return dt.datetime.now(dt.timezone.utc).replace(microsecond=0)


def cost(option):
    hours = APPROVED[option]
    rows = [(f"{t}, {h:g} h at ${PRICE[t]:g}", PRICE[t] * h) for t, h in hours.items()]
    disks = [*VOLUMES.values(), *(("gp3", ROOT_GB) for s in STEPS.values() if s[0] in hours)]
    rows.append((f"{sum(g for _, g in disks)} GB of EBS for a day", sum(GB_MONTH[k] * g for k, g in disks) / 30))
    rows.append((f"spot notices, {NOTICE_MINUTES} min", NOTICE_MINUTES * 0.10))
    rows.append(("public IPv4 addresses", 0.005 * sum(hours.values())))
    return rows


def plan():
    for option, limit in LIMIT.items():
        rows = cost(option)
        total = sum(c for _, c in rows)
        print(f"Option {option}, limit ${limit}:")
        for name, dollars in rows:
            print(f"  {name:36} ${dollars:6.2f}")
        print(f"  {'at most, before tax':36} ${total:6.2f}")
        if total > limit:
            raise Stop(f"option {option} can cost more than its limit")


# --- templates ---------------------------------------------------------------------------------------------


def role(service, statements):
    trust = {"Effect": "Allow", "Principal": {"Service": service}, "Action": "sts:AssumeRole"}
    trust["Condition"] = {"StringEquals": {"aws:SourceAccount": {"Ref": "AWS::AccountId"}}}
    return {
        "Type": "AWS::IAM::Role",
        "Properties": {
            "AssumeRolePolicyDocument": {"Version": "2012-10-17", "Statement": [trust]},
            "Policies": [
                {"PolicyName": "only-this", "PolicyDocument": {"Version": "2012-10-17", "Statement": statements}}
            ],
            "Tags": [TAG],
        },
    }


def guard_template():
    """The clean-up's role, and the spot notice. Neither can touch what doesn't carry the tag."""
    tagged = {"StringEquals": {"aws:ResourceTag/simee": TAG["Value"], "aws:RequestedRegion": REGION}}
    stacks = {"Fn::Sub": f"arn:${{AWS::Partition}}:cloudformation:{REGION}:${{AWS::AccountId}}:stack/{PREFIX}*"}
    instances = {"Fn::Sub": f"arn:${{AWS::Partition}}:ec2:{REGION}:${{AWS::AccountId}}:instance/*"}
    deletes = ["TerminateInstances", "DeleteVolume", "DeleteSecurityGroup", "DeleteKeyPair", "DeleteLaunchTemplate"]
    return {
        "Resources": {
            "Deleter": role(
                "scheduler.amazonaws.com",
                [
                    {
                        "Effect": "Allow",
                        "Action": ["cloudformation:DeleteStack", "cloudformation:DescribeStacks"],
                        "Resource": stacks,
                    },
                    {"Effect": "Allow", "Action": "ec2:Describe*", "Resource": "*"},
                    {
                        "Effect": "Allow",
                        "Action": [f"ec2:{d}" for d in deletes],
                        "Resource": "*",
                        "Condition": tagged,
                    },
                ],
            ),
            "Interrupter": role(
                "fis.amazonaws.com",
                [
                    {
                        "Effect": "Allow",
                        "Action": "ec2:SendSpotInstanceInterruptions",
                        "Resource": instances,
                        "Condition": tagged,
                    },
                    {"Effect": "Allow", "Action": "ec2:DescribeInstances", "Resource": "*"},
                ],
            ),
            "Notice": {
                "Type": "AWS::FIS::ExperimentTemplate",
                "Properties": {
                    "Description": "Two minutes' notice for simee's spot instance",
                    "RoleArn": {"Fn::GetAtt": ["Interrupter", "Arn"]},
                    "StopConditions": [{"Source": "none"}],
                    "Targets": {
                        "one": {
                            "ResourceType": "aws:ec2:spot-instance",
                            "ResourceTags": {TAG["Key"]: TAG["Value"]},
                            "Filters": [{"Path": "State.Name", "Values": ["running"]}],
                            "SelectionMode": "COUNT(1)",
                        }
                    },
                    "Actions": {
                        "interrupt": {
                            "ActionId": "aws:ec2:send-spot-instance-interruptions",
                            "Parameters": {"durationBeforeInterruption": "PT2M"},
                            "Targets": {"SpotInstances": "one"},
                        }
                    },
                    "Tags": {TAG["Key"]: TAG["Value"], "Name": "simee-ec2-notice"},
                },
            },
        },
        "Outputs": {
            "Deleter": {"Value": {"Fn::GetAtt": ["Deleter", "Arn"]}},
            "Notice": {"Value": {"Ref": "Notice"}},
        },
    }


def volume(zone, kind, size):
    return {
        "Type": "AWS::EC2::Volume",
        "DeletionPolicy": "Delete",
        "Properties": {"AvailabilityZone": zone, "VolumeType": kind, "Size": size, "Encrypted": True, "Tags": [TAG]},
    }


def volumes_template(zone):
    return {
        "Resources": {name: volume(zone, *v) for name, v in VOLUMES.items()},
        "Outputs": {name: {"Value": {"Ref": name}} for name in VOLUMES},
    }


def launch_data(kind, ami, minutes):
    """The launch template's data, in the EC2 API's own words."""
    # The timer comes first, so that nothing after it can keep it from being set.
    user_data = f"#!/bin/sh\nshutdown -P +{minutes}\n"
    data = {
        "ImageId": ami,
        "InstanceType": kind,
        "InstanceInitiatedShutdownBehavior": "terminate",
        "InstanceMarketOptions": {
            "MarketType": "spot",
            "SpotOptions": {"SpotInstanceType": "one-time", "InstanceInterruptionBehavior": "terminate"},
        },
        "MetadataOptions": {"HttpTokens": "required", "HttpEndpoint": "enabled"},
        "BlockDeviceMappings": [
            {
                "DeviceName": "/dev/sda1",
                "Ebs": {"VolumeSize": ROOT_GB, "VolumeType": "gp3", "Encrypted": True, "DeleteOnTermination": True},
            }
        ],
        "UserData": {"Fn::Base64": user_data},
        "TagSpecifications": [{"ResourceType": r, "Tags": [TAG]} for r in ("instance", "volume")],
    }
    if ".metal" not in kind:
        data["CpuOptions"] = {"NestedVirtualization": "enabled"}
    return data


def access(vpc, address, public_key):
    """SSH from one address only, with a key made for this session."""
    ssh = {"IpProtocol": "tcp", "FromPort": 22, "ToPort": 22, "CidrIp": f"{address}/32"}
    return {
        "Ssh": {
            "Type": "AWS::EC2::SecurityGroup",
            "Properties": {
                "GroupDescription": "SSH from one address",
                "VpcId": vpc,
                "SecurityGroupIngress": [ssh],
                "Tags": [TAG],
            },
        },
        "Key": {
            "Type": "AWS::EC2::KeyPair",
            "Properties": {
                "KeyName": {"Ref": "AWS::StackName"},
                "PublicKeyMaterial": public_key,
                "Tags": [TAG],
            },
        },
    }


def launch(data):
    return {
        "Type": "AWS::EC2::LaunchTemplate",
        "Properties": {
            "LaunchTemplateData": data,
            "TagSpecifications": [{"ResourceType": "launch-template", "Tags": [TAG]}],
        },
    }


def instance_template(net, data):
    interface = {
        "DeviceIndex": 0,
        "SubnetId": net["subnet"],
        "AssociatePublicIpAddress": True,
        "DeleteOnTermination": True,
        "Groups": [{"Fn::GetAtt": ["Ssh", "GroupId"]}],
    }
    data = {**data, "KeyName": {"Ref": "Key"}, "NetworkInterfaces": [interface]}
    version = {"LaunchTemplateId": {"Ref": "Launch"}, "Version": {"Fn::GetAtt": ["Launch", "LatestVersionNumber"]}}
    return {
        "Resources": {
            **access(net["vpc"], net["address"], net["key"]),
            "Launch": launch(data),
            "Instance": {"Type": "AWS::EC2::Instance", "Properties": {"LaunchTemplate": version, "Tags": [TAG]}},
        },
        "Outputs": {
            "Instance": {"Value": {"Ref": "Instance"}},
            "Address": {"Value": {"Fn::GetAtt": ["Instance", "PublicIp"]}},
        },
    }


def trial_template(net, data):
    """One of everything a stack here has, but for the instance."""
    return {
        "Resources": {
            **access(net["vpc"], net["address"], net["key"]),
            "Launch": launch(data),
            "Volume": volume(net["zone"], "gp3", 1),
        }
    }


# --- the session -------------------------------------------------------------------------------------------


class Session:
    def __init__(self, args):
        self.profile, self.option = args.profile, args.approved
        self.dir = pathlib.Path(args.dir).resolve()
        self.dir.mkdir(parents=True, exist_ok=True)
        self.file = self.dir / "state.json"
        self.state = json.loads(self.file.read_text()) if self.file.exists() else {"used": {}, "passed": []}
        self.key = self.dir / "key"

    def save(self):
        part = self.file.with_suffix(".part")
        part.write_text(json.dumps(self.state, indent=1))
        part.replace(self.file)

    def say(self, text):
        line = f"{utc():%H:%M:%S} {text}"
        print(line, flush=True)
        with open(self.dir / "log.txt", "a", encoding="utf-8") as log:
            log.write(line + "\n")

    def aws(self, *args, missing_ok=False):
        command = ["aws", "--profile", self.profile, "--region", REGION, "--output", "json", "--no-cli-pager", *args]
        done = subprocess.run(command, capture_output=True, text=True, timeout=1500)
        if done.returncode:
            if missing_ok and ("does not exist" in done.stderr or "NotFound" in done.stderr):
                return None
            raise Stop(f"aws {' '.join(args[:2])}: {done.stderr.strip()[-600:]}")
        return json.loads(done.stdout) if done.stdout.strip() else {}

    # Stacks and their schedules.

    def stack(self, name, template):
        path = self.dir / f"{name}.json"
        path.write_text(json.dumps(template, indent=1))
        body = f"file://{path}"
        self.aws("cloudformation", "validate-template", "--template-body", body)
        tag = f"Key={TAG['Key']},Value={TAG['Value']}"
        self.aws(
            *("cloudformation", "create-stack", "--stack-name", PREFIX + name, "--template-body", body),
            *("--on-failure", "DELETE", "--capabilities", "CAPABILITY_IAM", "--tags", tag),
        )
        self.aws("cloudformation", "wait", "stack-create-complete", "--stack-name", PREFIX + name)
        found = self.aws("cloudformation", "describe-stacks", "--stack-name", PREFIX + name)["Stacks"][0]
        return {o["OutputKey"]: o["OutputValue"] for o in found.get("Outputs", [])}

    def stack_exists(self, name):
        found = self.aws("cloudformation", "describe-stacks", "--stack-name", PREFIX + name, missing_ok=True)
        return found is not None

    def delete_at(self, name, when):
        """AWS deletes the stack at `when`, and again every 15 minutes: a delete can fail once. The schedule
        needs neither this computer nor the instance, and exists before the stack does."""
        at = f"{when:%Y-%m-%dT%H:%M:%SZ}"
        target = {
            "Arn": "arn:aws:scheduler:::aws-sdk:cloudformation:deleteStack",
            "RoleArn": self.state["guard"]["Deleter"],
            "Input": json.dumps({"StackName": PREFIX + name}),
        }
        schedule = PREFIX + "delete-" + name
        self.aws("scheduler", "delete-schedule", "--name", schedule, missing_ok=True)
        self.aws(
            *("scheduler", "create-schedule", "--name", schedule, "--schedule-expression", "rate(15 minutes)"),
            *("--start-date", at, "--end-date", f"{when + dt.timedelta(days=7):%Y-%m-%dT%H:%M:%SZ}"),
            *("--flexible-time-window", "Mode=OFF", "--target", json.dumps(target)),
        )
        made = self.aws("scheduler", "get-schedule", "--name", schedule)
        if made.get("State") != "ENABLED" or json.loads(made["Target"]["Input"]) != {"StackName": PREFIX + name}:
            raise Stop(f"the schedule that deletes {name} isn't as asked: {made}")
        self.say(f"AWS deletes {name} at {when:%H:%M} UTC")

    def down(self, name):
        self.aws("cloudformation", "delete-stack", "--stack-name", PREFIX + name)
        self.aws("cloudformation", "wait", "stack-delete-complete", "--stack-name", PREFIX + name)
        self.ended(name)
        self.say(f"{name} is deleted")

    def ended(self, name):
        used = self.state["used"].get(name)
        if used and "to" not in used:
            used["to"] = utc().isoformat()
            self.save()

    def hours(self, kind):
        """The hours `kind` has had. One that hasn't ended counts to its limit."""
        total = dt.timedelta()
        for used in self.state["used"].values():
            if used["type"] == kind:
                total += dt.datetime.fromisoformat(used.get("to") or used["limit"]) - dt.datetime.fromisoformat(
                    used["from"]
                )
        return total.total_seconds() / 3600

    # What comes before the first instance.

    def net(self):
        if "net" in self.state:
            return self.state["net"]
        if not self.key.exists():
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "simee", "-f", self.key], check=True)
        kinds = list(APPROVED[self.option])
        offered = self.aws(
            *("ec2", "describe-instance-type-offerings", "--location-type", "availability-zone"),
            *("--filters", "Name=instance-type,Values=" + ",".join(kinds)),
        )["InstanceTypeOfferings"]
        subnets = self.aws("ec2", "describe-subnets", "--filters", "Name=default-for-az,Values=true")["Subnets"]
        for subnet in sorted(subnets, key=lambda s: s["AvailabilityZone"]):
            zone = subnet["AvailabilityZone"]
            if {o["InstanceType"] for o in offered if o["Location"] == zone} == set(kinds):
                break
        else:
            raise Stop(f"no zone of {REGION} has a default subnet and all of {', '.join(kinds)}")
        with urllib.request.urlopen("https://checkip.amazonaws.com", timeout=20) as answer:
            address = answer.read().decode().strip()
        self.state["net"] = {
            "zone": zone,
            "subnet": subnet["SubnetId"],
            "vpc": subnet["VpcId"],
            "address": address,
            "key": self.key.with_suffix(".pub").read_text().strip(),
            "ami": self.aws("ssm", "get-parameter", "--name", AMI)["Parameter"]["Value"],
        }
        self.save()
        return self.state["net"]

    def quota(self):
        need = max({"c8id.8xlarge": 32, "c5d.metal": 96}[k] for k in APPROVED[self.option])
        code = ("--service-code", "ec2", "--quota-code", "L-34B43A08")
        have = self.aws("service-quotas", "get-service-quota", *code)["Quota"]["Value"]
        if have < need:
            raise Stop(f"the account may run {have:g} spot vCPUs in {REGION}; option {self.option} needs {need}")

    def guard(self):
        self.quota()
        net = self.net()
        if not self.stack_exists("guard"):
            self.state["guard"] = self.stack("guard", guard_template())
            self.save()
            time.sleep(15)  # a new role takes a moment to be usable everywhere
        actions = [f"ec2:{a}" for a in ("TerminateInstances", "DeleteVolume")]
        context = [
            f"ContextKeyName={k},ContextKeyValues={v},ContextKeyType=string"
            for k, v in (("aws:ResourceTag/simee", TAG["Value"]), ("aws:RequestedRegion", REGION))
        ]
        allowed = self.aws(
            *("iam", "simulate-principal-policy", "--policy-source-arn", self.state["guard"]["Deleter"]),
            *("--action-names", *actions, "--context-entries", *context),
        )["EvaluationResults"]
        if any(a["EvalDecision"] != "allowed" for a in allowed):
            raise Stop(f"the clean-up's role may not do its work: {allowed}")
        # The schedule must delete a stack with everything but an instance in it before one is started.
        self.delete_at("trial", utc() + dt.timedelta(minutes=4))
        self.stack("trial", trial_template(net, launch_data("c8id.8xlarge", net["ami"], 1)))
        for _ in range(40):
            if not self.stack_exists("trial"):
                break
            time.sleep(15)
        else:
            raise Stop("AWS's schedule did not delete the throwaway stack; no instance may start")
        self.aws("scheduler", "delete-schedule", "--name", PREFIX + "delete-trial")
        self.state["passed"].append("guard")
        self.save()
        self.say("the clean-up works: AWS deleted the throwaway stack by itself")

    # Instances.

    def up(self, step):
        kind, hours = STEPS[step]
        approved = APPROVED[self.option].get(kind)
        if approved is None:
            raise Stop(f"option {self.option} has no {kind}")
        if "guard" not in self.state["passed"]:
            raise Stop("run `guard` first: no instance starts before the clean-up has been seen to work")
        if step.startswith("metal") and "virtual" not in self.state["passed"]:
            raise Stop("bare metal starts only after `go virtual` passed")
        before = self.state["used"].get(step)
        if before and "to" not in before:
            raise Stop(f"{step} is still counted as running: `cleanup` first")
        if self.hours(kind) + hours > approved + 0.001:
            raise Stop(f"{kind} has had {self.hours(kind):.1f} h of {approved:g} h; {step} needs up to {hours:g} h")
        if before:  # its hours still count
            self.state["used"][f"{step} until {before['to']}"] = before
        net = self.net()
        if "volumes" not in self.state:
            self.delete_at("volumes", utc() + dt.timedelta(hours=VOLUME_HOURS) - MARGIN)
            self.state["volumes"] = self.stack("volumes", volumes_template(net["zone"]))
            self.save()
        begin = utc()
        limit = begin + dt.timedelta(hours=hours)
        self.delete_at(step, limit - MARGIN)
        self.state["used"][step] = {"type": kind, "from": begin.isoformat(), "limit": limit.isoformat()}
        self.save()
        minutes = int(hours * 60) - 20
        self.say(f"starting {step}: {kind}, at most {hours:g} h")
        made = self.stack(step, instance_template(net, launch_data(kind, net["ami"], minutes)))
        self.state["used"][step].update(instance=made["Instance"], address=made["Address"])
        self.save()
        for _ in range(120):
            if self.ssh(step, "true", check=False) == 0:
                break
            time.sleep(10)
        else:
            raise Stop(f"{step} doesn't answer on SSH")
        for name, device in zip(VOLUMES, ("/dev/sdf", "/dev/sdg")):
            volume_id = self.state["volumes"][name]
            self.aws("ec2", "wait", "volume-available", "--volume-ids", volume_id)
            attach = ("--volume-id", volume_id, "--instance-id", made["Instance"], "--device", device)
            self.aws("ec2", "attach-volume", *attach)
        self.say(f"{step} is up after {(utc() - begin).total_seconds() / 60:.0f} min")

    def remote(self, step):
        # A known-hosts file per instance: two of them can get the same address.
        return (
            *("-i", str(self.key), "-o", f"UserKnownHostsFile={self.dir / (step + '.hosts')}"),
            *("-o", "StrictHostKeyChecking=accept-new", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"),
            *("-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4"),
        )

    def ssh(self, step, command, check=True, log=None):
        address = f"ubuntu@{self.state['used'][step]['address']}"
        with open(self.dir / f"{log or step}.log", "a", encoding="utf-8") as out:
            done = subprocess.run(["ssh", *self.remote(step), address, command], stdout=out, stderr=out, check=False)
        if check and done.returncode:
            raise Stop(f"{step}: `{command}` failed ({done.returncode}); see {out.name}")
        return done.returncode

    def copy(self, step, *paths, back=None):
        address = f"ubuntu@{self.state['used'][step]['address']}"
        ends = [f"{address}:{p}" for p in paths] + [str(back)] if back else [*map(str, paths), f"{address}:"]
        subprocess.run(["scp", "-q", "-r", *self.remote(step), *ends], check=True)

    def fetch(self, step):
        results = self.dir / step
        results.mkdir(exist_ok=True)
        self.copy(step, "out", back=results)

    def prepare(self, step, simee):
        repo = HERE.parent.parent
        self.ssh(step, "mkdir -p tree/scripts/ci tree/packaging bin out")
        self.copy(step, simee / "simee", simee / "emu", HERE / "on-instance.sh", repo / "packaging/systemd")
        self.copy(step, repo / "scripts/ci/shutdown-all.sh")
        self.ssh(
            step,
            "install -m 755 simee emu bin/ && install -m 755 on-instance.sh tree/ && "
            "install -m 755 shutdown-all.sh tree/scripts/ci/ && cp -r systemd tree/packaging/",
        )
        volumes = " ".join(f"{n}={self.state['volumes'][n]}" for n in VOLUMES)
        self.ssh(step, f"tree/on-instance.sh prepare {volumes}")

    def interrupt(self, step):
        """The two minutes' notice, as AWS gives it, while the instance says what it does about it."""
        address = f"ubuntu@{self.state['used'][step]['address']}"
        watch = ["ssh", *self.remote(step), address, "tree/on-instance.sh watch"]
        with open(self.dir / f"{step}.notice.log", "w", encoding="utf-8") as out:
            watching = subprocess.Popen(watch, stdout=out, stderr=out)
            try:
                notice = self.state["guard"]["Notice"]
                sent = self.aws("fis", "start-experiment", "--experiment-template-id", notice)["experiment"]["id"]
                self.say(f"asked AWS to take {step} away ({sent})")
                self.aws(
                    *("ec2", "wait", "instance-terminated", "--instance-ids"),
                    self.state["used"][step]["instance"],
                )
            finally:
                watching.terminate()
                watching.wait()
        self.say(f"AWS took {step} away")
        (self.dir / f"{step}.experiment.json").write_text(json.dumps(self.aws("fis", "get-experiment", "--id", sent)))

    def go(self, part, simee):
        for name in ("simee", "emu"):
            if (simee / name).read_bytes()[:20][:5] != b"\x7fELF\x02" or (simee / name).read_bytes()[18:20] != b"\x3e\x00":
                raise Stop(f"{simee / name} isn't an x86_64 Linux program")
        step = f"{part}-1"
        try:
            self.up(step)
            self.prepare(step, simee)
            try:
                for where in ("nvme", "ssd", "hdd") if part == "virtual" else ("nvme", "ssd"):
                    self.ssh(step, f"tree/on-instance.sh measure {where} {DEVICES} {ROUNDS}")
                    self.say(f"{step}: measured on {where}")
                self.ssh(step, f"tree/on-instance.sh arm {DEVICES}")
            finally:
                self.fetch(step)
            self.interrupt(step)
            self.down(step)
            if part == "virtual":
                step = "virtual-2"
                self.up(step)
                self.prepare(step, simee)
                try:
                    self.ssh(step, f"tree/on-instance.sh takeover {DEVICES}")
                finally:
                    self.fetch(step)
        finally:
            if step in self.state["used"] and "to" not in self.state["used"][step]:
                self.down(step)
        self.state["passed"].append(part)
        self.save()
        self.say(f"{part} passed")

    # The end.

    def left(self):
        """Everything with the tag or the prefix that still exists. Costs come from the first four."""
        tag = ("--filters", f"Name=tag:{TAG['Key']},Values={TAG['Value']}")
        found = []
        for r in self.aws("ec2", "describe-instances", *tag)["Reservations"]:
            found += [f"instance {i['InstanceId']}" for i in r["Instances"] if i["State"]["Name"] != "terminated"]
        found += [f"volume {v['VolumeId']}" for v in self.aws("ec2", "describe-volumes", *tag)["Volumes"]]
        requests = self.aws("ec2", "describe-spot-instance-requests")["SpotInstanceRequests"]
        ours = {u.get("instance") for u in self.state["used"].values()}
        found += [
            f"spot request {r['SpotInstanceRequestId']}"
            for r in requests
            if r["State"] in ("open", "active") and r.get("InstanceId") in ours
        ]
        found += [f"address {a['AllocationId']}" for a in self.aws("ec2", "describe-addresses", *tag)["Addresses"]]
        stacks = self.aws("cloudformation", "describe-stacks")["Stacks"]
        found += [f"stack {s['StackName']}" for s in stacks if s["StackName"].startswith(PREFIX)]
        schedules = self.aws("scheduler", "list-schedules", "--name-prefix", PREFIX)["Schedules"]
        found += [f"schedule {s['Name']}" for s in schedules]
        for kind, price in PRICE.items():
            self.say(f"{kind}: {self.hours(kind):.2f} h, at most ${self.hours(kind) * price:.2f}")
        self.say("left: " + ("; ".join(found) or "nothing"))
        return found

    def cleanup(self):
        """Instances first, then the volumes they hold, then the roles; the schedules go last, so that AWS
        still cleans up if this fails half-way."""
        failed = []
        for name in (*STEPS, "trial", "volumes"):
            try:
                if self.stack_exists(name):
                    self.down(name)
            except (Stop, subprocess.TimeoutExpired) as why:
                failed.append(f"{name}: {why}")
        if failed:
            raise Stop("not all of it could be deleted, and AWS's schedules go on trying: " + "; ".join(failed))
        self.state.pop("volumes", None)
        self.save()
        for s in self.aws("scheduler", "list-schedules", "--name-prefix", PREFIX)["Schedules"]:
            self.aws("scheduler", "delete-schedule", "--name", s["Name"], missing_ok=True)
        if self.stack_exists("guard"):
            self.down("guard")
        self.state["passed"] = [p for p in self.state["passed"] if p != "guard"]
        self.save()
        if self.left():
            raise Stop("something is left")


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--approved", choices=APPROVED)
    parser.add_argument("--profile")
    parser.add_argument("--dir")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("plan", "guard", "cleanup", "left"):
        commands.add_parser(name)
    go = commands.add_parser("go")
    go.add_argument("part", choices=("virtual", "metal"))
    go.add_argument("--simee", type=pathlib.Path, required=True)
    args = parser.parse_args(argv)
    if args.command == "plan":
        return plan()
    if not args.profile or not args.dir:
        raise Stop("--profile and --dir are needed")
    if args.command in ("guard", "go") and not args.approved:
        raise Stop("--approved is needed: this costs money, and only the account's owner can say yes")
    os.umask(0o077)
    session = Session(args)
    if args.command == "go":
        return session.go(args.part, args.simee.resolve())
    if args.command == "left":
        session.left()
        return None
    return getattr(session, args.command)()


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Stop as why:
        sys.exit(f"session.py: {why}")
