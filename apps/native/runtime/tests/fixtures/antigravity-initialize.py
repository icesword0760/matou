"""macOS only. Ask the installed CLI for V1 capabilities without loading a user profile."""
import json
import pathlib
import subprocess
import tempfile

exe = (pathlib.Path.home() / ".local/bin/agy").resolve(strict=True)
root = pathlib.Path(tempfile.mkdtemp(dir="/tmp", prefix="macp")).resolve()
profile = """
(version 1)
(deny default)
(allow process-exec (literal (param "CLI")))
(allow file-map-executable file-read* (literal (param "CLI")) (subpath "/System") (subpath "/usr/lib"))
(allow sysctl-read file-read-metadata)
(allow file-read* (literal "/") (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
(allow file-read* file-write* (subpath (param "WORK")))
(deny network* process-fork)
"""
cmd = ["/usr/bin/sandbox-exec", "-D", f"CLI={exe}", "-D", f"WORK={root}", "-p", profile, str(exe), "acp"]
request = dict(jsonrpc="2.0", id=1, method="initialize", params=dict(protocolVersion=1,clientCapabilities={}))
with subprocess.Popen(cmd, cwd=root, env={"HOME":str(root),"TMPDIR":str(root)}, stdin=subprocess.PIPE,
                      stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True) as child:
    import selectors
    child.stdin.write(json.dumps(request)+"\n")
    child.stdin.flush()
    with selectors.DefaultSelector() as poll:
        poll.register(child.stdout, selectors.EVENT_READ)
        assert poll.select(10), "initialize timeout"
        line = child.stdout.readline()
        assert line, f"no initialization, exit={child.poll()}"
        reply = json.loads(line)
        assert reply.get("id")==1 and "result" in reply
        result = reply["result"]
        caps = result["agentCapabilities"]
        print("version",result["protocolVersion"],"agent",result.get("agentInfo",{}).get("version"),
              "image",caps.get("promptCapabilities",{}).get("image"),"fields",sorted(caps))
        print("auth fields", sorted(caps.get("auth") or {}), "prompt fields", sorted(caps["promptCapabilities"]))
        child.stdin.write(json.dumps(dict(jsonrpc="2.0", id=2, method="session/new",
                                          params=dict(cwd=str(root),mcpServers=[])))+"\n")
        child.stdin.flush()
        for _ in range(16):
            if not poll.select(5):
                print("new: timeout")
                break
            frame = json.loads(child.stdout.readline())
            if frame.get("id") == 2:
                print("new error", frame.get("error",{}).get("code"), "options",
                      [(o.get("id"),o.get("category")) for o in frame.get("result",{}).get("configOptions",[])])
                break
    child.stdin.close()
    child.wait(timeout=5)
