"""session.py against a stand-in for AWS: nothing here reaches the network. Run by test-session.sh."""

import argparse
import datetime as dt
import json
import pathlib
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import session as s  # noqa: E402


class Aws:
    """Stacks, schedules and a clock. `fail_at` makes the nth call fail, and `every` all from it on."""

    def __init__(self, fail_at=None, every=False, guard_works=True):
        self.now = dt.datetime(2027, 1, 1, 8, tzinfo=dt.timezone.utc)
        self.stacks, self.schedules, self.calls, self.started = {}, {}, [], []
        self.fail_at, self.every, self.guard_works, self.taken = fail_at, every, guard_works, set()

    def sleep(self, seconds):
        self.now += dt.timedelta(seconds=seconds)
        self.fire()

    def fire(self):
        for start, stack in self.schedules.values():
            if self.now >= start and self.guard_works:
                self.stacks.pop(stack, None)

    def running(self):
        return [n for n, t in self.stacks.items() if "Instance" in t["Resources"] and n not in self.taken]

    def __call__(self, *args, missing_ok=False):
        self.calls.append(args)
        self.sleep(2)
        if self.fail_at is not None and (
            len(self.calls) == self.fail_at or (self.every and len(self.calls) > self.fail_at)
        ):
            raise s.Stop("made to fail")
        option = {a: args[i + 1] for i, a in enumerate(args[:-1]) if a.startswith("--")}
        name = option.get("--stack-name")
        match args[:2]:
            case ("cloudformation", "create-stack"):
                template = json.loads(pathlib.Path(option["--template-body"][len("file://") :]).read_text())
                kinds = {r["Type"] for r in template["Resources"].values()}
                if name != "simee-ec2-guard":
                    assert any(v[1] == name for v in self.schedules.values()), f"{name} has no schedule"
                if "AWS::EC2::Instance" in kinds:
                    data = template["Resources"]["Launch"]["Properties"]["LaunchTemplateData"]
                    assert not self.running(), "two instances at once"
                    self.started.append(data["InstanceType"])
                self.stacks[name] = template
            case ("cloudformation", "delete-stack"):
                self.stacks.pop(name, None)
            case ("cloudformation", "describe-stacks"):
                if name is None:
                    return {"Stacks": [{"StackName": n} for n in self.stacks]}
                if name not in self.stacks:
                    if missing_ok:
                        return None
                    raise s.Stop(f"{name} does not exist")
                outputs = self.stacks[name].get("Outputs", {})
                return {"Stacks": [{"Outputs": [{"OutputKey": k, "OutputValue": f"{k}-1"} for k in outputs]}]}
            case ("scheduler", "create-schedule"):
                start = dt.datetime.fromisoformat(option["--start-date"].replace("Z", "+00:00"))
                target = json.loads(json.loads(option["--target"])["Input"])["StackName"]
                self.schedules[option["--name"]] = (start, target)
            case ("scheduler", "get-schedule"):
                target = {"Input": json.dumps({"StackName": self.schedules[option["--name"]][1]})}
                return {"State": "ENABLED", "Target": target}
            case ("scheduler", "delete-schedule"):
                self.schedules.pop(option["--name"], None)
            case ("scheduler", "list-schedules"):
                return {"Schedules": [{"Name": n} for n in self.schedules]}
            case ("service-quotas", _):
                return {"Quota": {"Value": 96.0}}
            case ("ec2", "describe-instance-type-offerings"):
                zones = {"us-east-2a": ["c8id.8xlarge"], "us-east-2b": ["c8id.8xlarge", "c5d.metal"]}
                offers = [{"InstanceType": k, "Location": z} for z, kinds in zones.items() for k in kinds]
                return {"InstanceTypeOfferings": offers}
            case ("ec2", "describe-subnets"):
                subnets = [{"AvailabilityZone": f"us-east-2{z}", "SubnetId": f"subnet-{z}", "VpcId": "v"} for z in "ab"]
                return {"Subnets": subnets}
            case ("ec2", "describe-instances"):
                found = [{"InstanceId": n, "State": {"Name": "running"}} for n in self.running()]
                return {"Reservations": [{"Instances": found}]}
            case ("ec2", "describe-volumes"):
                return {"Volumes": [{"VolumeId": n} for n in self.stacks if n.endswith("volumes")]}
            case ("ec2", "describe-spot-instance-requests"):
                return {"SpotInstanceRequests": []}
            case ("ec2", "describe-addresses"):
                return {"Addresses": []}
            case ("ec2", "wait"):
                if args[2] == "instance-terminated":
                    self.taken.update(self.running())
            case ("ssm", _):
                return {"Parameter": {"Value": "ami-1"}}
            case ("iam", _):
                return {"EvaluationResults": [{"EvalDecision": "allowed"}] * 2}
            case ("fis", _):
                return {"experiment": {"id": "e"}}
        return {}


