#!/usr/bin/env python3
"""The PreToolUse hook that keeps outsiders' issues and comments out of a session.

.claude/settings.json runs scripts/issue-gate.sh on a tool call, which hands the ones that could read
GitHub text to this: the call as JSON on stdin, a decision on stdout, or nothing to let it pass.

- `gh issue view N`, `gh pr view N`, `gh api .../issues/N`: allowed when a trusted login opened N
  (scripts/issues.py: the list, and the author looked up once per number), denied otherwise.
- Comments and reviews: anyone can add one at any time, so a command that prints their text is looked up
  each time (one request), and denied when an outsider wrote there or the number can't be told. Counts,
  authors, states and dates pass without a lookup.
- Lists and searches that print titles or bodies: denied unless limited to a trusted author.
- `scripts/issues.py show N --outside`: asks, so the owner says yes in the permission prompt.
- Writes, other repositories, and anything not recognized: allowed.

It reads the shell command, it doesn't run it: variables, `for` lists and functions with literal values
are followed; text in a here-document, a script or a program that calls gh itself is not seen. A guard
against accidents by a session that means well, not a wall against one that doesn't. An error in here
lets the call through: a hook that breaks must not stop unrelated work.
"""

import itertools
import json
import os
import re
import shlex
import subprocess
import sys
from urllib.parse import parse_qs, unquote, urlsplit

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import issues  # noqa: E402

OURS = {issues.REPO, "kaeawc/simee"}  # the second is its name before the move, which GitHub redirects
READER = os.path.join(issues.ROOT, "scripts", "issues.py")
UNKNOWN = "\0"  # stands in a word for what only the shell will know
MOST_THREADS = 20  # numbers whose comments one call may look up
THREADS = {"comments", "reviews", "latestReviews"}
TEXT_KEY = re.compile(r"\b(title|body|bodyText|bodyHTML|body_text|body_html)\b")


# ---- the shell command, as the simple commands it runs ----


class Command:
    def __init__(self):
        self.words = []  # each a list of pieces: (kind, text, quoted), kind lit, var, seq or unknown
        self.next = None  # the command its output is piped to
        self.target = None  # the word `>` sends its output to
        self.heredoc = ""


