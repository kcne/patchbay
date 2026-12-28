#!/usr/bin/env python3
"""PreToolUse on Bash: a run working on its own cannot merge a pull request or
push to `main`. Exit 2 refuses the call and sends the reason back to Claude.

A workflow step carries `PATCHBAY_HANDOFF`, a `just ship-stages` stage
`SHIP_STAGE`; a session without either is the person's, and is left alone.

A guard rail, not a wall: it reads the command line, so a script, an alias or
another tool gets past it.
"""

import json
import os
import re
import shlex
import subprocess
import sys

MARKS = ("PATCHBAY_HANDOFF", "SHIP_STAGE")
PUNCTUATION = "();<>|&\n"
# Words that run the command after them.
WRAPPERS = {
    "!", "{", "if", "then", "elif", "else", "while", "until", "do",
    "builtin", "command", "env", "exec", "nice", "nohup", "sudo", "time",
    "timeout", "xargs",
}
# Options that take the next word as their value.
GIT_VALUES = {"-C", "-c", "--git-dir", "--work-tree", "--namespace"}
PUSH_VALUES = {"-o", "--push-option", "--repo", "--receive-pack", "--exec"}
GH_VALUES = {"-R", "--repo", "--hostname"}
# The quoting of a heredoc body: substitutions run, and no quote closes it.
HEREDOC = "<<"
MUTATIONS = r"mergePullRequest|enablePullRequestAutoMerge|enqueuePullRequest|mergeBranch"


def without_heredocs(command):
    """Drops heredoc bodies, which are text, not commands.

    Returns the rest, and the bodies the shell expands: those whose delimiter
    is not quoted.
    """
    lines = command.split("\n")
    kept = []
    expanded = []
    at = 0
    while at < len(lines):
        line = lines[at]
        kept.append(line)
        at += 1
        openers = r"(?<!<)<<(?!<)-?\s*(\\?)(['\"]?)([A-Za-z_]\w*)\2"
        for backslash, quote, end in re.findall(openers, line):
            closing = next(
                (i for i in range(at, len(lines)) if lines[i].strip() == end), None
            )
            if closing is not None:
                if not backslash and not quote:
                    expanded.append("\n".join(lines[at:closing]))
                at = closing + 1
    return "\n".join(kept), expanded


def scan(text, at=0, closer="", quote=None):
    """Reads shell text from `at` to the unnested `closer`, or to the end.

    Returns where it stopped, the text without `#` comments (their apostrophes
    would read as open quotes) and without the command substitutions found in
    double quotes, and what those substitutions run. A heredoc body is read
    with `quote=HEREDOC`.
    """
    out, inners = [], []
    depth = 0
    previous = " "
    while at < len(text):
        char = text[at]
        if char == "\\" and quote != "'":
            out.append(text[at : at + 2])
            previous = char
            at += 2
            continue
        if quote in ('"', HEREDOC) and (char == "`" or text.startswith("$(", at)):
            if char == "`":
                start = at + 1
                end = start
                while end < len(text) and text[end] != "`":
                    end += 2 if text[end] == "\\" else 1
            else:
                start = at + 2
                end = scan(text, start, ")")[0]
            inners.append(text[start:end])
            at = end + 1
            continue
        if quote:
            quote = None if char == quote else quote
        elif char in "'\"":
            quote = char
        elif char == "#" and previous in " \t" + PUNCTUATION:
            newline = text.find("\n", at)
            at = len(text) if newline < 0 else newline
            continue
        elif char == "(":
            depth += 1
        elif char == ")":
            if closer and not depth:
                break
            depth -= 1
        out.append(char)
        previous = char
        at += 1
    return at, "".join(out), inners


def simple_commands(text):
    """The words of each simple command in a shell line, redirects left out."""
    lexer = shlex.shlex(text.replace("`", "\n"), posix=True, punctuation_chars=PUNCTUATION)
    lexer.whitespace = " \t\r"
    lexer.whitespace_split = True
    lexer.commenters = ""
    try:
        tokens = list(lexer)
    except ValueError:  # Unbalanced quotes: read it word by word.
        tokens = re.findall(r"[;&|()\n]|[^\s;&|()'\"]+", text)

    words = []
    target = False
    for token in tokens:
        if not set(token) <= set(PUNCTUATION):
            if not target:
                words.append(token)
            target = False
        elif ("<" in token or ">" in token) and "(" not in token:
            if words and words[-1].isdigit():
                words.pop()  # The `2` of `2>&1`.
            target = True
        else:
            yield words
            words = []
    yield words


def program_and_args(words):
    wrapped = False
    for at, word in enumerate(words):
        if word in WRAPPERS:
            wrapped = True
        elif re.match(r"\w+=", word):
            continue
        elif not (wrapped and re.match(r"-|\d+[smhd]?$", word)):
            return os.path.basename(word), words[at + 1 :]
    return "", []


