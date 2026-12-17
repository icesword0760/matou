"""Run the opt-in native_history_roundtrip Rust test against installed macOS clients.

Requires Python 3.14 (zstd), no third-party modules. Each scenario gets a new
profile. The child process and its descendants may use loopback and local sockets
only. There is no fallback to an online provider.
"""

import argparse
import http.server
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid

CLIENTS = {
    "codex": ("MATOU_CODEX_COMMAND", "codex"),
    "claude-code": ("MATOU_CLAUDE_COMMAND", "claude"),
    "antigravity": ("MATOU_ANTIGRAVITY_COMMAND", "agy"),
    "dsh": ("MATOU_DSH_COMMAND", "dsh"),
}
# Match the distinct test questions in owner/continuations/native_tests.rs.
# The final three markers must never leak out of the active editor.
MARKERS = (
    "quartzK91",
    "marbleS52",
    "cedarN37",
    "oliveR17",
    "pandaU29",
    "violetH72",
    "coralX87",
    "staffR53",
    "willowD85",
    "never resend",
    "private-A",
    "private-B",
)
SCENARIOS = {
    "history": ((), "1 12 17 13 14 145 6 68 689"),
    "question": (("SIDE_QUESTION",), "1 12 17 17 13 14 145 6 68 689"),
    "worktree": (("WORKTREE",), "1 12 17 13 14"),
    "handoff": (("HANDOFF_DRAFT",), "1 13"),
    "project": (("HANDOFF_DRAFT", "PROJECT_HANDOFF"), "1 13 134"),
    "import": (("IMPORT",), "13 134"),
    "skill": (("PROJECT_SKILL",), ""),
    "mcp": (("MCP_INVENTORY",), ""),
    "goal": (("NATIVE_GOAL",), "1"),
}
SUPPORTED = {"mcp": ("codex", "claude-code"), "goal": ("claude-code", "antigravity")}
TEST = "owner::continuations::native_tests::native_history_roundtrip"
POLICY = """(version 1)
(allow default)
(deny network*)
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
(allow network* (local unix-socket))
(allow network-outbound (remote unix-socket))
"""