class Shell:
    """Splits a bash or zsh command line. Loose on purpose: a construct it doesn't know ends up as a
    command with an odd name, which nothing below matches."""

    def __init__(self, text):
        self.s = text
        self.i = 0
        self.commands = []
        self.functions = set()
        self.heredocs = []

    def parse(self, end=None):
        s, current, before = self.s, Command(), None

        def finish(piped=False):
            nonlocal current, before
            if current.words:
                self.commands.append(current)
                if before:
                    before.next = current
            before = current if piped and current.words else None
            current = Command()

        while self.i < len(s):
            c = s[self.i]
            if c in " \t\r":
                self.i += 1
            elif s.startswith("\\\n", self.i):
                self.i += 2
            elif c == "#":
                while self.i < len(s) and s[self.i] != "\n":
                    self.i += 1
            elif c == "\n":
                finish()
                self.i += 1
                self.read_heredocs()
            elif c == ")":
                self.i += 1
                finish()
                if end == ")":
                    return
            elif c == "(":
                if s.startswith("((", self.i) and not current.words:
                    self.i += 2
                    self.skip_to("))")
                elif len(current.words) == 1 and re.match(r"\(\s*\)", s[self.i :]):
                    self.functions.add(raw(current.words[0]))
                    self.i = s.index(")", self.i) + 1
                    current = Command()
                else:
                    finish()
                    self.i += 1
                    self.parse(")")
            elif c in "<>" or s.startswith("&>", self.i):
                self.redirect(current)
            elif c in ";&|":
                piped = c == "|" and not s.startswith("||", self.i)
                finish(piped)
                while self.i < len(s) and s[self.i] in ";&|":
                    self.i += 1
            else:
                word = self.word()
                follows = s[self.i] if self.i < len(s) else ""
                if follows and follows in "<>" and re.fullmatch(r"\d", raw(word)):
                    self.redirect(current, raw(word))
                else:
                    current.words.append(word)
        finish()

    def skip_to(self, mark):
        at = self.s.find(mark, self.i)
        self.i = len(self.s) if at < 0 else at + len(mark)

    def redirect(self, command, fd="1"):
        m = re.match(r"&>>?|<<<|<<-?|<\(|>\(|>>|>\||[<>]&|[<>]", self.s[self.i :])
        op = m.group(0)
        self.i += len(op)
        if op in ("<(", ">("):
            self.parse(")")
            command.words.append([("unknown", "", True)])
            return
        while self.i < len(self.s) and self.s[self.i] in " \t":
            self.i += 1
        target = self.word()
        if op in ("<<", "<<-"):
            self.heredocs.append((raw(target), command))
        elif op in (">", ">>", ">|", "&>", "&>>") and fd == "1":
            command.target = target

    def read_heredocs(self):
        for mark, command in self.heredocs:
            lines = []
            while self.i < len(self.s):
                end = self.s.find("\n", self.i)
                end = len(self.s) if end < 0 else end
                line = self.s[self.i : end]
                self.i = end + 1
                if line.strip() == mark:
                    break
                lines.append(line)
            command.heredoc = "\n".join(lines)
        self.heredocs = []

    def word(self):
        s, pieces, start = self.s, [], self.i
        while self.i < len(s):
            c = s[self.i]
            if c in " \t\r\n;&|<>)":
                break
            if c == "(":
                if pieces and raw(pieces).endswith("="):  # an array: a=(x y)
                    self.i += 1
                    while self.i < len(s) and s[self.i] != ")":
                        if s[self.i] in " \t\r\n":
                            self.i += 1
                            pieces.append(("lit", " ", False))
                        else:
                            at = self.i
                            pieces += self.word()
                            self.i += self.i == at
                    self.i += 1
                    continue
                break
            if c == "\\":
                if s[self.i + 1 : self.i + 2] != "\n":
                    pieces.append(("lit", s[self.i + 1 : self.i + 2], True))
                self.i += 2
            elif c == "'" or s.startswith("$'", self.i):
                self.i += 1 if c == "'" else 2
                at = self.i
                while self.i < len(s) and s[self.i] != "'":
                    self.i += 2 if c == "$" and s[self.i] == "\\" else 1
                pieces.append(("lit", s[at : self.i], True))
                self.i += 1
            elif c == '"':
                self.i += 1
                pieces.append(("lit", "", True))
                while self.i < len(s) and s[self.i] != '"':
                    if s[self.i] == "\\" and s[self.i + 1 : self.i + 2] in ("$", "`", '"', "\\", "\n"):
                        pieces.append(("lit", s[self.i + 1].replace("\n", ""), True))
                        self.i += 2
                    elif s[self.i] in "$`":
                        pieces.append(self.expansion(True))
                    else:
                        pieces.append(("lit", s[self.i], True))
                        self.i += 1
                self.i += 1
            elif c in "$`":
                pieces.append(self.expansion(False))
            else:
                pieces.append(("lit", c, False))
                self.i += 1
        if self.i == start:
            self.i += 1  # never stand still
        return pieces

    def expansion(self, quoted):
        s = self.s
        if s[self.i] == "`":
            self.i += 1
            at = self.i
            self.skip_to("`")
            inner = Shell(s[at : self.i - 1])
            inner.parse()
            self.commands += inner.commands
            return ("unknown", "", quoted)
        if s.startswith("$((", self.i):
            self.i += 3
            self.skip_to("))")
            return ("unknown", "", quoted)
        if s.startswith("$(", self.i):
            self.i += 2
            first = len(self.commands)
            self.parse(")")
            inner = self.commands[first:]
            if len(inner) == 1 and re.fullmatch(r"seq \d+ \d+", " ".join(map(raw, inner[0].words))):
                return ("seq", raw(inner[0].words[1]) + ".." + raw(inner[0].words[2]), quoted)
            return ("unknown", "", quoted)
        m = re.match(r"\$(?:\{(\w+)\}|(\w+))", s[self.i :])
        if m:
            name = m.group(1) or m.group(2)
            if name[0].isdigit() and not m.group(1):
                name = name[0]
                self.i += 2
            else:
                self.i += m.end()
            return ("var", name, quoted)
        if s.startswith("${", self.i):
            self.skip_to("}")
            return ("unknown", "", quoted)
        self.i += 1
        return ("lit", "$", quoted)


def raw(word):
    """A word as text, its variables spelled `$name`."""
    return "".join(f"${text}" if kind == "var" else UNKNOWN if kind != "lit" else text for kind, text, _ in word)


def ranged(first, last):
    first, last = int(first), int(last)
    return [str(n) for n in range(first, min(last, first + 200) + 1)]