def split_options(args, valued):
    """`args` as (options with their values, the other words)."""
    options, rest = [], []
    words = iter(args)
    for word in words:
        if word in valued:
            options.append((word, next(words, "")))
        elif word.startswith("-"):
            name, _, value = word.partition("=")
            options.append((name, value))
        else:
            rest.append(word)
    return options, rest


def git_output(cwd, *args):
    try:
        done = subprocess.run(
            ["git", "-C", cwd, *args], capture_output=True, text=True, timeout=10
        )
    except (OSError, subprocess.TimeoutExpired):
        return ""
    return done.stdout.strip() if done.returncode == 0 else ""


def branch(cwd):
    return git_output(cwd, "symbolic-ref", "--short", "-q", "HEAD")


def pushes_to_main(args, cwd):
    """Whether `git <args>`, run in `cwd`, is a push that updates `main`."""
    words = iter(args)
    for word in words:
        if word == "-C":
            cwd = os.path.join(cwd, next(words, ""))
        elif word in GIT_VALUES:
            next(words, "")
        elif not word.startswith("-"):
            break
    else:
        return False
    if word != "push":
        return False

    options, positional = split_options(list(words), PUSH_VALUES)
    names = {name for name, _ in options}
    if names & {"--all", "--branches", "--mirror"}:
        return True
    # The first word names the remote, unless `--repo` did.
    refspecs = positional if "--repo" in names else positional[1:]
    if not refspecs:
        upstream = git_output(cwd, "rev-parse", "--abbrev-ref", "@{push}")
        return branch(cwd) == "main" or upstream.partition("/")[2] == "main"
    for refspec in refspecs:
        source, colon, destination = refspec.lstrip("+").partition(":")
        if colon and not source and not destination:
            return True  # `:` pushes every branch the remote also has.
        if not colon:
            destination = branch(cwd) if source in ("HEAD", "@") else source
        if re.sub(r"^(refs/)?heads/", "", destination) in ("main", "*"):
            return True
    return False


def merges(args):
    """Whether `gh <args>` merges a pull request or writes to `main`."""
    _, positional = split_options(args, GH_VALUES)
    if positional[:2] == ["pr", "merge"]:
        return True
    if positional[:1] != ["api"]:
        return False

    line = " ".join(args)
    if re.search(MUTATIONS, line):
        return True
    method = re.search(r"(?:^| )(?:-X ?|--method[ =])(\w+)", line)
    if method:
        writes = method[1].upper() != "GET"
    else:  # Fields turn the call into a POST.
        writes = bool(re.search(r"(?:^| )(?:-[fF]|--field|--raw-field|--input)", line))
    target = r"pulls/[^/ ]+/merge\b|repos/[^ ]+/merges\b|git/refs/heads/main\b"
    return writes and bool(re.search(target, line))


def refusal(command, cwd):
    """What `command` would do that only the person may, if anything."""
    text, bodies = without_heredocs(command.replace("\\\n", " "))
    _, text, substitutions = scan(text)
    for body in bodies:
        substitutions += scan(body, quote=HEREDOC)[2]
    for words in simple_commands(text):
        program, args = program_and_args(words)
        if program == "cd" and args:
            cwd = os.path.join(cwd, os.path.expanduser(args[0]))
        elif program == "git" and pushes_to_main(args, cwd):
            return "push to main"
        elif program == "gh" and merges(args):
            return "merge a pull request"
        elif program in ("bash", "sh", "zsh", "eval"):
            flag = next((i for i, a in enumerate(args) if re.match(r"-\w*c$", a)), None)
            if program == "eval":
                inner = " ".join(args)
            else:
                inner = "" if flag is None else " ".join(args[flag + 1 : flag + 2])
            if found := refusal(inner, cwd) if inner else None:
                return found
    for inner in substitutions:
        if found := refusal(inner, cwd):
            return found
    return None


def check(raw):
    """Refuses the call described by `raw`, the hook's input, if it has to."""
    call = json.loads(raw)
    command = call.get("tool_input", {}).get("command", "")
    found = refusal(command, call.get("cwd") or os.getcwd())
    if found:
        refuse(
            f"this run is working on its own, so it cannot {found}. "
            "Push your own branch and open a pull request; a person merges it."
        )


def refuse(reason):
    print(f"Refused: {reason}", file=sys.stderr)
    sys.exit(2)


def command_in(raw):
    """The command in the hook's input, or all of it if that cannot be read."""
    try:
        return str(json.loads(raw)["tool_input"]["command"])
    except Exception:
        return raw


def main():
    if not any(os.environ.get(mark) for mark in MARKS):
        return
    raw = sys.stdin.buffer.read().decode(errors="replace")
    try:
        check(raw)
    except Exception as error:
        # Fail closed only where it matters; a traceback exits 1, which lets
        # every other call through.
        if not re.search("merge|push", command_in(raw), re.IGNORECASE):
            raise
        refuse(
            f"the merge guard failed ({error!r}), and this run is working on "
            "its own, so nothing that mentions a merge or a push goes through."
        )


if __name__ == "__main__":
    main()