class Tests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.simee = pathlib.Path(self.temp.name) / "bin"
        self.simee.mkdir()
        for name in ("simee", "emu"):
            (self.simee / name).write_bytes(b"\x7fELF\x02" + b"\0" * 13 + b"\x3e\x00")
        self.saved = {n: getattr(s, n) for n in ("utc", "time")}
        self.addCleanup(lambda: [setattr(s, n, v) for n, v in self.saved.items()])
        self.count = 0

    def session(self, aws, option="A", bad_command=None):
        self.count += 1
        one = s.Session(argparse.Namespace(profile="none", approved=option, dir=f"{self.temp.name}/{self.count}"))
        s.utc = lambda: aws.now
        s.time = argparse.Namespace(sleep=aws.sleep)
        one.state["net"] = {"zone": "z", "subnet": "n", "vpc": "v", "address": "192.0.2.1", "key": "k", "ami": "ami-1"}
        one.say = lambda text: None
        one.aws = aws
        one.copy = lambda *a, **k: None

        def ssh(step, command, check=True, log=None):
            aws.sleep(600 if "measure" in command else 60)
            if bad_command and bad_command in command:
                raise s.Stop("the command failed")
            return 0

        one.ssh = ssh
        watching = argparse.Namespace(terminate=lambda: None, wait=lambda: 0)
        s.subprocess.Popen, popen = (lambda *a, **k: watching), s.subprocess.Popen
        self.addCleanup(setattr, s.subprocess, "Popen", popen)
        return one

    def test_the_whole_session_leaves_nothing(self):
        aws = Aws()
        one = self.session(aws)
        one.guard()
        one.go("virtual", self.simee)
        one.go("metal", self.simee)
        self.assertEqual(aws.started, ["c8id.8xlarge", "c8id.8xlarge", "c5d.metal"])
        one.cleanup()
        self.assertEqual((aws.stacks, aws.schedules), ({}, {}))

    def test_what_was_not_approved_does_not_start(self):
        aws = Aws()
        one = self.session(aws, "B")
        for part in ("virtual", "metal"):
            with self.assertRaises(s.Stop):
                one.go(part, self.simee)  # no guard yet
        one.guard()
        one.go("virtual", self.simee)
        with self.assertRaisesRegex(s.Stop, "option B has no c5d.metal"):
            one.go("metal", self.simee)
        self.assertNotIn("c5d.metal", aws.started)

    def test_bare_metal_waits_for_the_virtual_part(self):
        aws = Aws()
        one = self.session(aws, bad_command="takeover")
        one.guard()
        with self.assertRaisesRegex(s.Stop, "the command failed"):
            one.go("virtual", self.simee)
        with self.assertRaisesRegex(s.Stop, "only after"):
            one.go("metal", self.simee)
        self.assertEqual(aws.running(), [])

    def test_no_instance_starts_when_the_schedule_does_not_work(self):
        aws = Aws(guard_works=False)
        one = self.session(aws)
        with self.assertRaisesRegex(s.Stop, "no instance may start"):
            one.guard()
        with self.assertRaisesRegex(s.Stop, "run `guard` first"):
            one.go("virtual", self.simee)
        self.assertEqual(aws.started, [])

    def test_repeats_end_with_the_approved_hours(self):
        aws = Aws()
        one = self.session(aws, bad_command="arm")
        one.guard()
        for _ in range(20):
            with self.assertRaises(s.Stop):
                one.go("virtual", self.simee)
        self.assertLessEqual(one.hours("c8id.8xlarge"), 4.0)
        self.assertLess(len(aws.started), 20)
        with self.assertRaisesRegex(s.Stop, "has had"):
            one.go("virtual", self.simee)

    def test_every_call_may_fail_and_every_instance_still_ends(self):
        whole = Aws()
        one = self.session(whole)
        one.guard()
        one.go("virtual", self.simee)
        one.go("metal", self.simee)
        one.cleanup()
        for every in (False, True):
            for n in range(1, len(whole.calls) + 1):
                with self.subTest(call=whole.calls[n - 1][:2], n=n, every=every):
                    aws = Aws(fail_at=n, every=every)
                    one = self.session(aws)
                    for do in (one.guard, lambda: one.go("virtual", self.simee), lambda: one.go("metal", self.simee)):
                        try:
                            do()
                        except s.Stop:
                            break
                    # This script is gone now; AWS's schedules aren't.
                    aws.sleep(3 * 3600)
                    self.assertEqual(aws.running(), [])
                    aws.sleep(24 * 3600)
                    self.assertEqual([n for n in aws.stacks if n != "simee-ec2-guard"], [])
                    self.assertLessEqual(one.hours("c8id.8xlarge"), 4.0)
                    self.assertLessEqual(one.hours("c5d.metal"), 2.0)

    def test_the_limits_hold_the_plan(self):
        for option, limit in s.LIMIT.items():
            self.assertLess(sum(c for _, c in s.cost(option)), limit)
            for kind, hours in s.APPROVED[option].items():
                self.assertLessEqual(sum(h for k, h in s.STEPS.values() if k == kind), hours)

    def test_the_first_thing_an_instance_does_is_set_its_timer(self):
        for kind, nested in (("c8id.8xlarge", True), ("c5d.metal", False)):
            data = s.launch_data(kind, "ami-1", 100)
            self.assertEqual(data["UserData"]["Fn::Base64"].splitlines()[1], "shutdown -P +100")
            self.assertEqual(data["InstanceInitiatedShutdownBehavior"], "terminate")
            self.assertEqual("CpuOptions" in data, nested)


if __name__ == "__main__":
    unittest.main()