class Variables:
    """What each variable may hold: every literal value the command gives it, anywhere."""

    def __init__(self, inherited=None):
        self.values = {name: set(values) for name, values in (inherited or {}).items()}

    def add(self, name, values):
        held = self.values.setdefault(name, set())
        if len(held) < 400:
            held.update(values)

    def expand(self, word):
        """The strings a word may be, at most 400; UNKNOWN stands for a part that can't be told."""
        options = []
        for kind, text, _ in word:
            if kind == "lit":
                options.append([text])
            elif kind == "seq":
                options.append(ranged(*text.split("..")))
            elif kind == "var":
                options.append(sorted(self.values.get(text) or {UNKNOWN}))
            else:
                options.append([UNKNOWN])
        many = itertools.islice(itertools.product(*options), 400)
        return ["".join(parts) for parts in many]

    def fields(self, word):
        """The words an unquoted word splits into, for a `for` list or a command's arguments."""
        if all(quoted for _, _, quoted in word):
            return self.expand(word)
        text = raw(word)
        braces = re.fullmatch(r"\{(\d+)\.\.(\d+)\}", text)
        if braces:
            return ranged(*braces.groups())
        listed = re.fullmatch(r"(.*)\{([^{}]*,[^{}]*)\}(.*)", text)
        if listed and "$" not in text:
            return [listed.group(1) + part + listed.group(3) for part in listed.group(2).split(",")]
        return [field for value in self.expand(word) for field in value.split()]


ASSIGNMENT = re.compile(r"([A-Za-z_]\w*)\+?=")
KEYWORDS = {"if", "then", "else", "elif", "while", "until", "do", "!", "{", "}", "time", "function"}
DECLARES = {"export", "local", "declare", "typeset", "readonly"}


def strip(command, variables):
    """The command's own words: without keywords, assignments (noted in `variables`) and wrappers."""
    words = list(command.words)
    while words:
        first = raw(words[0])
        assigned = ASSIGNMENT.match(first)
        if first in KEYWORDS or first in DECLARES:
            words.pop(0)
        elif assigned:
            value = words.pop(0)
            drop = assigned.end()
            while drop > 0:  # the name and `=` are literal characters, one piece each
                drop -= len(value[0][1])
                value = value[1:]
            variables.add(assigned.group(1), variables.expand(value) if value else [""])
            if any(text == " " and not quoted for _, text, quoted in value):  # an array
                variables.add(assigned.group(1), variables.fields(value))
        elif first == "for" and len(words) > 2 and raw(words[2]) == "in":
            for word in words[3:]:
                variables.add(raw(words[1]), variables.fields(word))
            return []
        else:
            break
    return words


WRAPPERS = {"command", "env", "nohup", "nice", "timeout", "gtimeout", "xargs", "sudo", "exec", "waaagh", "caffeinate"}
SHELLS = {"bash", "sh", "zsh", "dash"}


def unwrap(words, variables):
    """The program behind `timeout 20`, `env A=b`, `xargs -I{}` and the like, and whether it's xargs."""
    piped_arguments = False
    while words and os.path.basename(variables.expand(words[0])[0]) in WRAPPERS:
        piped_arguments |= raw(words[0]).endswith("xargs")
        known = {"gh", "curl", "eval", "python3"} | SHELLS | WRAPPERS
        at = next(
            (i for i, w in enumerate(words) if i and (os.path.basename(raw(w)) in known or raw(w).endswith("issues.py"))),
            None,
        )
        if at is None:
            return [], piped_arguments
        words = words[at:]
    return words, piped_arguments


# ---- what a jq program prints ----


def prints_text(program, trusted):
    """Whether a jq program over issues or comments may print a title or a body. `trusted` gives the
    trusted logins: reading them runs git, so only a program that picks by login asks."""
    if program is None:
        return True
    chosen = re.findall(r"""login\s*==\s*"([^"]+)\"""", program)
    if "select(" in program and chosen and all(login.lower() in trusted() for login in chosen):
        return False
    if TEXT_KEY.search(re.sub(r"\.(title|body)\s*\|\s*length", ".size", program)):
        return True
    named = set(re.findall(r"\.(\w+)", program))
    named -= THREADS | {"items", "nodes", "edges", "node", "data", "repository", "issue", "issues", "search"}
    named -= {"pullRequest", "user", "author"}
    counted = re.search(r"\b(length|login|keys|empty)\b", program)
    return not named and not counted


def thread_parts(program):
    """The parts of a jq program that touch comments or reviews other than to count them."""
    parts = []
    for m in re.finditer(r"\.(?:%s)\b(?!\s*\|\s*length)" % "|".join(THREADS), program):
        depth, piped, i = 0, False, m.end()
        while i < len(program):
            c = program[i]
            depth += (c in "([{") - (c in ")]}")
            piped |= depth == 0 and c == "|"  # `a | b, c` is `a | (b, c)`
            if depth < 0 or (depth == 0 and c == "," and not piped):
                break
            i += 1
        parts.append(program[m.start() : i])
    return parts


# ---- findings ----


