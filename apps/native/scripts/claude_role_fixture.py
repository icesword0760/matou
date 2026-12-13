"""Stock interactive resume through the Matou library's disposable gateway fixture."""
from contextlib import contextmanager
import fcntl
import json
import os
import pty
import select
import shlex
import struct
import subprocess
import termios
import time
from urllib.parse import urlsplit
from switch_fixture import sandbox


@contextmanager
def gateway(root, libtest, ports):
    policy = ('(version 1)(allow default)(deny network*)'
              '(allow network* (local ip "localhost:*")(remote ip "localhost:*"))')
    cmd = ["/usr/bin/sandbox-exec", "-p", policy, libtest, "--exact",
           "claude_request_gateway::tests::isolated_interactive_role_readback",
           "--ignored", "--nocapture"]
    env = dict(HOME=str(root/"gateway"), TMPDIR=str(root), PATH="/usr/bin:/bin")
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          env=env, text=True) as child:
        def exchange(data, field):
            child.stdin.write(data+"\n")
            child.stdin.flush()
            for line in child.stdout:
                if field+"=" in line:
                    return line.split(field+"=")[1].strip()
            raise RuntimeError(field)

        try:
            url = exchange(json.dumps([ports['A'], ports['B']]), "FIXTURE_URL")
            assert urlsplit(url).hostname == "127.0.0.1"
            yield url, lambda alias: json.loads(exchange(alias, "FIXTURE_ROLE"))
            child.stdin.write("close\n")
            child.stdin.flush()
            assert child.wait(timeout=6) == 0
        finally:
            if child.poll() is None:
                child.kill()


def role_turn(binary, root, libtest, ports, side, session, hits, markers, silent=False):
    role = "opus" if side == "A" else "sonnet"
    selector = "matou-role/"+role
    tag = session+role+("-silent" if silent else "")
    start = root/(tag+".start")
    status = root/(tag+".status")
    with gateway(root, libtest, ports) as (url, resolve):
        env = dict(HOME=str(root/"home"), TMPDIR=str(root), PATH="/usr/bin:/bin",
                   TERM="xterm-256color", ANTHROPIC_BASE_URL=url, EXPECTED_GATEWAY=url,
                   ANTHROPIC_API_KEY="matou-local-role-gateway", ANTHROPIC_AUTH_TOKEN="",
                   CLAUDE_CODE_OAUTH_TOKEN="", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
                   CLAUDE_CODE_GATEWAY_HINT_HEADERS="1")
        key = "ANTHROPIC_DEFAULT_"+role.upper()+"_MODEL"
        env.update({key: selector, key+"_NAME": "shared"})
        check = 'test "$ANTHROPIC_BASE_URL" = "$EXPECTED_GATEWAY" && cat > '
        settings = dict(
            statusLine=dict(type="command", command=check+shlex.quote(str(status))),
            hooks=dict(SessionStart=[dict(hooks=[dict(type="command", command=check+shlex.quote(str(start)))])]))
        cmd = sandbox(binary, root, urlsplit(url).port)+[
            "--strict-mcp-config", "--tools", "", "--disable-slash-commands",
            "--model", selector, "--resume", session, "--settings", json.dumps(settings)]
        before = len(hits)
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 38, 122, 0, 0))
        try:
            with subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=slave, env=env,
                                  cwd=root/"work", start_new_session=True) as proc:
                def drain(seconds):
                    end = time.monotonic()+seconds
                    output = bytearray()
                    while time.monotonic() < end and proc.poll() is None:
                        if select.select([master], [], [], .1)[0]:
                            output.extend(os.read(master, 65536))
                    return output

                try:
                    screen = drain(6)
                    assert len(hits) == before and proc.poll() is None and b"ANSWER_FIRST" in screen
                    hook, row = [json.loads(f.read_text()) for f in (start, status)]
                    assert hook["source"] == "resume" and row["version"] == "2.1.346"
                    assert hook["session_id"] == row["session_id"] == session
                    assert hook["transcript_path"] == row["transcript_path"]
                    assert row["model"]["id"] == selector
                    route = resolve(row["model"]["id"])
                    print("resume", session, "--model", selector, route, "requests", len(hits)-before, flush=True)
                    assert route == [side.lower(), "shared"] and len(hits) == before
                    if silent:
                        print("no input", side, flush=True)
                        return
                    os.write(master, markers[-2].encode())
                    time.sleep(.3)
                    os.write(master, b"\r")
                    drain(4)
                    print("received", hits[before:], flush=True)
                    assert hits[before:] == [(side, "/"+side.lower()+"/v1/messages", "shared", True, markers[:-1])]
                finally:
                    if proc.poll() is None:
                        proc.kill()
        finally:
            os.close(master)
            os.close(slave)