def answer_from_tool(messages):
    """Only a tool result counts. The assistant's list itself also contains Teal."""
    for message in reversed(messages):
        if message.get("type") == "function_call_output":
            return message["output"]
        if message.get("role") == "tool":
            return message["content"]
        for part in message.get("parts", []):
            if "functionResponse" in part:
                return part["functionResponse"]["response"]
        if isinstance(message.get("content"), list):
            for item in message["content"]:
                if item.get("type") == "tool_result":
                    return item.get("content")
    return None


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.headers.get("Content-Encoding", "").lower() == "zstd":
            import compression.zstd

            data = compression.zstd.decompress(data)
        request = json.loads(data)
        if "count_tokens" in self.path:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"input_tokens":50}')
            return

        messages = request.get("input", request.get("messages", request.get("contents", [])))
        body = json.dumps(messages)
        tag = "".join(str(i) for i, name in enumerate(MARKERS, 1) if name in body)
        # Ignore Gemini title generation and startup probes. Do count duplicate turns.
        if tag and "flash-lite" not in self.path:
            self.server.turns.append(tag)
            if tag in ("12", "68"):
                time.sleep(3)  # Keep the main task open for a side chat or queue.
            if self.server.case == "worktree" and tag == "13":
                (file,) = (self.server.home / "session-fixture/worktrees").glob("*/demo.txt")
                if file.read_text() != "committed-original\n":
                    raise RuntimeError("unexpected branch base")
                file.write_text("changed-in-turn\n")
            if self.server.case == "goal" and "generatecontent" in self.path.lower():
                if len(self.server.turns) > 2:
                    self.send_error(400)
                    return
                time.sleep(1.1)  # The caller checks stop while this request is active.

        ask = self.server.case == "question" and tag == "17" and "flash-lite" not in self.path
        question = ask and not self.server.asked
        response = "Ack " + (tag[-1:] or "ok")
        if question:
            self.server.asked = True
        elif ask:
            result = json.dumps(answer_from_tool(messages))
            self.server.received = "Teal" in result and "Coral" not in result
            if not self.server.received:
                response = "Unexpected side answer"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            model = request.get("model", "gpt-5.4")
            if "generatecontent" in self.path.lower():
                self.gemini(question, response)
            elif "messages" in self.path:
                self.anthropic(model, question, response)
            elif "responses" in self.path:
                self.openai_stream(model, question, response)
            else:
                raise RuntimeError("unexpected local model request")
            self.wfile.flush()
        except (ConnectionResetError, BrokenPipeError):
            if self.server.case != "goal":
                raise

    def emit(self, event, **fields):
        data = json.dumps(dict(type=event, **fields))
        self.wfile.write(f"event: {event}\ndata: {data}\n\n".encode())

    def options(self):
        return dict(
            header="Color",
            question="Choose a color",
            options=[dict(label=c, description="Try " + c) for c in ("Coral", "Teal")],
        )

    def gemini(self, question, response):
        if question:
            prompt = dict(
                question="Choose a color", options=["Coral", "Teal"], is_multi_select=False
            )
            part = dict(functionCall=dict(name="ask_question", args={"questions": [prompt]}))
        else:
            part = dict(text=response)
        output = dict(
            candidates=[
                dict(content=dict(role="model", parts=[part]), finishReason="STOP", index=0)
            ],
            usageMetadata=dict(promptTokenCount=50, candidatesTokenCount=2, totalTokenCount=52),
        )
        self.wfile.write(("data: " + json.dumps(output) + "\n\n").encode())

    def anthropic(self, model, question, response):
        self.emit(
            "message_start",
            message=dict(
                id="msg_" + uuid.uuid4().hex,
                type="message",
                role="assistant",
                model=model,
                content=[],
                stop_reason=None,
                stop_sequence=None,
                usage=dict(input_tokens=51, output_tokens=1),
            ),
        )
        if question:
            dsh = self.server.agent == "dsh"
            values = self.options()
            if dsh:
                values.update(id="color", multi_select=False)
            else:
                values["multiSelect"] = False
            block = dict(
                type="tool_use",
                name="ask_user_question" if dsh else "AskUserQuestion",
                id="toolu_" + uuid.uuid4().hex,
                input={},
            )
            delta = dict(type="input_json_delta", partial_json=json.dumps({"questions": [values]}))
        else:
            block = dict(type="text", text="")
            delta = dict(type="text_delta", text=response)
        self.emit("content_block_start", index=0, content_block=block)
        self.emit("content_block_delta", index=0, delta=delta)
        self.emit("content_block_stop", index=0)
        self.emit(
            "message_delta",
            delta=dict(stop_reason="tool_use" if question else "end_turn", stop_sequence=None),
            usage=dict(output_tokens=4),
        )
        self.emit("message_stop")

    def openai_stream(self, model, question, response):
        envelope = dict(
            id="resp_" + uuid.uuid4().hex,
            object="response",
            model=model,
            status="in_progress",
            created_at=int(time.time()),
            output=[],
        )
        self.emit("response.created", response=envelope)
        if question:
            item = dict(
                id="fc_" + uuid.uuid4().hex,
                type="function_call",
                name="request_user_input",
                status="in_progress",
                call_id="call_" + uuid.uuid4().hex,
                arguments="",
            )
        else:
            item = dict(
                id="msg_" + uuid.uuid4().hex,
                type="message",
                role="assistant",
                status="in_progress",
                content=[],
            )
        self.emit("response.output_item.added", output_index=0, item=item)
        if question:
            item["arguments"] = json.dumps(dict(questions=[dict(self.options(), id="color")]))
        else:
            self.emit(
                "response.output_text.delta",
                output_index=0,
                content_index=0,
                item_id=item["id"],
                delta=response,
            )
            item["content"] = [dict(type="output_text", text=response, annotations=[])]
        item["status"] = "completed"
        self.emit("response.output_item.done", output_index=0, item=item)
        envelope.update(
            status="completed",
            output=[item],
            usage=dict(input_tokens=51, output_tokens=4, total_tokens=55),
        )
        self.emit("response.completed", response=envelope)