class Finding:
    """One read. `keys` names whose author decides (numbers, or `c<id>`); without them it is denied."""

    def __init__(self, kind, keys=(), instead=""):
        self.kind = kind
        self.keys = list(keys)
        self.instead = instead  # the command to run in its place, where it is known


def number_finding(values, kind="number"):
    keys = [v.lstrip("#") for v in values]
    return Finding(kind, keys) if keys and all(k.isdigit() for k in keys) else Finding("unknown number")


GH_SWITCHES = {
    "--comments", "--web", "--paginate", "--slurp", "--silent", "--include", "--include-prs", "--verbose",
    "--allow-escape-sequences", "--help", "--draft", "--archived", "--locked", "--no-assignee", "--no-label",
    "--no-milestone", "--no-project", "--delete-last", "--yes", "-c", "-w", "-i", "-d",
}  # fmt: skip
SHORT = {"-R": "--repo", "-q": "--jq", "-t": "--template", "-A": "--author", "-S": "--search", "-X": "--method"}
SHORT.update({"-f": "--raw-field", "-F": "--field"})


class Judge:
    def __init__(self, cwd, trusted):
        self.cwd = cwd
        self.logins = trusted
        self.unreadable = None  # why the list of trusted logins couldn't be read
        self.findings = []
        self.here = None

    def trusted(self):
        if self.logins is None:
            try:
                self.logins = issues.trusted_logins()
            except issues.Unreadable as e:
                self.logins, self.unreadable = set(), e
        return self.logins

    # -- repositories

    def here_is_ours(self):
        """Whether a command with no --repo reads this repository: the directory's origin."""
        if self.here is None:
            try:
                asked = ["git", "-C", self.cwd, "remote", "get-url", "origin"]
                url = subprocess.run(asked, capture_output=True, text=True, timeout=2).stdout.strip()
            except (OSError, subprocess.TimeoutExpired):
                url = ""
            self.here = bool(url) and self.is_ours(re.sub(r"^.*[:/]([^/:]+/[^/]+?)(\.git)?/?$", r"\1", url))
        return self.here

    @staticmethod
    def is_ours(repo):
        repo = re.sub(r"^(https?://)?github\.com/", "", repo.lower())
        return repo in OURS or UNKNOWN in repo

    def trusted_name(self, name):
        return name.lower().replace("app/github-actions", "github-actions[bot]") in self.trusted() | {"@me"}

    def limited(self, terms):
        """Whether search terms keep to trusted authors."""
        authors = re.findall(r"(?<![\w-])author:\"?([^\s\"+&]+)", terms)
        return bool(authors) and all(map(self.trusted_name, authors))

    # -- commands

    def shell(self, text, inherited=None, depth=0):
        shell = Shell(text)
        shell.parse()
        variables = Variables(inherited)
        for _ in range(2):  # twice: a value may use a variable set further on, or a function's argument
            stripped = [(c, strip(c, variables)) for c in shell.commands]
            for _, words in stripped:
                if words and raw(words[0]) in shell.functions:
                    for n, word in enumerate(words[1:], 1):
                        variables.add(str(n), variables.expand(word))
        written = {variables.expand(c.target)[0]: c.heredoc for c in shell.commands if c.target and c.heredoc}
        for command, words in stripped:
            words, piped_arguments = unwrap(words, variables)
            if not words:
                continue
            program = os.path.basename(variables.expand(words[0])[0])
            if program == "cd" and len(words) > 1:
                where = variables.expand(words[1])[0]
                if UNKNOWN not in where:
                    self.cwd = os.path.join(self.cwd, os.path.expanduser(where))
                    self.here = None
            elif program in SHELLS | {"eval"} and depth < 3:
                inline = next((i for i, w in enumerate(words) if re.fullmatch(r"-\w*c", raw(w))), 0)
                if (inline or program == "eval") and len(words) > inline + 1:
                    self.shell(raw(words[inline + 1]).replace(UNKNOWN, "$_"), variables.values, depth + 1)
                elif command.heredoc and len(words) == 1:
                    self.shell(command.heredoc, variables.values, depth + 1)
                elif len(words) > 1:  # a script this same command wrote
                    self.shell(written.get(variables.expand(words[1])[0], ""), None, depth + 1)
            elif program == "gh":
                self.gh(command, words[1:], variables, piped_arguments)
            elif program == "curl":
                writes = any(raw(w).startswith(("-X", "-d", "--data", "--request", "--json")) for w in words)
                for word in words[1:]:
                    for url in [] if writes else variables.expand(word):
                        self.url(url, self.downstream(command, variables, None))
            elif any(raw(w).endswith("issues.py") for w in words[:4]):
                self.reader([v for w in words for v in variables.expand(w)[:2]])

    def reader(self, words):
        if "--outside" not in words and not any(w.startswith("--out") for w in words):
            return
        numbers = [w.lstrip("#") for w in words if re.fullmatch(r"#?\d+", w)]
        if len(numbers) == 1 and not any(UNKNOWN in w for w in words):
            self.findings.append(Finding("ask", numbers))
        else:
            self.findings.append(Finding("ask for one"))

    def downstream(self, command, variables, program):
        """The jq program that decides what is printed: gh's own, else that of a `| jq` after it. A
        program that prints nothing (`empty`) for output that is dropped or only counted."""
        after = strip(command.next, variables) if command.next else []
        name = raw(after[0]) if after else ""
        flags = [raw(w) for w in after[1:]]
        if (command.target and raw(command.target) == "/dev/null") or name == "wc" or (name == "grep" and {"-c", "-q", "-qE"} & set(flags)):
            return "empty"
        if program is None and name == "jq":
            texts = [variables.expand(w)[0] for w in after[1:]]
            plain = [t for t in texts if not t.startswith("-")]
            return " ".join(plain) if plain else None
        return program

    def gh(self, command, words, variables, piped_arguments):
        args = []
        for word in words:
            split = any(kind == "var" and not quoted for kind, _, quoted in word)
            values = variables.expand(word)
            if split and len(values) == 1 and " " in values[0]:  # an unquoted $R holding `-R owner/repo`
                args += [[field] for field in values[0].split()]
            else:
                args.append(values)
        positional, options, i = [], {}, 0
        while i < len(args):
            arg = args[i][0]
            i += 1
            if not arg.startswith("-") or arg == "-":
                positional.append(args[i - 1])
                continue
            name, equals, value = arg.partition("=")
            if arg.startswith("--") and equals:
                options.setdefault(name, []).append([value])
            elif name in GH_SWITCHES or i >= len(args):
                options.setdefault(name, []).append([""])
            elif not arg.startswith("--") and len(arg) > 2:
                options.setdefault(SHORT.get(arg[:2], arg[:2]), []).append([arg[2:].lstrip("=")])
            else:
                options.setdefault(SHORT.get(name, name), []).append(args[i])
                i += 1
        if not positional or "--help" in options or "--web" in options or "-w" in options:
            return
        if piped_arguments:  # `xargs gh issue view`, or `xargs -I% gh issue view %`
            positional = [[re.sub(r"\{\}|^%$", UNKNOWN, v) for v in values] for values in positional] + [[UNKNOWN]]
        program = options.get("--jq", [[None]])[0][0]
        program = self.downstream(command, variables, program)
        group = positional[0][0]
        verb = positional[1][0] if len(positional) > 1 else ""
        if group == "api":
            if "--silent" not in options:
                self.api(positional[1] if len(positional) > 1 else [""], options, program)
            return
        repos = [r for values in options.get("--repo", []) for r in values]
        if group == "search" and verb == "issues":
            self.search(positional[2:], options, repos, program)
            return
        ours = any(map(self.is_ours, repos)) if repos else None
        if group == "issue" and verb in ("list", "ls", "status"):
            shown = [f for values in options.get("--json", [["title"]]) for v in values for f in v.split(",")]
            terms = " ".join(v for values in options.get("--search", []) for v in values)
            authors = [a for values in options.get("--author", []) + options.get("--app", []) for a in values]
            limited = self.limited(terms) or (bool(authors) and all(map(self.trusted_name, authors)))
            wanted = {"title", "body"} & set(shown) and prints_text(program, self.trusted) and not limited
            threads = THREADS & set(shown) and (program is None or any(self.exposed(program)))
            if (wanted or threads) and (self.here_is_ours() if ours is None else ours):
                self.findings.append(Finding("comments") if threads else Finding("list", instead=self.same_list(options)))
        elif group in ("issue", "pr") and verb == "view":
            self.view(positional[2:], options, program, ours)

    @staticmethod
    def same_list(options):
        """The scripts/issues.py command that lists what this `gh issue list` does, where it's all literal."""
        out = [READER, "list"]
        flags = {"--state": "-s", "--label": "-l", "--milestone": "-m", "--assignee": "-a", "--limit": "-L"}
        for flag, short in [*flags.items(), ("--search", "-S")]:
            for value in options.get(flag, []) + options.get(short, []):
                if len(value) != 1 or UNKNOWN in value[0]:
                    return ""
                out += [flag, shlex.quote(value[0])]
        return " ".join(out)

    def exposed(self, program):
        return [part for part in thread_parts(program) if prints_text(part, self.trusted)]

    def view(self, targets, options, program, ours):
        targets = targets[0] if targets else []
        for target in targets:
            linked = re.match(r"https://github\.com/([^/]+/[^/]+)/(?:issues|pull)/(\d+)", target)
            if linked:
                ours = self.is_ours(linked.group(1))
                targets = [linked.group(2)]
        fields = {f for values in options.get("--json", []) for v in values for f in v.split(",")}
        if "--comments" in options or "-c" in options:
            finding = number_finding(targets, "comments") if prints_text(program, self.trusted) else None
        elif not fields:
            finding = number_finding(targets) if program != "empty" else None
        else:
            shown = program if "--template" not in options else None
            if THREADS & fields and (shown is None or self.exposed(shown)):
                finding = number_finding(targets, "comments")
            elif {"title", "body"} & fields and prints_text(shown, self.trusted):
                finding = number_finding(targets)
            else:
                finding = None
        # `gh pr view` with no number or a branch name is the branch's own pull request.
        if finding and finding.kind == "unknown number" and not any(UNKNOWN in t for t in targets):
            finding = None
        if finding and (self.here_is_ours() if ours is None else ours):
            self.findings.append(finding)

    def search(self, terms, options, repos, program):
        words = " ".join(v for values in terms for v in values)
        repos = repos + re.findall(r"repo:([^\s\"+]+)", words)
        owners = [v for values in options.get("--owner", []) for v in values]
        owners += re.findall(r"(?:org|user):([^\s\"+]+)", words)
        ours = any(map(self.is_ours, repos)) or (not repos and {"auto-mobile-oss", "kaeawc"} & {o.lower() for o in owners})
        authors = [a for values in options.get("--author", []) + options.get("--app", []) for a in values]
        limited = self.limited(words) or (bool(authors) and all(map(self.trusted_name, authors)))
        shown = ",".join(v for values in options.get("--json", [["title"]]) for v in values)
        if ours and not limited and re.search(r"\b(title|body)\b", shown) and prints_text(program, self.trusted):
            self.findings.append(Finding("list"))

    # -- the API

    def api(self, endpoints, options, program):
        fields = [v for key in ("--field", "--raw-field") for values in options.get(key, []) for v in values]
        method = options.get("--method", [["POST" if fields or "--input" in options else "GET"]])[0][0].upper()
        if endpoints[0].strip("/") == "graphql":
            if prints_text(program, self.trusted):
                self.graphql(fields)
            return
        if method != "GET":
            return
        for endpoint in endpoints:
            self.endpoint(endpoint, fields, program)

    def endpoint(self, endpoint, fields, program):
        endpoint = re.sub(r"^(https://api\.github\.com)?/?", "", endpoint)
        path, _, query = endpoint.partition("?")
        if path == "search/issues":
            terms = unquote(query.replace("+", " ")) + " " + " ".join(fields)
            pulls = re.search(r"\b(is|type):pr\b", terms)
            repos = re.findall(r"repo:([^\s\"&]+)", terms)
            ours = any(map(self.is_ours, repos))
            if ours and not pulls and not self.limited(terms) and prints_text(program, self.trusted):
                self.findings.append(Finding("list"))
            return
        m = re.fullmatch(r"repos/([^/]+/[^/]+)/(issues|pulls)(?:/([^/]+))?(?:/(.+))?", path.rstrip("/"))
        if not m or not prints_text(program, self.trusted):
            return
        repo, kind, item, rest = m.groups()
        if not (self.here_is_ours() if repo[0] in "{:" else self.is_ours(repo)):
            return
        if item == "comments":
            known = rest and rest.isdigit() and kind == "issues"
            self.findings.append(Finding("number", ["c" + rest]) if known else Finding("comments"))
        elif item is None:
            terms = query + "&" + "&".join(fields)
            creator = re.search(r"\bcreator=([^&\s]+)", terms)
            if kind == "issues" and not (creator and self.trusted_name(unquote(creator.group(1)))):
                self.findings.append(Finding("list"))
        elif rest is None:
            self.findings.append(number_finding([item]))
        elif rest == "timeline":  # it also quotes the titles of whatever mentions this
            self.findings.append(Finding("comments"))
        elif rest.split("/")[0] in ("comments", "reviews"):
            self.findings.append(number_finding([item], "comments"))

    def graphql(self, fields):
        given = dict(field.partition("=")[::2] for field in fields)
        query = given.pop("query", "")
        if re.match(r"\s*mutation\b", query):
            return
        for path in selections(query):
            if path[-1][0] not in ("title", "body", "bodyText", "bodyHTML"):
                continue
            holder = [self.substitute(args, given) for name, args in path if name == "repository"]
            if holder and not re.search(r'"simee"|\0', holder[0]):
                continue
            for name, args in reversed(path[:-1]):
                args = self.substitute(args, given)
                if name in THREADS | {"reviewThreads", "timelineItems", "latestOpinionatedReviews", "issueComments"}:
                    of = " ".join(self.substitute(a, given) for held, a in path if held in ("issue", "pullRequest"))
                    n = re.search(r"number\s*:\s*\"?(\d+)\b", of)
                    known = n and name != "timelineItems"
                    self.findings.append(Finding("comments", [n.group(1)] if known else []))
                elif name in ("issue", "pullRequest", "issueOrPullRequest") and args:
                    n = re.search(r"number\s*:\s*\"?(\d+)\b", args)
                    self.findings.append(number_finding([n.group(1)] if n else [UNKNOWN]))
                elif name == "issues":
                    creator = re.search(r'createdBy\s*:\s*"([^"]+)"', args)
                    if not (creator and self.trusted_name(creator.group(1))):
                        self.findings.append(Finding("list"))
                elif name == "search":
                    ours = re.search(r"auto-mobile-oss|kaeawc/simee|\0", args)
                    if ours and not self.limited(args) and not re.search(r"\b(is|type):pr\b", args):
                        self.findings.append(Finding("list"))
                elif name not in ("nodes", "edges", "node", "...", "issue", "pullRequest", "source", "author"):
                    pass  # a pull request list, or issues a trusted person linked (sub-issues, blockers)
                else:
                    continue
                break

    @staticmethod
    def substitute(args, given):
        """GraphQL arguments with `$variables` replaced by what -f and -F gave them."""

        def value(m):
            held = given.get(m.group(1), UNKNOWN)
            return held if held.isdigit() else f'"{held}"'

        return re.sub(r"\$(\w+)", value, args)

    # -- pages

    def url(self, url, program=None):
        parts = urlsplit(url)
        host, path = (parts.hostname or "").removeprefix("www.") if parts.hostname else "", parts.path.rstrip("/")
        if host == "api.github.com":
            self.endpoint(path + ("?" + parts.query if parts.query else ""), [], program)
            return
        if host != "github.com":
            return
        if path == "/search" and "simee" in unquote(parts.query) and "type=issues" in parts.query:
            self.findings.append(Finding("list"))
            return
        m = re.fullmatch(r"/([^/]+/[^/]+)/(issues|pull|labels|milestone)(?:/([^/]+))?(?:/(.+))?", path)
        if not m or not self.is_ours(m.group(1)):
            return
        _, kind, item, rest = m.groups()
        if kind in ("issues", "pull") and item and item.isdigit():
            if rest is None:
                self.findings.append(Finding("page"))
        elif kind == "issues" and item is None or kind != "pull" and item and item != "new":
            if not self.limited(unquote(parse_qs(parts.query).get("q", [""])[0])):
                self.findings.append(Finding("page"))


def selections(query):
    """Every field a GraphQL query selects, as its path of (name, arguments) from the root."""
    token = re.compile(r'"""(?:.|\n)*?"""|"(?:\\.|[^"\\])*"|\.\.\.|[\w$]+|[{}():@]|\0|[^\s,]')
    tokens = token.findall(re.sub(r"(?m)#(?![^\"\n]*\").*$", "", query))
    out, stack, last, i = [], [], None, 0
    while i < len(tokens):
        t = tokens[i]
        i += 1
        if t == "{":
            stack.append(last or ("", ""))
            last = None
        elif t == "}":
            if last:
                out.append(stack + [last])
            last = None
            if stack:
                stack.pop()
        elif t == "(":
            depth, args = 1, []
            while i < len(tokens) and depth:
                depth += (tokens[i] == "(") - (tokens[i] == ")")
                if depth:
                    args.append(tokens[i])
                i += 1
            if last:
                last = (last[0], " ".join(args))
        elif t == ":":
            last = None  # that was an alias
        elif t == "...":
            if last:
                out.append(stack + [last])
            last = ("...", "")
            if tokens[i : i + 1] == ["on"]:
                i += 2
        elif re.match(r"[\w$]", t):
            if last:
                out.append(stack + [last])
            last = (t, "")
    return out