def serve_mcp():
    if not (Path.home() / "isolated-continuations").is_file():
        raise RuntimeError("MCP peer needs a disposable profile")
    for line in sys.stdin:
        packet = json.loads(line)
        name = packet.get("method", "")
        with (Path.home() / "peer.log").open("a") as log:
            print(name, file=log)
        if "id" not in packet:
            continue
        if name == "initialize":
            result = dict(
                protocolVersion=packet["params"]["protocolVersion"],
                capabilities={"tools": {}},
                serverInfo=dict(name="card-local", version="1"),
            )
        elif name == "tools/list":
            result = dict(
                tools=[
                    dict(
                        name="count",
                        description="Local test",
                        inputSchema=dict(type="object", properties={}),
                    )
                ]
            )
        else:
            result = dict(resources=[], resourceTemplates=[], prompts=[])
        print(json.dumps(dict(jsonrpc="2.0", id=packet["id"], result=result)), flush=True)


def profile(home, agent, case, url):
    for path in [
        ".claude",
        ".codex",
        ".config",
        ".cache",
        ".local/share",
        ".gemini/antigravity-cli",
    ]:
        (home / path).mkdir(parents=True, exist_ok=True)
    (home / "isolated-continuations").touch()
    workspace = str(home / "session-fixture/workspace")
    claude = dict(
        hasCompletedOnboarding=True,
        theme="dark",
        projects={workspace: dict(hasTrustDialogAccepted=True)},
    )
    codex = f"""check_for_update_on_startup=false
model_provider="offline"
model="gpt-5.4"
model_reasoning_effort="low"
[model_providers.offline]
name="Offline"
base_url="{url}/v1"
wire_api="responses"
[projects.{json.dumps(workspace)}]
trust_level="trusted"
"""
    if case == "mcp":
        options = [str(Path(__file__).resolve()), "--peer"]
        command = sys.executable
        claude["mcpServers"] = {"card-local": dict(type="stdio", command=command, args=options)}
        codex += (
            f"[mcp_servers.card-local]\ncommand={json.dumps(command)}\nargs={json.dumps(options)}\n"
        )
    (home / ".codex/config.toml").write_text(codex)
    (home / ".claude/.claude.json").write_text(json.dumps(claude))
    (home / ".gemini/antigravity-cli/settings.json").write_text('{"modelProvider":"gemini"}')
    # Whitelist child settings. Never inherit a real key, login path or proxy.
    env = dict(
        HOME=str(home),
        PATH=os.environ["PATH"],
        TMPDIR=str(home.parent) + "/",
        LANG="en_US.UTF-8",
        TERM="xterm-256color",
        COLORTERM="truecolor",
        NO_UPDATE_NOTIFIER="1",
        DISABLE_AUTOUPDATER="1",
        DO_NOT_TRACK="1",
        CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
        CLAUDE_CONFIG_DIR=str(home / ".claude"),
        CODEX_HOME=str(home / ".codex"),
        XDG_CONFIG_HOME=str(home / ".config"),
        XDG_CACHE_HOME=str(home / ".cache"),
        XDG_DATA_HOME=str(home / ".local/share"),
        EDITOR="/usr/bin/false",
        BROWSER="/usr/bin/false",
        ANTHROPIC_BASE_URL=url,
        ANTHROPIC_AUTH_TOKEN="offline-standin",
        ENABLE_CLAUDEAI_MCP_SERVERS="false",
        CLAUDE_CODE_AUTO_CONNECT_IDE="0",
        CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL="1",
        MAX_RETRIES="0",
        CLAUDE_CODE_MAX_RETRIES="0",
        CLAUDE_CODE_SDK_READS_SESSION_STATE="1",
        MATOU_TEST_HISTORY_PROVIDER=agent,
        MATOU_COMPOSER_V1="1",
        DSH_HOME=str(home / ".dsh"),
        DSH_TUI_SESSION_ROOT=str(home / "dsh-sessions"),
        DEEPSEEK_API_KEY="test-only",
        GEMINI_API_KEY="test-only",
        GOOGLE_GEMINI_BASE_URL=url,
        NO_PROXY="localhost,127.0.0.1",
    )
    for flag in SCENARIOS[case][0]:
        env["MATOU_TEST_" + flag] = "1"
    clients = [agent]
    if case in ("handoff", "project"):
        clients.append("antigravity" if agent == "codex" else "codex")
    for name in clients:
        key, exe = CLIENTS[name]
        resolved = shutil.which(exe)
        if not resolved:
            raise RuntimeError(f"missing local client: {exe}")
        env[key] = resolved
    if agent == "claude-code":
        # The runtime constructs the provider environment at launch.
        launcher = home.parent / "local-claude"
        launcher.write_text(
            f"""#!/bin/sh
export ANTHROPIC_BASE_URL={url}
export ANTHROPIC_AUTH_TOKEN=offline-standin
unset ANTHROPIC_API_KEY HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
exec {shlex.quote(env["MATOU_CLAUDE_COMMAND"])} "$@"
"""
        )
        launcher.chmod(0o700)
        env["MATOU_CLAUDE_COMMAND"] = str(launcher)
    if agent == "dsh":
        # The SDK chooses its own endpoint. Apply only to this test process.
        fetch = home.parent / "local-service.cjs"
        fetch.write_text(
            f"const localBase = {json.dumps(url)}\n"
            """const localFetch = globalThis.fetch
globalThis.fetch = (input, init) => {
    const u = new URL(typeof input === 'string' ? input : input.url ?? input)
    if (u.hostname !== 'api.deepseek.com') throw new Error('Only local fixtures are available')
    const next = localBase + u.pathname
    return localFetch(input instanceof Request ? new Request(next, input) : next, init)
}
"""
        )
        env["NODE_OPTIONS"] = "--require=" + str(fetch)
    return env