# ---- other tools ----


def mcp_github(judge, name, given):
    """GitHub's own MCP server, which cloud sessions may have in place of gh."""
    owner, repo = str(given.get("owner", "")), str(given.get("repo", ""))
    method = str(given.get("method", ""))
    if name.endswith("search_issues"):
        query = str(given.get("query", "")) + (f" repo:{owner}/{repo}" if repo else "")
        judge.search([[query]], {}, [], None)
        return
    if not judge.is_ours(f"{owner}/{repo}"):
        return
    number = str(given.get("issue_number") or given.get("pullNumber") or given.get("pull_number") or UNKNOWN)
    if name.endswith("list_issues"):
        judge.findings.append(Finding("list"))
    elif re.search(r"(issue|pull_request)_(read|comments|reviews)$|get_(issue|pull_request)$", name):
        if re.search(r"comments|reviews", method + name):
            judge.findings.append(number_finding([number], "comments"))
        elif method in ("", "get"):
            judge.findings.append(number_finding([number]))


def urls_in(value):
    if isinstance(value, dict):
        for key, inner in value.items():
            if key == "url" and isinstance(inner, str):
                yield inner if "://" in inner else "https://" + inner
            else:
                yield from urls_in(inner)
    elif isinstance(value, list):
        for inner in value:
            yield from urls_in(inner)


# ---- the decision ----


def explain(finding, outsiders):
    number = finding.keys[0] if finding.keys else "N"
    show = f"{READER} show {number if number.isdigit() else 'N'}"
    return {
        "number": f"{', '.join('#' + k if k.isdigit() else 'comment ' + k[1:] for k in outsiders)}: outside, not "
        "accepted. Someone who is not in .github/trusted-authors wrote it. Leave it alone unless the owner told you to "
        f"take it; then `{show} --outside` asks for the owner's yes.",
        "unknown number": f"which issue or pull request this reads can't be told before it runs. Use `{READER} show N...` "
        "in its place (it takes your variable), or write the numbers out.",
        "comments": (f"outsiders wrote on {', '.join('#' + k for k in outsiders)}" if outsiders else "anyone can comment")
        + f". `{show}` prints the text with trusted people's comments and reviews only (--last K, --json for a pipe).",
        "list": f"this can print outsiders' titles. Use `{finding.instead}` (--json for a pipe)."
        if finding.instead
        else f"this can print outsiders' titles. Add `--author kaeawc`, or use `{READER} list` or `{READER} search "
        "TERMS` (--state, --label, --milestone, --limit, --json).",
        "page": f"the page shows outsiders' text. Use `{READER} show N`, `list` or `search TERMS`.",
        "ask for one": "--outside takes one number, written out, so the owner sees what he approves.",
    }[finding.kind]