def run_case(binary, agent, case):
    with tempfile.TemporaryDirectory(
        dir="/private/tmp", prefix="mt-cli-"
    ) as root, http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        server.agent = agent
        server.case = case
        server.home = home = Path(root) / "home"
        server.turns = []
        server.asked = server.received = False
        env = profile(home, agent, case, f"http://127.0.0.1:{server.server_port}")
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            result = subprocess.run(
                [
                    "/usr/bin/sandbox-exec",
                    "-p",
                    POLICY,
                    binary,
                    "--exact",
                    TEST,
                    "--ignored",
                    "--nocapture",
                ],
                stdin=subprocess.DEVNULL,
                env=env,
                cwd=home,
                timeout=175,
                check=True,
                stdout=subprocess.PIPE,
                text=True,
            )
        finally:
            server.shutdown()
            thread.join()
        if "1 passed" not in result.stdout:
            raise RuntimeError(f"test binary does not include {TEST}")
        if case == "question" and not server.received:
            raise RuntimeError("no confirmed Teal tool result")
        if case == "mcp":
            methods = (home / "peer.log").read_text().splitlines()
            if "tools/list" not in methods or "tools/call" in methods:
                raise RuntimeError("expected tool discovery without tool execution")
        if case == "goal":
            correct = 1 <= len(server.turns) <= 3 and set(server.turns) == {"1"}
        else:
            correct = server.turns == SCENARIOS[case][1].split()
        if not correct:
            raise RuntimeError(f"unexpected request markers: {server.turns}")
        print(f"{agent} {case} OK: {server.turns}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Rust runtime --lib test executable")
    parser.add_argument("agent", choices=CLIENTS)
    parser.add_argument("case", choices=SCENARIOS, nargs="?", default="question")
    args = parser.parse_args()
    if sys.platform != "darwin" or sys.version_info < (3, 14):
        parser.error("requires macOS and Python 3.14+")
    if args.agent not in SUPPORTED.get(args.case, CLIENTS):
        parser.error(f"{args.case} is only available for {SUPPORTED[args.case]}")
    run_case(args.binary.resolve(strict=True), args.agent, args.case)


if __name__ == "__main__":
    if sys.argv[1:] == ["--peer"]:
        serve_mcp()
    else:
        main()