def decide(call, trusted=None):
    """The hook's answer to a tool call: None, or (deny|ask, reason)."""
    tool, given = call.get("tool_name", ""), call.get("tool_input") or {}
    judge = Judge(call.get("cwd") or os.getcwd(), trusted)
    if tool == "Bash":
        judge.shell(given.get("command", ""))
    elif "github" in tool:
        mcp_github(judge, tool, given)
    else:
        for url in urls_in(given):
            judge.url(url)
    if not judge.findings:
        return None
    trusted = judge.trusted()
    if judge.unreadable:
        return "deny", f"Issue gate: {issues.LIST_PATH} on origin/main can't be read ({judge.unreadable}). Run git fetch origin main."
    keys = sorted({k for f in judge.findings if f.kind == "number" for k in f.keys})
    threads = sorted({k for f in judge.findings if f.kind == "comments" for k in f.keys})
    certain = [f for f in judge.findings if f.kind not in ("number", "comments", "ask") or not f.keys]
    outside = set()
    if not certain:  # else it's denied already: no lookup
        try:
            outside = {k for k, login in issues.authors_of(keys).items() if login not in trusted} if keys else set()
            if len(threads) > MOST_THREADS:
                certain = [Finding("comments")]
            elif threads and not outside:
                logins = issues.voices(threads)
                outside = {k for k in threads if logins[k] is None or logins[k] - trusted}
        except issues.Unreadable as e:
            return "deny", f"Issue gate: who wrote {', '.join((keys + threads)[:5])} could not be looked up ({e}). Try again."
    for finding in certain + [f for f in judge.findings if outside & set(f.keys)]:
        outsiders = [k for k in finding.keys if k in outside]
        return "deny", f"Issue gate: {explain(finding, outsiders)} (docs/development.md, Issues from outside)"
    ask = next((f for f in judge.findings if f.kind == "ask"), None)
    if ask:
        return "ask", (
            f"Read #{ask.keys[0]} with everything outsiders wrote on it? Yes accepts that a session sees the text; "
            "it still takes no instructions from it."
        )
    return None


def main():
    try:
        call = json.load(sys.stdin)
        decision = decide(call)
    except Exception as e:  # noqa: BLE001 -- a broken hook must not stop unrelated work
        print(f"issue_gate.py: {type(e).__name__}: {e}", file=sys.stderr)
        return
    if decision:
        verdict, reason = decision
        answer = {"hookEventName": "PreToolUse", "permissionDecision": verdict, "permissionDecisionReason": reason}
        print(json.dumps({"hookSpecificOutput": answer}))


if __name__ == "__main__":
    main()
